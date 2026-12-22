//! What the interpreter does for the operations of Lumen IR that its bytecode has no instruction for.
//!
//! The target ([`super::bytecode`]) writes them as extension instructions from [`ext::IR`] up, each
//! followed by one auxiliary word. Registers are relative to the frame; the auxiliary word is
//! described at each code.
//!
//! An iterator lives in a register as a record that no script can reach: the iterator, its `next`
//! method and a state (see [`record`]).
use std::rc::Rc;

use lumen_vm::aot_abi::dynamic::Intrinsic;
use lumen_vm::bytecode::{ExtCtx, ExtFlow, Thread};
use lumen_vm::exec::Suspend;

use crate::bytecode::shared::{extension as ext, IrFunction, JsLang, Literal, FN_DERIVED};
use crate::builtins::collections::LoopAt;
use crate::bytecode::{ext_ops, for_await};
use crate::interpreter::{ClassInfo, Interp};
use crate::value::{Callable, Exotic, Gc, Object, Property, Value};

type Flow = Result<ExtFlow<Value>, Value>;

pub(crate) mod code {
    use super::ext;

    /// `R(a) = ~R(b)`.
    pub const INVERT: u8 = ext::IR;
    /// `R(a)` is the text of `R(b)`.
    pub const FORMAT: u8 = ext::IR + 1;
    /// Delete the property `R(b)` of `R(a)`; `R(c)` receives whether that worked. Aux 1: strict code.
    pub const DELETE: u8 = ext::IR + 2;
    /// `R(a) = R(b) in R(c)` for aux 0, `R(b) instanceof R(c)` for aux 1.
    pub const BINARY: u8 = ext::IR + 3;
    /// Give `R(a)` the own property `R(b)` with the value `R(c)`. Aux 1: enumerable.
    pub const DEFINE: u8 = ext::IR + 4;
    /// Give `R(a)` the accessor `R(b)` made of the function `R(c)`. Aux bit 0: setter, bit 1: enumerable.
    pub const ACCESSOR: u8 = ext::IR + 5;
    /// `R(a)` is a new array of the `c` values from `R(b)`. A hole stays one.
    pub const NEW_LIST: u8 = ext::IR + 6;
    /// `R(a)` is a new object; with `c` 1 its prototype is `R(b)` (undefined: `Object.prototype`).
    pub const NEW_OBJECT: u8 = ext::IR + 7;
    /// Append the `c` values from `R(b)` to the array `R(a)`.
    pub const APPEND: u8 = ext::IR + 8;
    /// Append everything `R(b)` yields to the array `R(a)`. With `c` set, what is left of the
    /// iterator in `R(b)` and `R(b + 1)`.
    pub const EXTEND: u8 = ext::IR + 9;
    /// Set the prototype of `R(a)` to `R(b)` when that is an object or null.
    pub const SET_PROTOTYPE: u8 = ext::IR + 10;
    /// `R(a)` is a new class object, derived from `R(b)` when `c` is 1. It is called once its
    /// prototype gets the constructor (see [`super::INIT`]).
    pub const NEW_CLASS: u8 = ext::IR + 11;
    /// Throw `R(a)`.
    pub const THROW: u8 = ext::IR + 12;
    /// Raise the error whose code is the aux word.
    pub const FAIL: u8 = ext::IR + 13;
    /// `R(a) = native(R(b)..)` with `c` arguments. The aux word is a [`super::Native`].
    pub const NATIVE: u8 = ext::IR + 14;
    /// Raise the error of a variable in its temporal dead zone when `R(a)` is the hole. Aux: the
    /// constant with its name.
    pub const CHECK_SET: u8 = ext::IR + 16;
    /// `R(a)` is the variable named by the constant aux, or undefined when there is none.
    pub const GLOBAL_OPTIONAL: u8 = ext::IR + 17;
    /// `R(a)` is whether `R(b)` and `R(c)` are the same value.
    pub const SAME: u8 = ext::IR + 18;
    /// The first `c` values `R(b)` yields go to `R(a)..`.
    pub const UNPACK: u8 = ext::IR + 19;
    /// `R(a)` and `R(a + 1)` are an iterator over `R(b)`, which `IterNext` steps: the array itself
    /// and the index of its next element when that is all an Array Iterator would do, with no user
    /// code to see it (see [`Interp::pristine_array_iteration`]), else an iterator record and
    /// undefined. The index is `true` once the loop is over. With `c` set, `R(a)` alone is always a
    /// record, for `yield*`.
    pub const ITERATE: u8 = ext::IR + 20;
    /// `c` of an [`ITERATE`] that makes a record of the iterator.
    pub const ITERATE_RECORD: u8 = 1;
    /// `c` of an [`ITERATE`] whose source is not read again: this and the number of the registers in
    /// `IrFunction::lives` that are.
    pub const ITERATE_LAST: u8 = 2;
    /// Close the iterator in `R(a)` and `R(a + 1)`. With aux 1, `R(b)` receives what `return` gave and `R(c)`
    /// whether it was called.
    pub const CLOSE: u8 = ext::IR + 23;
    /// `R(a)` is the hidden global named by the constant aux, undefined when it was never set.
    pub const GET_HIDDEN: u8 = ext::IR + 24;
    /// Set the hidden global named by the constant aux to `R(a)`.
    pub const SET_HIDDEN: u8 = ext::IR + 25;
    /// `R(a)` is `new.target`.
    pub const NEW_TARGET: u8 = ext::IR + 26;
    /// `R(a)` is the member named by the constant aux of the prototype of `R(c)`, read with the
    /// receiver `R(b)`.
    pub const GET_PARENT: u8 = ext::IR + 27;
    /// `R(a)` is the prototype of `R(b)`, undefined for none.
    pub const GET_PROTOTYPE: u8 = ext::IR + 28;
    /// Suspend until `R(b)` settles; `R(a)` receives its value.
    pub const AWAIT: u8 = ext::IR + 29;
    /// One round of `yield*` over the iterator record `R(b)`: forward a result and suspend, or
    /// put the final value in `R(a)`. A resume writes what it sends to `R(a)` and runs it again.
    pub const DELEGATE: u8 = ext::IR + 30;
    /// `R(a)` is an iterator record for `for await` over `R(b)`.
    pub const ITERATE_ASYNC: u8 = ext::IR + 31;
    /// Call `next` of the iterator record `R(b)` and suspend until the step settles in `R(a)`.
    pub const ASYNC_STEP: u8 = ext::IR + 32;
    /// `R(a)` and `R(c)` are the value and whether there was one of the settled step in register aux
    /// of the iterator record `R(b)`.
    pub const ASYNC_RESULT: u8 = ext::IR + 33;
    /// Call `return` of the iterator record `R(b)` and suspend until it settles in `R(a)`; without a
    /// `return` method, continue at the aux word.
    pub const CLOSE_ASYNC: u8 = ext::IR + 34;
    /// Check the settled result `R(a)` of [`CLOSE_ASYNC`] on the iterator record `R(b)`.
    pub const ASYNC_CHECK: u8 = ext::IR + 35;
    /// `R(a)` is a new object of the template aux with the `c` values `R(b + 1)`, `R(b + 3)`, ...,
    /// that follow its keys.
    pub const NEW_RECORD: u8 = ext::IR + 36;
    /// `R(a)` is a new container with what the literal aux holds.
    pub const NEW_LITERAL: u8 = ext::IR + 37;
    /// `R(a)` is a new object with a copy of the enumerable properties of `R(b)` and room for `c` more.
    pub const NEW_FROM: u8 = ext::IR + 38;
    /// Give the object `R(a)` the `c` values `R(b + 1)`, `R(b + 3)`, ... under the keys of the template aux.
    pub const DEFINE_ALL: u8 = ext::IR + 39;
}

/// The runtime functions the frontend names, numbered for the aux word of [`code::NATIVE`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub(crate) enum Native {
    TypeName,
    HasAttribute,
    ToKey,
    ObjectAssign,
    Freeze,
    ApplyWithReceiver,
    ConstructList,
    ConstructorCall,
    RegexCompile,
    NilToGlobals,
    ListSlice,
    Globals,
    AllKeys,
    PromiseResolve,
    BreakIntoDebugger,
    CopyProperties,
}

impl Native {
    const ALL: [Native; 16] = [
        Self::TypeName, Self::HasAttribute, Self::ToKey, Self::ObjectAssign, Self::Freeze, Self::ApplyWithReceiver,
        Self::ConstructList, Self::ConstructorCall, Self::RegexCompile, Self::NilToGlobals, Self::ListSlice,
        Self::Globals, Self::AllKeys, Self::PromiseResolve, Self::BreakIntoDebugger, Self::CopyProperties,
    ];

    pub(crate) fn of(id: Intrinsic) -> Option<Native> {
        Some(match id {
            Intrinsic::TypeName => Self::TypeName,
            Intrinsic::HasAttribute => Self::HasAttribute,
            Intrinsic::ToKey => Self::ToKey,
            Intrinsic::ObjectAssign => Self::ObjectAssign,
            Intrinsic::CopyProperties => Self::CopyProperties,
            Intrinsic::Freeze => Self::Freeze,
            Intrinsic::ApplyWithReceiver => Self::ApplyWithReceiver,
            Intrinsic::ConstructList => Self::ConstructList,
            Intrinsic::ConstructorCall => Self::ConstructorCall,
            Intrinsic::RegexCompile => Self::RegexCompile,
            Intrinsic::NilToGlobals => Self::NilToGlobals,
            Intrinsic::ListSlice => Self::ListSlice,
            Intrinsic::Globals => Self::Globals,
            Intrinsic::AllKeys => Self::AllKeys,
            Intrinsic::PromiseResolve => Self::PromiseResolve,
            Intrinsic::BreakIntoDebugger => Self::BreakIntoDebugger,
            _ => return None,
        })
    }
}

/// The key of the constructor on the prototype of a class that Lumen IR wrote. Defining it makes
/// the class callable (see [`register_class`]); `super(...)` finds the parent's there.
pub(crate) const INIT: &str = "#\u{0}init";

/// Whether the instruction continues at an address that its aux word holds.
pub(crate) fn jumps(op: u8) -> bool {
    op == code::CLOSE_ASYNC
}

/// Whether the instruction always raises.
pub(crate) fn raises(op: u8) -> bool {
    matches!(op, code::FAIL | code::THROW)
}

/// What the leaf of an instruction may write when it only makes a record or a list, starts a loop or
/// takes a list apart, and counts what that holds or what was there: it collects nothing and runs no
/// code.
#[cfg(feature = "jit")]
pub(crate) fn leaf_writes(insn: &lumen_vm::bytecode::Insn) -> Option<&'static [lumen_codegen::ir::AliasClass]> {
    use crate::bytecode::shared::emit::layout::{LOOP_WRITES, RECORD_WRITES};
    match insn.opcode() {
        code::NEW_RECORD | code::NEW_LIST | code::NEW_FROM => Some(RECORD_WRITES),
        code::ITERATE | code::UNPACK => Some(LOOP_WRITES),
        _ => None,
    }
}

/// How native code runs an instruction.
#[cfg(feature = "jit")]
pub(crate) fn jit(insn: &lumen_vm::bytecode::Insn) -> lumen_vm::bytecode::jit::ExtJit {
    use lumen_vm::bytecode::jit::ExtJit;
    let (a, c) = (insn.a() as u8, insn.c() as u8);
    let writes = match insn.opcode() {
        code::AWAIT | code::DELEGATE | code::ITERATE_ASYNC | code::ASYNC_STEP | code::ASYNC_RESULT | code::CLOSE_ASYNC
        | code::ASYNC_CHECK => return ExtJit::Deopt,
        code::CLOSE if insn.aux != 0 => return ExtJit::Deopt,
        // The hole (tag 1) raises; anything else passes.
        code::CHECK_SET => return ExtJit::Move { dst: a, src: a, deny: 1 << 1 },
        code::NEW_RECORD => return ExtJit::Leaf { writes: Some((a, 1)), leaf: new_record_leaf },
        code::NEW_FROM => return ExtJit::Leaf { writes: Some((a, 1)), leaf: new_from_leaf },
        code::DEFINE_ALL => return ExtJit::Leaf { writes: None, leaf: define_all_leaf },
        code::ITERATE if c != code::ITERATE_RECORD => return ExtJit::Leaf { writes: Some((a, 2)), leaf: iterate_leaf },
        code::DEFINE if insn.aux & 1 != 0 => return ExtJit::Leaf { writes: None, leaf: define_leaf },
        code::NATIVE if insn.aux == Native::CopyProperties as u32 => return ExtJit::Leaf { writes: Some((a, 1)), leaf: copy_leaf },
        code::NEW_LIST => return ExtJit::Leaf { writes: Some((a, 1)), leaf: list_leaf },
        code::FORMAT => return ExtJit::Leaf { writes: Some((a, 1)), leaf: format_leaf },
        code::NATIVE if insn.aux == Native::AllKeys as u32 => return ExtJit::Leaf { writes: Some((a, 1)), leaf: all_keys_leaf },
        code::NATIVE if insn.aux == Native::HasAttribute as u32 && c == 2 => return ExtJit::Leaf { writes: Some((a, 1)), leaf: contains_leaf },
        code::APPEND => return ExtJit::Leaf { writes: None, leaf: append_leaf },
        code::EXTEND if c == 0 => return ExtJit::Leaf { writes: None, leaf: extend_leaf },
        code::CLOSE => return ExtJit::Leaf { writes: None, leaf: close_leaf },
        code::DELETE => Some((c, 1)),
        code::UNPACK if c > 0 => return ExtJit::Leaf { writes: Some((a, c)), leaf: unpack_leaf },
        code::UNPACK => None,
        code::DEFINE | code::ACCESSOR | code::EXTEND | code::SET_PROTOTYPE | code::THROW | code::FAIL
        | code::SET_HIDDEN => None,
        _ => Some((a, 1)),
    };
    ExtJit::Call { writes, branch: None }
}

/// The object literal an instruction makes.
#[cfg(feature = "jit")]
pub(crate) fn jit_record(
    p: &lumen_vm::bytecode::Proto<JsLang>,
    insn: &lumen_vm::bytecode::Insn,
) -> Option<lumen_vm::bytecode::jit::RecordMake> {
    if insn.opcode() == code::NEW_LIST {
        let (first, count) = (insn.b() as u8, insn.c() as u8);
        return (1..=lumen_vm::bytecode::jit::MOST_VALUES as u8).contains(&count).then_some(lumen_vm::bytecode::jit::RecordMake { first, count, ..PAIR });
    }
    if insn.opcode() != code::NEW_RECORD {
        return None;
    }
    let keys = &p.data.ir.as_ref()?.templates.get(insn.aux as usize)?.keys;
    let (first, count) = (insn.b() + 1, insn.c());
    (keys.len() == count && first + 2 * count <= 256).then_some(lumen_vm::bytecode::jit::RecordMake {
        tag: 8,
        first: first as u8,
        step: 2,
        count: count as u8,
        field: record_field,
        alike: record_alike,
        make: record_make,
        words: record_words,
        place: Some(crate::bytecode::shared::emit::layout::place_record),
        busy: record_busy,
        list: false,
        writes: crate::bytecode::shared::emit::layout::RECORD_WRITES,
    })
}

/// The array of two values, which a loop over the entries of a Map gives.
#[cfg(feature = "jit")]
pub(crate) const PAIR: lumen_vm::bytecode::jit::RecordMake = lumen_vm::bytecode::jit::RecordMake {
    tag: 8,
    first: 0,
    step: 1,
    count: 2,
    field: |_, _, _, _| None,
    alike: |_, insn, _, other| listed(insn) == listed(other),
    make: list_make,
    words: list_words,
    place: Some(crate::bytecode::shared::emit::layout::place_list),
    busy: record_busy,
    list: true,
    writes: crate::bytecode::shared::emit::layout::RECORD_WRITES,
};

/// How many values are in the array that `insn` makes, or one whose steps give pairs.
#[cfg(feature = "jit")]
pub(crate) fn listed(insn: &lumen_vm::bytecode::Insn) -> usize {
    if insn.opcode() == code::NEW_LIST { insn.c() } else { PAIR.count as usize }
}

/// `RecordMake::make` of an array.
///
/// # Safety
/// The shared JIT passes the interpreter and as many values as [`listed`] says.
#[cfg(feature = "jit")]
unsafe fn list_make(lang: *mut u8, _: *const u8, insn: &lumen_vm::bytecode::Insn, (values, _): (*const u8, usize), to: *mut u8) {
    let i = &mut (*(lang as *mut JsLang)).0;
    let values = std::slice::from_raw_parts(values.cast::<Value>(), listed(insn));
    *to.cast::<Value>() = list_of(i, values);
}

/// The values of `words`: those with their bit in `moved` take over its reference.
#[cfg(feature = "jit")]
unsafe fn given<'a>((words, n): (*const u64, usize), moved: u32) -> impl ExactSizeIterator<Item = Value> + 'a {
    (0..n).map(move |k| {
        let w = std::mem::ManuallyDrop::new(crate::value::PackedValue::from_bits(*words.add(k)));
        if moved >> k & 1 == 0 { w.unpack() } else { std::mem::ManuallyDrop::into_inner(w).into_value() }
    })
}

/// The handle of the object `v`, with its reference.
#[cfg(feature = "jit")]
fn handle_of(v: Value) -> u64 {
    std::mem::ManuallyDrop::new(crate::value::PackedValue::pack(v)).payload()
}

/// `RecordMake::words` of an array.
///
/// # Safety
/// The shared JIT passes the interpreter and as many words of values, none the hole, as [`listed`] says.
#[cfg(feature = "jit")]
unsafe fn list_words(lang: *mut u8, _: *const u8, _: &lumen_vm::bytecode::Insn, words: (*const u64, usize), moved: u32) -> u64 {
    handle_of((*(lang as *mut JsLang)).0.make_array_iter(given(words, moved)))
}

fn list_of(i: &mut Interp, items: &[Value]) -> Value {
    if items.iter().any(|v| matches!(v, Value::Empty)) { array(i, items.to_vec()) } else { i.make_array_iter(items.iter().cloned()) }
}

/// `RecordMake::field`: the literal's own property of that name.
#[cfg(feature = "jit")]
fn record_field(p: *const u8, insn: &lumen_vm::bytecode::Insn, q: *const u8, k: usize) -> Option<usize> {
    // SAFETY: the shared JIT passes prototypes of this language.
    let (p, q) = unsafe { (&*p.cast::<lumen_vm::bytecode::Proto<JsLang>>(), &*q.cast::<lumen_vm::bytecode::Proto<JsLang>>()) };
    let name = crate::bytecode::shared::lang::field_text(q, k)?;
    p.data.ir.as_ref()?.templates.get(insn.aux as usize)?.keys.iter().position(|key| &**key == name)
}

/// `RecordMake::alike`: literals of the same names in the same order.
#[cfg(feature = "jit")]
fn record_alike(p: *const u8, insn: &lumen_vm::bytecode::Insn, q: *const u8, other: &lumen_vm::bytecode::Insn) -> bool {
    // SAFETY: the shared JIT passes prototypes of this language.
    let keys = |p: *const u8, insn: &lumen_vm::bytecode::Insn| unsafe {
        let p = &*p.cast::<lumen_vm::bytecode::Proto<JsLang>>();
        p.data.ir.as_ref()?.templates.get(insn.aux as usize).map(|t| &t.keys)
    };
    matches!((keys(p, insn), keys(q, other)), (Some(x), Some(y)) if x == y)
}

/// `RecordMake::busy`.
///
/// # Safety
/// The shared JIT passes the interpreter.
#[cfg(feature = "jit")]
unsafe fn record_busy(lang: *mut u8) -> bool {
    let i = &(*(lang as *mut JsLang)).0;
    i.terminating || lumen_common::buffer::gc_pressure() || (crate::cpuprof::pending() && i.cpu_prof.is_some())
}

/// `RecordMake::make`.
///
/// # Safety
/// The shared JIT passes the interpreter, a prototype of this language, its `NEW_RECORD` and as
/// many values as that names.
#[cfg(feature = "jit")]
unsafe fn record_make(lang: *mut u8, p: *const u8, insn: &lumen_vm::bytecode::Insn, (values, _): (*const u8, usize), to: *mut u8) {
    let i = &mut (*(lang as *mut JsLang)).0;
    let p = &*p.cast::<lumen_vm::bytecode::Proto<JsLang>>();
    let values = std::slice::from_raw_parts(values.cast::<Value>(), insn.c());
    if let Some(t) = p.data.ir.as_ref().and_then(|f| f.templates.get(insn.aux as usize)) {
        *to.cast::<Value>() = i.make_plain_object_templated(&t.props, &t.keys, values.iter().cloned());
    }
}

/// `RecordMake::words`.
///
/// # Safety
/// As [`record_make`], with words of values.
#[cfg(feature = "jit")]
unsafe fn record_words(lang: *mut u8, p: *const u8, insn: &lumen_vm::bytecode::Insn, words: (*const u64, usize), moved: u32) -> u64 {
    let i = &mut (*(lang as *mut JsLang)).0;
    let p = &*p.cast::<lumen_vm::bytecode::Proto<JsLang>>();
    let values = given(words, moved);
    match p.data.ir.as_ref().and_then(|f| f.templates.get(insn.aux as usize)) {
        Some(t) => handle_of(i.make_plain_object_templated(&t.props, &t.keys, values)),
        None => {
            values.for_each(drop);
            0
        }
    }
}

/// The registers an op of this module reads, for the ops native code runs through a leaf.
#[cfg(feature = "jit")]
pub(crate) fn jit_reads(insn: &lumen_vm::bytecode::Insn) -> Option<[(u8, u8); 2]> {
    const NONE: (u8, u8) = (0, 0);
    let (a, b, c) = (insn.a() as u8, insn.b() as u8, insn.c() as u16);
    let one = |r: u8| (r, 1);
    // Two registers as the range between them.
    let span = |x: u8, y: u8| (x.min(y), x.max(y) - x.min(y) + 1);
    let from_b = |count: u16| (b, count.min(255 - b as u16) as u8);
    Some(match insn.opcode() {
        // The values sit at `b + 1`, `b + 3`, ... after their keys.
        code::NEW_RECORD => [from_b(2 * c), NONE],
        code::DEFINE_ALL => [one(a), from_b(2 * c)],
        code::NEW_FROM => [one(b), NONE],
        code::ITERATE | code::INVERT | code::FORMAT | code::UNPACK | code::GET_PROTOTYPE => [one(b), NONE],
        code::NEW_OBJECT | code::NEW_CLASS => [one(b), NONE],
        code::BINARY | code::SAME | code::GET_PARENT => [one(b), one(c as u8)],
        code::DELETE | code::SET_PROTOTYPE => [one(a), one(b)],
        code::EXTEND => [one(a), (b, 1 + c as u8)],
        code::DEFINE | code::ACCESSOR => [one(a), span(b, c as u8)],
        code::NEW_LIST => [from_b(c), NONE],
        code::APPEND => [one(a), from_b(c)],
        // The debugger looks at the whole frame.
        code::NATIVE if Native::ALL.get(insn.aux as usize).is_some_and(|n| matches!(n, Native::BreakIntoDebugger)) => return None,
        code::NATIVE => [from_b(c), NONE],
        code::THROW | code::CHECK_SET | code::SET_HIDDEN => [one(a), NONE],
        code::CLOSE if insn.aux == 0 => [(a, 2), NONE],
        code::FAIL | code::GLOBAL_OPTIONAL | code::GET_HIDDEN | code::NEW_TARGET | code::NEW_LITERAL => [NONE, NONE],
        _ => return None,
    })
}

/// The registers the instruction gives new values when it does not raise.
#[cfg(feature = "jit")]
pub(crate) fn jit_sets(insn: &lumen_vm::bytecode::Insn) -> Option<(u8, u8)> {
    use lumen_vm::bytecode::jit::ExtJit;
    match jit(insn) {
        ExtJit::Call { writes, branch: None } | ExtJit::Leaf { writes, .. } => writes,
        _ => None,
    }
}

/// [`code::NEW_RECORD`] as an `ExtLeaf`: the object, without the dispatch of [`run`]; declines
/// under memory pressure.
#[cfg(feature = "jit")]
unsafe extern "C" fn new_record_leaf(lang: *mut u8, proto: *const u8, pc: u32, regs: *mut u8) -> u32 {
    use lumen_vm::bytecode::insn::{a_of, b_of, c_of};
    let i = &mut (*(lang as *mut JsLang)).0;
    let p = &*(proto as *const lumen_vm::bytecode::Proto<JsLang>);
    let w = p.code[pc as usize];
    let (a, b, c) = (a_of(w), b_of(w), c_of(w));
    if record_busy(lang) {
        return 1;
    }
    let Some(t) = p.data.ir.as_ref().and_then(|f| f.templates.get(p.code[pc as usize + 1] as usize)) else { return 1 };
    let regs = regs as *mut Value;
    let values = (0..c).map(|k| (*regs.add(b + 2 * k + 1)).clone());
    let o = i.make_plain_object_templated(&t.props, &t.keys, values);
    *regs.add(a) = o;
    0
}

/// [`code::NEW_FROM`] of an object with plain fields only as an `ExtLeaf`.
#[cfg(feature = "jit")]
unsafe extern "C" fn new_from_leaf(lang: *mut u8, proto: *const u8, pc: u32, regs: *mut u8) -> u32 {
    let (a, b, c) = operands(proto, pc);
    let regs = regs as *mut Value;
    if record_busy(lang) {
        return 1;
    }
    let Some(o) = (*(lang as *mut JsLang)).0.copied_object(&*regs.add(b), c) else { return 1 };
    *regs.add(a) = Value::Obj(o);
    0
}

/// [`code::DEFINE_ALL`] as an `ExtLeaf`.
#[cfg(feature = "jit")]
unsafe extern "C" fn define_all_leaf(lang: *mut u8, proto: *const u8, pc: u32, regs: *mut u8) -> u32 {
    let (a, b, c) = operands(proto, pc);
    let p = &*(proto as *const lumen_vm::bytecode::Proto<JsLang>);
    let Some(t) = p.data.ir.as_ref().and_then(|f| f.templates.get(p.code[pc as usize + 1] as usize)) else { return 1 };
    let regs = regs as *const Value;
    let Value::Obj(on) = &*regs.add(a) else { return 1 };
    u32::from(!(*(lang as *const JsLang)).0.define_fields(on, t, (0..c).map(|k| &*regs.add(b + 2 * k + 1))))
}

/// The operands `a`, `b` and `c` of the instruction at `pc` of `proto`.
#[cfg(feature = "jit")]
unsafe fn operands(proto: *const u8, pc: u32) -> (usize, usize, usize) {
    use lumen_vm::bytecode::insn::{a_of, b_of, c_of};
    let w = (&(*(proto as *const lumen_vm::bytecode::Proto<JsLang>)).code)[pc as usize];
    (a_of(w), b_of(w), c_of(w))
}

/// [`code::DEFINE`] of an enumerable property as an `ExtLeaf`.
#[cfg(feature = "jit")]
unsafe extern "C" fn define_leaf(lang: *mut u8, proto: *const u8, pc: u32, regs: *mut u8) -> u32 {
    let (a, b, c) = operands(proto, pc);
    let regs = regs as *const Value;
    u32::from(!define_fast(&(*(lang as *const JsLang)).0, &*regs.add(a), &*regs.add(b), &*regs.add(c)))
}

/// [`Native::AllKeys`] as an `ExtLeaf`.
#[cfg(feature = "jit")]
unsafe extern "C" fn all_keys_leaf(lang: *mut u8, proto: *const u8, pc: u32, regs: *mut u8) -> u32 {
    let (a, b, _) = operands(proto, pc);
    let regs = regs as *mut Value;
    let Some(keys) = (*(lang as *mut JsLang)).0.for_in_list(&*regs.add(b)) else { return 1 };
    *regs.add(a) = keys;
    0
}

/// `Lang::jit_ext_words`
#[cfg(feature = "jit")]
pub(crate) fn jit_words(insn: &lumen_vm::bytecode::Insn) -> Option<lumen_vm::bytecode::jit::ExtWords> {
    use lumen_vm::bytecode::jit::{ExtWords, WordFn, WordGives};
    use crate::bytecode::shared::emit::layout::{has_key_word, KEY_MEMO};
    const CONTAINS: WordFn = WordFn {
        call: contains_word,
        inline: Some(has_key_word),
        args: 1,
        least: 1,
        gives: WordGives::Kept,
        writes: &[],
        caches: KEY_MEMO,
        releases: false,
    };
    let has = insn.opcode() == code::NATIVE && insn.aux == Native::HasAttribute as u32 && insn.c() == 2;
    has.then_some(ExtWords { call: CONTAINS, first: insn.b() as u8, dst: insn.a() as u8 })
}

/// [`Native::HasAttribute`] of an ordinary object as a `WordFn`.
#[cfg(feature = "jit")]
unsafe extern "C" fn contains_word(lang: *mut u8, on: u64, key: u64, _: u64) -> u64 {
    use crate::builtins::collections::{borrowed, kept_word};
    let (on, key) = (borrowed(on), borrowed(key));
    let i = &(*(lang as *const JsLang)).0;
    kept_word(contains(i, &on, &key).map(Value::Bool))
}

/// Whether `on` or an object it inherits from has the property `key`, when they are all ordinary.
#[cfg(feature = "jit")]
fn contains(i: &crate::interpreter::Interp, on: &Value, key: &Value) -> Option<bool> {
    let (Value::Obj(o), Value::Str(key)) = (on, key) else { return None };
    #[cfg(feature = "embed")]
    if i.has_window_proxies() {
        return None;
    }
    match i.find_str(o, key, |_| ()) {
        Some(found) => Some(found.is_some()),
        None => crate::interpreter::Interp::has_plain(o, key.as_str()),
    }
}

/// [`Native::HasAttribute`] of an ordinary object as an `ExtLeaf`.
#[cfg(feature = "jit")]
unsafe extern "C" fn contains_leaf(lang: *mut u8, proto: *const u8, pc: u32, regs: *mut u8) -> u32 {
    let i = &(*(lang as *const JsLang)).0;
    let (a, b, _) = operands(proto, pc);
    let regs = regs as *mut Value;
    let Some(has) = contains(i, &*regs.add(b), &*regs.add(b + 1)) else { return 1 };
    *regs.add(a) = Value::Bool(has);
    0
}

/// [`Native::CopyProperties`] as an `ExtLeaf`.
#[cfg(feature = "jit")]
unsafe extern "C" fn copy_leaf(lang: *mut u8, proto: *const u8, pc: u32, regs: *mut u8) -> u32 {
    let i = &(*(lang as *const JsLang)).0;
    let (a, b, c) = operands(proto, pc);
    let regs = regs as *mut Value;
    let args = std::slice::from_raw_parts(regs.add(b), c);
    let [Value::Obj(on), Value::Obj(from), excluded @ ..] = args else { return 1 };
    let mut names: [&str; 8] = [""; 8];
    let Some(names) = names.get_mut(..excluded.len()) else { return 1 };
    for (name, key) in names.iter_mut().zip(excluded) {
        let Value::Str(key) = key else { return 1 };
        *name = key.as_str();
    }
    if !i.copy_data_props_fast(on, from, names) {
        return 1;
    }
    *regs.add(a) = Value::Undefined;
    0
}

/// [`code::NEW_LIST`] as an `ExtLeaf`; declines under memory pressure.
#[cfg(feature = "jit")]
unsafe extern "C" fn list_leaf(lang: *mut u8, proto: *const u8, pc: u32, regs: *mut u8) -> u32 {
    if record_busy(lang) {
        return 1;
    }
    let (a, b, c) = operands(proto, pc);
    let regs = regs as *mut Value;
    let items = std::slice::from_raw_parts(regs.add(b), c);
    let i = &mut (*(lang as *mut JsLang)).0;
    *regs.add(a) = list_of(i, items);
    0
}

/// [`code::FORMAT`] of a string or a number as an `ExtLeaf`.
#[cfg(feature = "jit")]
unsafe extern "C" fn format_leaf(lang: *mut u8, proto: *const u8, pc: u32, regs: *mut u8) -> u32 {
    let (a, b, _) = operands(proto, pc);
    let regs = regs as *mut Value;
    let text = match &*regs.add(b) {
        Value::Str(s) => s.clone(),
        Value::Num(n) => (*(lang as *mut JsLang)).0.number_text(*n),
        _ => return 1,
    };
    *regs.add(a) = Value::Str(text);
    0
}

/// [`code::APPEND`] as an `ExtLeaf`.
#[cfg(feature = "jit")]
unsafe extern "C" fn append_leaf(_: *mut u8, proto: *const u8, pc: u32, regs: *mut u8) -> u32 {
    let (a, b, c) = operands(proto, pc);
    let regs = regs as *const Value;
    let Value::Obj(list) = &*regs.add(a) else { return 1 };
    match std::slice::from_raw_parts(regs.add(b), c) {
        items if items.iter().any(|v| matches!(v, Value::Empty)) => append(list, items.to_vec()),
        items => ext_ops::append_to(list, items.iter().cloned(), false),
    }
    0
}

/// [`code::EXTEND`] with a pristine Array that has no holes, or a Map or Set, as an `ExtLeaf`.
#[cfg(feature = "jit")]
unsafe extern "C" fn extend_leaf(lang: *mut u8, proto: *const u8, pc: u32, regs: *mut u8) -> u32 {
    let i = &mut (*(lang as *mut JsLang)).0;
    let (a, b, _) = operands(proto, pc);
    let regs = regs as *const Value;
    let (Value::Obj(list), Value::Obj(from)) = (&*regs.add(a), &*regs.add(b)) else { return 1 };
    if !crate::bytecode::iter_fast::array_ok(i, from) {
        let Some(items) = spread_entries(i, &*regs.add(b)) else { return 1 };
        append(list, items);
        return 0;
    }
    if !Gc::ptr_eq(list, from) {
        let b = from.borrow();
        let len = b.props.length_property().map(|p| p.value());
        if let (Some(all), Some(Value::Num(len))) = (b.props.packed_elements(), len) {
            if all.len() as f64 == len && !all.iter().any(crate::value::PackedValue::is_hole) {
                ext_ops::append_to(list, all.iter().map(crate::value::PackedValue::unpack), false);
                return 0;
            }
        }
    }
    let Some(items) = i.dense_array_values(from) else { return 1 };
    append(list, items);
    0
}

/// What spreading the pristine Map or Set, or an iterator of one, that is `from` gives.
#[cfg(feature = "jit")]
fn spread_entries(i: &mut Interp, from: &Value) -> Option<Vec<Value>> {
    crate::bytecode::iter_fast::coll_values(i, from).or_else(|| {
        let o = from.as_obj()?;
        let usual = crate::builtins::quick::cursor_usual(i, &*o.try_borrow().ok().filter(|b| matches!(b.call, Callable::Cursor(_)))?);
        usual.then(|| crate::builtins::collections::map_set_iter_drain(i, o))
    })
}

/// The first register of the iterator that starts a loop, and the one with what it goes over.
#[cfg(feature = "jit")]
pub(crate) fn loop_start(insn: &lumen_vm::bytecode::Insn) -> Option<(u8, u8)> {
    (insn.opcode() == code::ITERATE && insn.c() != usize::from(code::ITERATE_RECORD)).then_some((insn.a() as u8, insn.b() as u8))
}

/// The first register of the iterator that a loop left early closes.
#[cfg(feature = "jit")]
pub(crate) fn loop_close(insn: &lumen_vm::bytecode::Insn) -> Option<u8> {
    (insn.opcode() == code::CLOSE && insn.aux == 0).then_some(insn.a() as u8)
}

/// [`code::ITERATE`] of a pristine Array, Map or Set as an `ExtLeaf`. Declines anything else.
#[cfg(feature = "jit")]
unsafe extern "C" fn iterate_leaf(lang: *mut u8, proto: *const u8, pc: u32, regs: *mut u8) -> u32 {
    use lumen_vm::bytecode::insn::{a_of, b_of, c_of};
    let i = &mut (*(lang as *mut JsLang)).0;
    let p = &*(proto as *const lumen_vm::bytecode::Proto<JsLang>);
    let w = p.code[pc as usize];
    let (a, b) = (a_of(w), b_of(w));
    let regs = regs as *mut Value;
    let src = &*regs.add(b);
    let Value::Obj(o) = src else { return 1 };
    if i.terminating {
        return 1;
    }
    let held = || held_by_loop(p, c_of(w), o, |r| &*regs.add(r));
    let Some((iterator, position)) = loop_of(i, o, held) else { return 1 };
    *regs.add(a) = iterator;
    *regs.add(a + 1) = position;
    0
}

/// [`code::CLOSE`] of a loop without an iterator that has something to call as an `ExtLeaf`.
#[cfg(feature = "jit")]
unsafe extern "C" fn close_leaf(lang: *mut u8, proto: *const u8, pc: u32, regs: *mut u8) -> u32 {
    let i = &(*(lang as *const JsLang)).0;
    let (a, _, _) = operands(proto, pc);
    let regs = regs as *mut Value;
    match *regs.add(a + 1) {
        Value::Bool(true) => 0,
        Value::Num(at) if crate::bytecode::iter_fast::closes_free(i, &*regs.add(a), at) => {
            *regs.add(a + 1) = Value::Bool(true);
            0
        }
        _ => 1,
    }
}

/// How many values [`unpack_leaf`] takes at most.
#[cfg(feature = "jit")]
const TAKEN: usize = 8;

/// [`code::UNPACK`] of a pristine Array as an `ExtLeaf`.
#[cfg(feature = "jit")]
unsafe extern "C" fn unpack_leaf(lang: *mut u8, proto: *const u8, pc: u32, regs: *mut u8) -> u32 {
    let i = &(*(lang as *const JsLang)).0;
    let (a, b, c) = operands(proto, pc);
    let regs = regs as *mut Value;
    let list = &*regs.add(b);
    if c > TAKEN || !list.as_obj().is_some_and(|o| crate::bytecode::iter_fast::array_ok(i, o)) {
        return 1;
    }
    let mut found: [Value; TAKEN] = Default::default();
    for (k, to) in found.iter_mut().take(c).enumerate() {
        let Some(v) = element(list, k as f64) else { return 1 };
        *to = v.unwrap_or(Value::Undefined);
    }
    for (k, v) in found.into_iter().take(c).enumerate() {
        *regs.add(a + k) = v;
    }
    0
}

/// `JoinSpec::text`.
#[cfg(feature = "jit")]
pub(crate) fn formats(insn: &lumen_vm::bytecode::Insn) -> Option<(u8, u8)> {
    (insn.opcode() == code::FORMAT).then_some((insn.a() as u8, insn.b() as u8))
}

/// The registers that [`code::UNPACK`] sets, the first and how many, and the one it reads.
#[cfg(feature = "jit")]
pub(crate) fn unpacks(insn: &lumen_vm::bytecode::Insn) -> Option<(u8, u8, u8)> {
    (insn.opcode() == code::UNPACK).then_some((insn.a() as u8, insn.c() as u8, insn.b() as u8))
}

/// `SequenceSpec::next`: [`next_fast`] into the slot `to`.
#[cfg(feature = "jit")]
pub(crate) unsafe extern "C" fn next_leaf(lang: *mut u8, at: *mut u8, to: *mut u8) -> u32 {
    let i = &(*(lang as *mut JsLang)).0;
    let at = at as *mut Value;
    let Some(step) = next_fast(i, &*at, &mut *at.add(1)) else { return 2 };
    let has = step.is_some();
    *(to as *mut Value) = step.unwrap_or(Value::Undefined);
    u32::from(has)
}

/// `SequenceSpec::start_entries`.
///
/// # Safety
/// `lang` is the running interpreter and `over` the word of a live value.
#[cfg(feature = "jit")]
pub(crate) unsafe extern "C" fn word_start(lang: *mut u8, over: u64) -> f64 {
    let over = crate::builtins::collections::borrowed(over);
    let Value::Obj(o) = &*over else { return f64::NAN };
    crate::bytecode::iter_fast::coll_ok(&(*(lang as *const JsLang)).0, o).map_or(f64::NAN, |kind| LoopAt::start(kind).number())
}

/// How many handles of `o` the registers `reg` of a frame of `p` have that nothing reads after the
/// [`code::ITERATE`] over it whose last operand is `c`.
fn held_by_loop<'a>(p: &lumen_vm::bytecode::Proto<JsLang>, c: usize, o: &Gc, reg: impl Fn(usize) -> &'a Value) -> usize {
    let live = c.checked_sub(code::ITERATE_LAST.into()).and_then(|n| p.data.ir.as_ref()?.lives.get(n));
    let Some(live) = live else { return 0 };
    let read = |r: usize| live[r >> 6] >> (r & 63) & 1 != 0;
    (0..usize::from(p.max_stack).min(256)).filter(|&r| !read(r) && matches!(reg(r), Value::Obj(x) if Gc::ptr_eq(x, o))).count()
}

/// What a loop over `o` goes over and its position there, when it finds nothing but what the language
/// made. `held`: the handles of `o` that only the loop reads.
fn loop_of(i: &Interp, o: &Gc, held: impl Fn() -> usize) -> Option<(Value, Value)> {
    if crate::bytecode::iter_fast::array_ok(i, o) {
        return Some((Value::Obj(o.clone()), Value::Num(0.0)));
    }
    if let Some(kind) = crate::bytecode::iter_fast::coll_ok(i, o) {
        return Some((Value::Obj(o.clone()), Value::Num(LoopAt::start(kind).number())));
    }
    #[cfg(feature = "jit")]
    return crate::builtins::collections::loop_over(i, o, Gc::strong_count(o) == held());
    #[cfg(not(feature = "jit"))]
    {
        let _ = held;
        None
    }
}

fn error(l: &mut JsLang, kind: &str, message: &str) -> Value {
    let e = l.0.throw(kind, message);
    l.abrupt(e)
}

/// The text of constant `k`.
fn text(cx: &ExtCtx<'_, JsLang>, k: u32) -> Rc<str> {
    match cx.proto.consts.get(k as usize) {
        Some(Value::Str(s)) => Rc::from(s.as_str()),
        _ => Rc::from(""),
    }
}

/// The property key a value spells.
fn key_of(l: &mut JsLang, key: &Value) -> Result<Rc<str>, Value> {
    if let Value::Str(s) = key {
        return Ok(Rc::from(s.as_str()));
    }
    let k = l.0.to_property_key(key);
    let k = l.lift(k)?;
    Ok(Rc::from(k.as_str()))
}

/// The iterator, its `next` method and the state of an iterator record. The state is `true` once
/// the iterator is done; `yield*` keeps the kind of its last resume there as a number, and `for
/// await` its own state (see `crate::bytecode::for_await`).
fn record(v: &Value) -> Option<[Value; 3]> {
    let Value::Obj(o) = v else { return None };
    let b = o.borrow();
    let parts = match &b.call {
        Callable::Iterator(parts) => Some((**parts).clone()),
        _ => None,
    };
    parts
}

pub(super) fn set_state(v: &Value, state: Value) {
    if let Value::Obj(o) = v {
        if let Callable::Iterator(parts) = &mut o.borrow_mut().call {
            parts[2] = state;
        }
    }
}

fn new_record(parts: [Value; 3]) -> Value {
    let o = Object::new_bare(None);
    o.borrow_mut().call = Callable::Iterator(Box::new(parts));
    Value::Obj(o)
}

fn done(state: &Value) -> bool {
    matches!(state, Value::Bool(true))
}

/// The element of `array` at `index` as an Array Iterator finds it, `Some(None)` past the end, or
/// `None` when user code may have a say in it.
fn element(array: &Value, index: f64) -> Option<Option<Value>> {
    let Value::Obj(array) = array else { return None };
    let a = array.try_borrow().ok()?;
    if !a.ic_plain.get() || !matches!(a.exotic, Exotic::Array) {
        return None;
    }
    let len = a.props.length_property()?;
    let Value::Num(len) = len.value() else { return None };
    if index >= len {
        return Some(None);
    }
    let e = a.props.get_index(index as u32)?;
    if e.accessor() {
        return None;
    }
    Some(Some(e.value())).filter(|v| !matches!(v, Some(Value::Empty)))
}

/// [`lumen_vm::bytecode::Lang::next_value_fast`] for the iterator of [`code::ITERATE`].
/// The position is the index in an array, a [`LoopAt`] in a Map or Set, null for an iterator of
/// those whose `next` is the built-in one, and `true` once it is done.
#[inline(always)]
pub(crate) fn next_fast(i: &Interp, iterator: &Value, position: &mut Value) -> Option<Option<Value>> {
    let index = match position {
        Value::Num(at) if *at < 0.0 => {
            let step = crate::builtins::collections::loop_step(i, iterator.as_obj()?, at)?;
            if step.is_none() {
                *position = Value::Bool(true);
            }
            return Some(step);
        }
        Value::Num(index) => *index,
        Value::Null => {
            let Value::Obj(cursor) = iterator else { return None };
            let step = crate::builtins::collections::map_set_iter_try_step(i, cursor)?;
            if step.is_none() {
                *position = Value::Bool(true);
            }
            return Some(step);
        }
        Value::Bool(true) => return Some(None),
        _ => return None,
    };
    let value = element(iterator, index)?;
    *position = match value {
        Some(_) => Value::Num(index + 1.0),
        None => Value::Bool(true),
    };
    Some(value)
}

/// The next value of the iterator that [`code::ITERATE`] put in slots `at` and `at + 1`, `None` once
/// it is done. An error from it finishes it.
pub(crate) fn step(l: &mut JsLang, th: &mut Thread<JsLang>, at: usize) -> Result<Option<Value>, Value> {
    let (iterator, mut position) = (th.slot(at).clone(), th.slot(at + 1).clone());
    if let Some(value) = next_fast(&l.0, &iterator, &mut position) {
        th.window_mut(at + 1, at + 2)[0] = position;
        return Ok(value);
    }
    let Value::Num(index) = position else { return step_record(l, &iterator) };
    // A hole or an accessor element, which the Array Iterator reads with [[Get]].
    let r = l.0.get_member(&iterator, "length").and_then(|len| {
        if !matches!(len, Value::Num(n) if index < n) {
            return Ok(None);
        }
        l.0.get_member(&iterator, &(index as u64).to_string()).map(Some)
    });
    let after = if matches!(r, Ok(Some(_))) { Value::Num(index + 1.0) } else { Value::Bool(true) };
    th.window_mut(at + 1, at + 2)[0] = after;
    r.map_err(|e| l.abrupt(e))
}

/// The next value of iterator record `rec`, `None` once it is done. An error from the iterator
/// finishes it.
fn step_record(l: &mut JsLang, rec: &Value) -> Result<Option<Value>, Value> {
    let Some([iterator, next, state]) = record(rec) else { return Err(not_an_iterator(l)) };
    if done(&state) {
        return Ok(None);
    }
    match l.0.iterator_step(&iterator, &next) {
        Ok(Some(v)) => Ok(Some(v)),
        Ok(None) => {
            set_state(rec, Value::Bool(true));
            Ok(None)
        }
        Err(e) => {
            set_state(rec, Value::Bool(true));
            Err(l.abrupt(e))
        }
    }
}

fn not_an_iterator(l: &mut JsLang) -> Value {
    error(l, "TypeError", "not an iterator")
}

fn array(i: &mut Interp, items: Vec<Value>) -> Value {
    if !items.iter().any(|v| matches!(v, Value::Empty)) {
        return i.make_array(items);
    }
    let list = i.make_array(Vec::new());
    if let Value::Obj(o) = &list {
        append(o, items);
    }
    list
}

fn append(list: &Gc, items: Vec<Value>) {
    if !items.iter().any(|v| matches!(v, Value::Empty)) {
        return ext_ops::append_to(list, items, false);
    }
    for v in items {
        if matches!(v, Value::Empty) {
            ext_ops::append_to(list, std::iter::empty(), true)
        } else {
            ext_ops::append_one(list, v)
        }
    }
}

/// The elements of an array that the frontend built.
fn list_values(l: &mut JsLang, list: &Value) -> Result<Vec<Value>, Value> {
    if let Value::Obj(o) = list {
        if !l.0.mapped_arguments.contains_key(&(Gc::as_ptr(o) as usize)) {
            if let Some(values) = l.0.dense_array_values(o) {
                return Ok(values);
            }
        }
    }
    let r = l.0.iterate(list);
    l.lift(r)
}

/// The first `n` values `src` yields, padded with undefined.
fn unpack(l: &mut JsLang, src: &Value, n: usize) -> Result<Vec<Value>, Value> {
    if let Value::Obj(o) = src {
        if l.0.pristine_array_iteration(o) {
            if let Some(mut values) = l.0.dense_array_values(o) {
                values.resize(n, Value::Undefined);
                return Ok(values);
            }
        }
    }
    let r = l.0.get_iterator(src);
    let (iterator, next) = l.lift(r)?;
    let mut out = Vec::with_capacity(n);
    let mut finished = false;
    while out.len() < n {
        let step = l.0.iterator_step(&iterator, &next);
        match l.lift(step)? {
            Some(v) => out.push(v),
            None => {
                finished = true;
                break;
            }
        }
    }
    out.resize(n, Value::Undefined);
    if !finished {
        let r = l.0.iterator_close_normal(&iterator);
        l.lift(r)?;
    }
    Ok(out)
}

/// What a function defined under `key` is called.
fn shown_name(i: &Interp, key: &str) -> String {
    if Interp::is_private_key(key) {
        crate::eval::private_display(key).to_string()
    } else {
        i.fn_name_for_key(key)
    }
}

/// Give the function `f` the name `name`, whatever it was called before.
fn rename(f: &Value, name: &str) {
    if let Value::Obj(o) = f {
        o.borrow_mut().props.insert(crate::value::fn_key(1), Property::data(Value::str(name), false, false, true));
    }
}

/// Make the class whose prototype is `proto` callable as the constructor `ctor`, which Lumen IR
/// wrote, and record it as a class for the interpreter's `new`.
fn register_class(i: &mut Interp, proto: &Value, ctor: &Value) {
    let (Value::Obj(p), Value::Obj(f)) = (proto, ctor) else { return };
    let class = match p.borrow().props.get("constructor").map(|c| c.value()) {
        Some(Value::Obj(c)) => c,
        _ => return,
    };
    let user = match &f.borrow().call {
        Callable::User(u) => u.clone(),
        _ => return,
    };
    let derived = user.body.as_ref().is_some_and(|b| b.proto.data.fn_flags.get() & FN_DERIVED != 0);
    if let Some(body) = &user.body {
        body.proto.data.set_class();
    }
    let field_env = user.env.clone();
    let plan = match user.func.fields {
        Some(_) => crate::bytecode::ctor_plan::PlanState::Cold,
        None => crate::bytecode::ctor_plan::PlanState::Off,
    };
    class.borrow_mut().call = Callable::User(user);
    i.class_info.insert(
        Gc::as_ptr(&class) as usize,
        ClassInfo {
            fields: Vec::new(),
            field_env,
            derived,
            instance_initializers: Vec::new(),
            private_members: Vec::new(),
            plan,
        },
    );
    i.gc_pin(&class);
}

/// [`define`] of an enumerable property that is no function, whose name it would show.
fn define_fast(i: &Interp, on: &Value, key: &Value, value: &Value) -> bool {
    match (on, key) {
        (Value::Obj(o), Value::Str(k)) => !value.is_callable() && i.define_plain(o, k.as_str(), value),
        _ => false,
    }
}

/// Give `on` the own property `key`. Object literals and fields define it like an assignment to a
/// new property would; class members are not enumerable.
fn define(l: &mut JsLang, on: &Value, key: &Value, value: Value, enumerable: bool) -> Result<(), Value> {
    if enumerable && define_fast(&l.0, on, key, &value) {
        return Ok(());
    }
    let key = key_of(l, key)?;
    if &*key == INIT {
        register_class(&mut l.0, on, &value);
    } else if value.is_callable() {
        let name = shown_name(&l.0, &key);
        l.0.set_fn_name(&value, &name);
    }
    if enumerable || Interp::is_private_key(&key) {
        let r = l.0.define_instance_field(on, &key, value);
        return l.lift(r);
    }
    let Value::Obj(o) = on else {
        return Err(error(l, "TypeError", "cannot define a property on a value that is not an object"));
    };
    let property = match &*key {
        "prototype" if o.borrow().is_constructor => Property::data(value, false, false, false),
        "length" | "name" if !value.is_callable() && on.is_callable() => Property::data(value, false, false, true),
        _ => Property::data(value, true, false, true),
    };
    o.borrow_mut().props.insert(key, property);
    Ok(())
}

/// What `literal` of the function `f` makes, new at every level.
fn make_literal(l: &mut JsLang, f: &IrFunction, literal: &Literal) -> Result<Value, Value> {
    Ok(match literal {
        Literal::Value(v) => v.clone(),
        Literal::List(items) => {
            let items = items.iter().map(|v| make_literal(l, f, v)).collect::<Result<Vec<_>, _>>()?;
            array(&mut l.0, items)
        }
        Literal::Record(template, values) => {
            let Some(t) = f.templates.get(*template as usize) else { return Err(error(l, "TypeError", "an object literal without its template")) };
            let values = values.iter().map(|v| make_literal(l, f, v)).collect::<Result<Vec<_>, _>>()?;
            l.0.make_plain_object_templated(&t.props, &t.keys, values)
        }
        Literal::Fields(fields) => {
            let on = Value::Obj(l.0.new_object());
            for (key, value) in fields {
                let value = make_literal(l, f, value)?;
                define(l, &on, key, value, true)?;
            }
            on
        }
    })
}

pub(crate) fn run(l: &mut JsLang, th: &mut Thread<JsLang>, cx: &ExtCtx<'_, JsLang>) -> Flow {
    let (a, b, c, aux) = (cx.insn.a(), cx.insn.b(), cx.insn.c(), cx.insn.aux);
    let base = cx.base;
    let reg = |th: &Thread<JsLang>, r: usize| th.slot(base + r).clone();
    match cx.insn.opcode() {
        code::INVERT => {
            let r = crate::native_ops::unary(&mut l.0, "~", reg(th, b));
            let v = l.lift(r)?;
            th.set_slot(base + a, v);
        }
        code::FORMAT => {
            let r = l.0.to_string(&reg(th, b));
            let s = l.lift(r)?;
            th.set_slot(base + a, Value::Str(s));
        }
        code::DELETE => {
            let (on, key) = (reg(th, a), reg(th, b));
            let key = key_of(l, &key)?;
            let r = l.0.delete_prop_with(on, &key, aux != 0);
            let done = l.lift(r)?;
            th.set_slot(base + c, done);
        }
        code::BINARY => {
            let (x, y) = (reg(th, b), reg(th, c));
            let r = l.0.binary(if aux == 0 { "in" } else { "instanceof" }, x, y);
            let v = l.lift(r)?;
            th.set_slot(base + a, v);
        }
        code::DEFINE => {
            let (on, key, value) = (reg(th, a), reg(th, b), reg(th, c));
            define(l, &on, &key, value, aux & 1 != 0)?;
        }
        code::DEFINE_ALL => {
            let Some(t) = cx.proto.data.ir.as_ref().and_then(|f| f.templates.get(aux as usize)) else {
                return Err(error(l, "TypeError", "an object literal without its template"));
            };
            let on = reg(th, a);
            let done = matches!(&on, Value::Obj(o) if l.0.define_fields(o, t, (0..c).map(|k| th.slot(base + b + 2 * k + 1))));
            if !done {
                for (k, key) in t.keys.iter().enumerate() {
                    let value = reg(th, b + 2 * k + 1);
                    let r = l.0.define_instance_field(&on, key, value);
                    l.lift(r)?;
                }
            }
        }
        code::NEW_FROM => {
            let from = reg(th, b);
            let o = match l.0.copied_object(&from, c) {
                Some(o) => o,
                None => {
                    let o = l.0.new_object();
                    let r = l.0.copy_data_properties_into(&o, &from, &[]);
                    l.lift(r)?;
                    o
                }
            };
            th.set_slot(base + a, Value::Obj(o));
        }
        code::ACCESSOR => {
            let (on, key, function) = (reg(th, a), reg(th, b), reg(th, c));
            let Value::Obj(o) = on else {
                return Err(error(l, "TypeError", "cannot define an accessor on a value that is not an object"));
            };
            let key = key_of(l, &key)?;
            let setter = aux & 1 != 0;
            let shown = shown_name(&l.0, &key);
            rename(&function, &format!("{} {shown}", if setter { "set" } else { "get" }));
            let (getter, setter) = if setter { (None, Some(function)) } else { (Some(function), None) };
            if aux & 2 != 0 {
                l.0.define_accessor(&o, &key, getter, setter);
            } else {
                l.0.define_class_accessor(&o, &key, getter, setter);
            }
        }
        code::NEW_LIST => {
            let items: Vec<Value> = (0..c).map(|k| reg(th, b + k)).collect();
            let list = array(&mut l.0, items);
            th.set_slot(base + a, list);
        }
        code::NEW_RECORD => {
            let Some(t) = cx.proto.data.ir.as_ref().and_then(|f| f.templates.get(aux as usize)) else {
                return Err(error(l, "TypeError", "an object literal without its template"));
            };
            let values = (0..c).map(|k| reg(th, b + 2 * k + 1));
            let o = l.0.make_plain_object_templated(&t.props, &t.keys, values);
            th.set_slot(base + a, o);
        }
        code::NEW_LITERAL => {
            let Some((f, literal)) = cx.proto.data.ir.as_ref().and_then(|f| Some((f, f.literals.get(aux as usize)?))) else {
                return Err(error(l, "TypeError", "a literal without its contents"));
            };
            let made = make_literal(l, f, literal)?;
            th.set_slot(base + a, made);
        }
        code::NEW_OBJECT => {
            let o = if c == 0 {
                Object::new_at(Some(l.0.object_proto.clone()), aux as u8)
            } else {
                let proto = match reg(th, b) {
                    Value::Undefined => Some(l.0.object_proto.clone()),
                    Value::Null => None,
                    Value::Obj(p) => Some(p),
                    _ => return Err(error(l, "TypeError", "Class extends value does not have a valid prototype property")),
                };
                Object::new(proto)
            };
            th.set_slot(base + a, Value::Obj(o));
        }
        code::APPEND => {
            let Value::Obj(list) = reg(th, a) else { return Err(error(l, "TypeError", "cannot append to a value that is not an array")) };
            let items: Vec<Value> = (0..c).map(|k| reg(th, b + k)).collect();
            append(&list, items);
        }
        code::EXTEND => {
            let (to, from) = (reg(th, a), reg(th, b));
            let Value::Obj(list) = to else { return Err(error(l, "TypeError", "cannot append to a value that is not an array")) };
            if c == 1 {
                while let Some(v) = step(l, th, base + b)? {
                    ext_ops::append_one(&list, v);
                }
            } else {
                let all = l.0.iterate(&from);
                let all = l.lift(all)?;
                append(&list, all);
            }
        }
        code::SET_PROTOTYPE => {
            if let Value::Obj(o) = reg(th, a) {
                match reg(th, b) {
                    Value::Obj(p) => o.borrow_mut().proto = Some(p),
                    Value::Null => o.borrow_mut().proto = None,
                    _ => {}
                }
            }
        }
        code::NEW_CLASS => {
            let proto = if c == 0 {
                l.0.function_proto.clone()
            } else {
                let parent = reg(th, b);
                match &parent {
                    Value::Null => l.0.function_proto.clone(),
                    Value::Obj(p) if l.0.value_is_constructor(&parent) => p.clone(),
                    _ => return Err(error(l, "TypeError", "Class extends value is not a constructor or null")),
                }
            };
            let class = Object::new(Some(proto));
            class.borrow_mut().is_constructor = true;
            th.set_slot(base + a, Value::Obj(class));
        }
        code::THROW => return Err(reg(th, a)),
        code::FAIL => {
            let (kind, message) = match aux {
                lumen_vm::aot_abi::MISSING => ("ReferenceError", "invalid reference"),
                lumen_vm::aot_abi::BOUNDS => ("RangeError", "index out of range"),
                _ => ("TypeError", "invalid operation"),
            };
            return Err(error(l, kind, message));
        }
        code::NATIVE => {
            let Some(&which) = Native::ALL.get(aux as usize) else {
                return Err(error(l, "InternalError", "an unknown native"));
            };
            let args: Vec<Value> = (0..c).map(|k| reg(th, b + k)).collect();
            if matches!(which, Native::BreakIntoDebugger) {
                lumen_vm::bytecode::debug::stop(l, th, cx.pc);
                th.set_slot(base + a, Value::Undefined);
                return Ok(ExtFlow::Next);
            }
            let value = match native(l, which, &args) {
                Ok(v) => v,
                Err(e) if matches!(which, Native::ApplyWithReceiver) => {
                    let site = cx.proto.data.call_site(cx.pc);
                    let e = match site {
                        Some(site) => crate::bytecode::call_error(&mut l.0, cx.proto.data.chunk(), site, &args[0], crate::interpreter::Abrupt::Throw(e)),
                        None => crate::interpreter::Abrupt::Throw(e),
                    };
                    return Err(l.abrupt(e));
                }
                Err(e) => return Err(e),
            };
            th.set_slot(base + a, value);
        }
        code::CHECK_SET => {
            if matches!(th.slot(base + a), Value::Empty) {
                let name = text(cx, aux);
                return Err(error(l, "ReferenceError", &format!("cannot access '{name}' before initialization")));
            }
        }
        code::GLOBAL_OPTIONAL => {
            let name = text(cx, aux);
            let env = l.0.vm_shared.env();
            let v = match l.0.get_var(&name, &env) {
                Ok(v) => v,
                Err(e) if l.0.binding_in_tdz(&name, &env) => return Err(l.abrupt(e)),
                Err(_) => Value::Undefined,
            };
            th.set_slot(base + a, v);
        }
        code::SAME => {
            let same = match (th.slot(base + b), th.slot(base + c)) {
                (Value::Empty, Value::Empty) => true,
                (Value::Num(x), Value::Num(y)) => x == y || (x.is_nan() && y.is_nan()),
                (x, y) => crate::bytecode::shared::strict_equals(x, y),
            };
            th.set_slot(base + a, Value::Bool(same));
        }
        code::UNPACK => {
            let values = unpack(l, &reg(th, b), c)?;
            for (k, v) in values.into_iter().enumerate() {
                th.set_slot(base + a + k, v);
            }
        }
        code::ITERATE => {
            let kept_record = c == usize::from(code::ITERATE_RECORD);
            let found = match th.slot(base + b) {
                Value::Obj(o) if !kept_record => {
                    loop_of(&l.0, o, || held_by_loop(cx.proto, c, o, |r| th.slot(base + r)))
                }
                _ => None,
            };
            let (iterator, position) = match found {
                Some(found) => found,
                None => {
                    let r = l.0.get_iterator(&reg(th, b));
                    let (iterator, next) = l.lift(r)?;
                    if !kept_record && l.0.is_coll_cursor(&iterator, &next) {
                        (iterator, Value::Null)
                    } else {
                        (new_record([iterator, next, Value::Bool(false)]), Value::Undefined)
                    }
                }
            };
            th.set_slot(base + a, iterator);
            if !kept_record {
                th.set_slot(base + a + 1, position);
            }
        }
        code::CLOSE => {
            let (iterator, position) = (reg(th, a), reg(th, a + 1));
            let (mut value, mut called) = (Value::Undefined, false);
            let open = match (&position, record(&iterator)) {
                // The loop made no iterator: one with a `return` to call gets one now.
                (Value::Num(at), _) if crate::bytecode::iter_fast::closes_free(&l.0, &iterator, *at) => None,
                (Value::Num(at), _) => Some(match (LoopAt::of(*at), &iterator) {
                    (Some(at), Value::Obj(over)) => at.cursor(&l.0, over),
                    _ => l.0.new_array_iterator(&iterator),
                }),
                (Value::Null, _) => Some(iterator.clone()),
                (Value::Undefined, Some([own, _, state])) if !done(&state) => {
                    set_state(&iterator, Value::Bool(true));
                    Some(own)
                }
                _ => None,
            };
            if matches!(position, Value::Num(_) | Value::Null) {
                th.set_slot(base + a + 1, Value::Bool(true));
            }
            if let Some(iterator) = open {
                if aux == 0 {
                    let r = l.0.iterator_close_normal(&iterator);
                    l.lift(r)?;
                } else {
                    let r = l.0.get_member(&iterator, "return");
                    let method = l.lift(r)?;
                    if !matches!(method, Value::Undefined | Value::Null) {
                        let r = l.0.call(method, iterator, &[]);
                        value = l.lift(r)?;
                        called = true;
                    }
                }
            }
            if aux != 0 {
                th.set_slot(base + b, value);
                th.set_slot(base + c, Value::Bool(called));
            }
        }
        code::GET_HIDDEN => {
            let key = text(cx, aux);
            let v = l.0.global.borrow().props.get(&key).map_or(Value::Undefined, |p| p.value());
            th.set_slot(base + a, v);
        }
        code::SET_HIDDEN => {
            let key = text(cx, aux);
            let v = reg(th, a);
            l.0.global.borrow_mut().props.insert(key, Property::data(v, true, false, true));
        }
        code::NEW_TARGET => {
            let v = l.0.new_target.clone();
            th.set_slot(base + a, v);
        }
        code::GET_PARENT => {
            let name = text(cx, aux);
            let parent = l.0.prototype_of(&reg(th, c));
            if matches!(parent, Value::Undefined | Value::Null) {
                return Err(error(l, "TypeError", &format!("cannot read property '{name}' of a null super base")));
            }
            let r = l.0.get_member_recv(&parent, &name, reg(th, b));
            let v = l.lift(r)?;
            th.set_slot(base + a, v);
        }
        code::GET_PROTOTYPE => {
            let p = l.0.prototype_of(&reg(th, b));
            th.set_slot(base + a, if matches!(p, Value::Null) { Value::Undefined } else { p });
        }
        code::AWAIT => {
            return Ok(ExtFlow::Suspend { s: Suspend::Await(reg(th, b)), dst: a as u8, want: 1 });
        }
        code::DELEGATE => {
            let rec = reg(th, b);
            let Some([iterator, next, state]) = record(&rec) else { return Err(not_an_iterator(l)) };
            // The first round has nothing to send; later ones find what the resume sent in `R(a)`.
            let (received, mode) = match state {
                Value::Num(mode) => (reg(th, a), mode),
                _ => (Value::Undefined, 0.0),
            };
            let mut stack = vec![received, Value::Num(mode)];
            let r = crate::bytecode::generator::delegate_step(&mut l.0, &[iterator, next], 0, &mut stack);
            match l.lift(r)? {
                Some(result) => {
                    return Ok(ExtFlow::Suspend { s: Suspend::Yield(result), dst: a as u8, want: 1 });
                }
                None => {
                    let returning = matches!(stack.pop(), Some(Value::Bool(true)));
                    let value = stack.pop().unwrap_or_default();
                    set_state(&rec, Value::Bool(true));
                    if returning {
                        return Err(super::suspend::returning(th, cx.proto, value));
                    }
                    th.set_slot(base + a, value);
                }
            }
        }
        code::ITERATE_ASYNC => {
            let mut parts = Vec::with_capacity(3);
            let r = for_await::get_async_iter(&mut l.0, &mut parts, reg(th, b));
            l.lift(r)?;
            let state = parts.pop().unwrap_or_default();
            let next = parts.pop().unwrap_or_default();
            let iterator = parts.pop().unwrap_or_default();
            th.set_slot(base + a, new_record([iterator, next, state]));
        }
        code::ASYNC_STEP => {
            let rec = reg(th, b);
            let Some(mut parts) = record(&rec) else { return Err(not_an_iterator(l)) };
            let r = for_await::next(&mut l.0, &mut parts, 0, 1, 2);
            let [_, _, state] = parts;
            set_state(&rec, state);
            let awaited = l.lift(r)?;
            return Ok(ExtFlow::Suspend { s: Suspend::Await(awaited), dst: a as u8, want: 1 });
        }
        code::ASYNC_RESULT => {
            let Some(parts) = record(&reg(th, b)) else { return Err(not_an_iterator(l)) };
            let settled = reg(th, aux as usize);
            let mut out = Vec::with_capacity(2);
            let r = for_await::result(&mut l.0, &mut out, &parts, 2, settled);
            l.lift(r)?;
            let more = out.pop().unwrap_or(Value::Bool(false));
            let value = out.pop().unwrap_or_default();
            th.set_slot(base + a, value);
            th.set_slot(base + c, more);
        }
        code::CLOSE_ASYNC => {
            let Some(parts) = record(&reg(th, b)) else { return Err(not_an_iterator(l)) };
            let mut out = Vec::with_capacity(2);
            let r = for_await::close_call(&mut l.0, &mut out, &parts, 0, 2);
            l.lift(r)?;
            if let Some(Value::Bool(true)) = out.pop() {
                let awaited = out.pop().unwrap_or_default();
                return Ok(ExtFlow::Suspend { s: Suspend::Await(awaited), dst: a as u8, want: 1 });
            }
            return Ok(ExtFlow::Jump(aux as usize));
        }
        code::ASYNC_CHECK => {
            let Some(parts) = record(&reg(th, b)) else { return Err(not_an_iterator(l)) };
            let r = for_await::close_check(&mut l.0, &parts, 2, reg(th, a));
            l.lift(r)?;
        }
        other => return Err(error(l, "InternalError", &format!("an unknown instruction {other}"))),
    }
    Ok(ExtFlow::Next)
}

fn native(l: &mut JsLang, which: Native, args: &[Value]) -> Result<Value, Value> {
    let arg = |k: usize| args.get(k).cloned().unwrap_or_default();
    Ok(match which {
        Native::TypeName => {
            let v = arg(0);
            Value::str(if l.0.is_htmldda(&v) { "undefined" } else { v.type_of() })
        }
        Native::HasAttribute => {
            let r = l.0.binary("in", arg(1), arg(0));
            l.lift(r)?
        }
        Native::ToKey => match arg(0) {
            v @ Value::Obj(_) => {
                let key = l.0.to_property_key(&v);
                l.lift(key)?.into_value()
            }
            v => v,
        },
        Native::ObjectAssign | Native::CopyProperties => {
            let (Value::Obj(on), from) = (arg(0), arg(1)) else {
                return Err(error(l, "TypeError", "cannot copy properties to a value that is not an object"));
            };
            let mut excluded = Vec::new();
            if matches!(which, Native::CopyProperties) {
                for key in args.iter().skip(2) { excluded.push(key_of(l, key)?.to_string()); }
            }
            let r = l.0.copy_data_properties_into(&on, &from, &excluded);
            l.lift(r)?;
            Value::Undefined
        }
        Native::Freeze => {
            let v = arg(0);
            l.0.freeze_object(&v);
            v
        }
        Native::ApplyWithReceiver => {
            let list = list_values(l, &arg(2))?;
            let r = l.0.call(arg(0), arg(1), &list);
            l.lift(r)?
        }
        Native::ConstructList => {
            let list = list_values(l, &arg(1))?;
            let r = match arg(2) {
                target @ Value::Obj(_) => l.0.construct_nt(arg(0), &list, target),
                _ => l.0.construct(arg(0), &list),
            };
            l.lift(r)?
        }
        Native::ConstructorCall => {
            let (init, obj, list, target) = (arg(0), arg(1), arg(2), arg(3));
            let Value::Obj(inst) = obj else { return Ok(Value::Undefined) };
            // The instance of a derived class gets its prototype from `new.target` when the base
            // constructor starts.
            if inst.borrow().proto.is_none() {
                let r = l.0.get_member(&target, "prototype");
                let proto = match l.lift(r)? {
                    Value::Obj(p) => p,
                    _ => l.0.object_proto.clone(),
                };
                inst.borrow_mut().proto = Some(proto);
            }
            let list = list_values(l, &list)?;
            let r = crate::bytecode::construct_body(&mut l.0, &init, inst, target, &list);
            match l.lift(r)? {
                v @ Value::Obj(_) => v,
                _ => Value::Undefined,
            }
        }
        Native::RegexCompile => {
            let text = |v: Value| -> Rc<str> {
                match v {
                    Value::Str(s) => Rc::from(s.as_str()),
                    _ => Rc::from(""),
                }
            };
            let (body, flags) = (text(arg(0)), text(arg(1)));
            let r = l.0.make_regexp_literal(&body, &flags);
            l.lift(r)?
        }
        Native::NilToGlobals => match arg(0) {
            Value::Undefined | Value::Null => l.0.global_this_value(),
            other => other,
        },
        Native::ListSlice => {
            let all = list_values(l, &arg(0))?;
            let from = match arg(1) {
                Value::Num(n) if n > 0.0 => n as usize,
                _ => 0,
            };
            l.0.make_array(all.into_iter().skip(from).collect())
        }
        Native::Globals => l.0.global_this_value(),
        Native::AllKeys if let Some(keys) = l.0.for_in_list(&arg(0)) => keys,
        Native::AllKeys => {
            let keys = l.0.for_in_keys(&arg(0));
            let keys = l.lift(keys)?;
            l.0.make_array(keys)
        }
        Native::PromiseResolve => l.0.promise_resolve_checked(arg(0))?,
        Native::BreakIntoDebugger => Value::Undefined,
    })
}
