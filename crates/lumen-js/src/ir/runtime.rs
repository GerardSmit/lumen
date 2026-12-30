//! What the interpreter does for the operations of Lumen IR that its bytecode has no instruction for.
//!
//! The target ([`super::bytecode`]) writes them as extension instructions from [`ext::IR`] up, each
//! followed by one auxiliary word. Registers are relative to the frame; the auxiliary word is
//! described at each code.
//!
//! An iterator lives in a register as a record that no script can reach: the iterator, its `next`
//! method and a state (see [`record`]).
use crate::builtins::array_iterator::{given_at, iterator_at, place_of, plain_element};
use std::collections::HashMap;
use std::rc::Rc;

use lumen_vm::aot_abi::dynamic::Intrinsic;
use lumen_vm::bytecode::{ExtCtx, ExtFlow, Thread, Went};
use lumen_vm::exec::Suspend;
use lumen_vm::ir::Const;

use crate::bytecode::shared::{extension as ext, JsLang, Literal, Template, FN_DERIVED};
use crate::ast::ImportPhase;
use crate::builtins::collections::LoopAt;
use crate::bytecode::generator::{self, Delegated};
use crate::bytecode::{ext_ops, for_await};
use crate::interpreter::{ClassInfo, Interp};
use crate::value::{Callable, Exotic, Gc, Kinds, Object, Property, Value};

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
    /// `R(a)` is the function [`super::library::HELPERS`] lists at aux, which is made on its first use.
    pub const GET_HELPER: u8 = ext::IR + 15;
    /// `R(a)` is the `import.meta` of the module.
    pub const IMPORT_META: u8 = ext::IR + 21;
    /// `R(a)[key] = R(c)` as strict code does it, in a function that is not strict. The key is the
    /// constant at aux, or `R(b)` for [`IN_REGISTER`].
    pub const SET_STRICT: u8 = ext::IR + 22;
    pub const IN_REGISTER: u32 = u32::MAX;
    /// `R(a)` is the value of the entry `R(b + 1)` of the object `R(b)` itself, which has it. The aux
    /// word names the key and the cache of the site (`IrFunction::own_keys`).
    pub const GET_OWN: u8 = ext::IR + 37;
    /// The entry `R(b + 1)` of the object `R(b)` itself, which has it, gets the value `R(b + 2)`.
    /// `R(a)` becomes undefined. The aux word is that of [`GET_OWN`].
    pub const SET_OWN: u8 = ext::IR + 38;
    /// The same for the object `R(b)` itself, which has no such entry and gets it.
    pub const ADD_OWN: u8 = ext::IR + 43;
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
    /// Failures of a loop that calls its iterator.
    pub const NOT_ITERABLE: u32 = 1;
    pub const NO_ITERATOR: u32 = 2;
    pub const NO_RESULT: u32 = 3;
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
    /// Suspend until `R(b)` settles; `R(a)` receives its value. C is 1 when `R(b)` is the result of
    /// the call right before, with only copies of it in between, and nothing else reads it: an async
    /// callee that finished may then leave its value there instead of a promise for it.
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
    pub const NEW_LITERAL: u8 = ext::IR + 41;
    /// `R(a)` is a new object with what a spread of `R(b)` gives, and room for aux properties more.
    pub const NEW_COPY: u8 = ext::IR + 42;
    /// [`Native::CopyProperties`] of `R(B), R(B+1), ...`, `C` in all, with the inline cache `aux`.
    pub const COPY_FIELDS: u8 = ext::IR + 44;
    /// One round of `yield*` in an async generator over the iterator record `R(b)`: suspend until
    /// something settles or is sent, or put the final value in `R(a)`. A resume writes what it
    /// sends to `R(a)` and runs it again.
    pub const DELEGATE_ASYNC: u8 = ext::IR + 39;
    /// `R(a)` is the function behind `import()` in the module or script that runs.
    pub const IMPORT: u8 = ext::IR + 40;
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
    ConstructList,
    RegexCompile,
    NilToGlobals,
    ListSlice,
    Globals,
    AllKeys,
    PromiseResolve,
    BreakIntoDebugger,
    CopyProperties,
    ShareElement,
    HasGlobal,
    GetOwn,
    SetOwn,
    AddOwn,
    OwnName,
    HasOwn,
    ToObject,
    IsClosing,
    GetFieldFor,
    NameFunction,
    DeclareFunction,
    ToDouble,
}

impl Native {
    const ALL: [Native; 27] = [
        Self::TypeName, Self::HasAttribute, Self::ToKey, Self::ObjectAssign, Self::Freeze,
        Self::ConstructList, Self::RegexCompile, Self::NilToGlobals, Self::ListSlice,
        Self::Globals, Self::AllKeys, Self::PromiseResolve, Self::BreakIntoDebugger, Self::CopyProperties,
        Self::ShareElement, Self::HasGlobal, Self::GetOwn, Self::SetOwn, Self::AddOwn, Self::OwnName, Self::HasOwn, Self::ToObject,
        Self::IsClosing, Self::GetFieldFor, Self::NameFunction, Self::DeclareFunction,
        Self::ToDouble,
    ];

    pub(crate) fn of(id: Intrinsic) -> Option<Native> {
        Some(match id {
            Intrinsic::TypeName => Self::TypeName,
            Intrinsic::HasAttribute => Self::HasAttribute,
            Intrinsic::ToKey => Self::ToKey,
            Intrinsic::ObjectAssign => Self::ObjectAssign,
            Intrinsic::CopyProperties => Self::CopyProperties,
            Intrinsic::Freeze => Self::Freeze,
            Intrinsic::ConstructList => Self::ConstructList,
            Intrinsic::RegexCompile => Self::RegexCompile,
            Intrinsic::NilToGlobals => Self::NilToGlobals,
            Intrinsic::ListSlice => Self::ListSlice,
            Intrinsic::Globals => Self::Globals,
            Intrinsic::AllKeys => Self::AllKeys,
            Intrinsic::PromiseResolve => Self::PromiseResolve,
            Intrinsic::BreakIntoDebugger => Self::BreakIntoDebugger,
            Intrinsic::ShareElement => Self::ShareElement,
            Intrinsic::HasGlobal => Self::HasGlobal,
            Intrinsic::GetOwn => Self::GetOwn,
            Intrinsic::SetOwn => Self::SetOwn,
            Intrinsic::AddOwn => Self::AddOwn,
            Intrinsic::OwnName => Self::OwnName,
            Intrinsic::HasOwn => Self::HasOwn,
            Intrinsic::ToObject => Self::ToObject,
            Intrinsic::IsClosing => Self::IsClosing,
            Intrinsic::GetFieldFor => Self::GetFieldFor,
            Intrinsic::NameFunction => Self::NameFunction,
            Intrinsic::DeclareFunction => Self::DeclareFunction,
            Intrinsic::ToDouble => Self::ToDouble,
            _ => return None,
        })
    }
}

/// The key of the constructor on the prototype of a class that Lumen IR wrote. Defining it makes
/// the class callable (see [`register_class`]); `super(...)` finds the parent's there.
const INIT: &str = "\u{0}init";

/// Whether the instruction continues at an address that its aux word holds.
pub(crate) fn jumps(op: u8) -> bool {
    op == code::CLOSE_ASYNC
}

/// Whether the instruction always raises.
pub(crate) fn raises(op: u8) -> bool {
    matches!(op, code::FAIL | code::THROW)
}

/// How native code runs an instruction.
#[cfg(feature = "jit")]
pub(crate) fn jit(insn: &lumen_vm::bytecode::Insn) -> lumen_vm::bytecode::jit::ExtJit {
    use lumen_vm::bytecode::jit::ExtJit;
    let (a, c) = (insn.a() as u8, insn.c() as u8);
    let writes = match insn.opcode() {
        code::AWAIT | code::DELEGATE | code::DELEGATE_ASYNC | code::ITERATE_ASYNC | code::ASYNC_STEP | code::ASYNC_RESULT | code::CLOSE_ASYNC
        | code::ASYNC_CHECK => return ExtJit::Deopt,
        code::CLOSE if insn.aux != 0 => return ExtJit::Deopt,
        // The hole (tag 1) raises; anything else passes.
        code::CHECK_SET => return ExtJit::Move { dst: a, src: a, deny: 1 << 1, holes: true },
        code::NEW_RECORD => return ExtJit::Leaf { writes: Some((a, 1)), leaf: new_record_leaf },
        code::NEW_COPY => return ExtJit::Leaf { writes: Some((a, 1)), leaf: new_copy_leaf },
        code::COPY_FIELDS => return ExtJit::Leaf { writes: Some((a, 1)), leaf: copy_leaf },
        code::NEW_OBJECT if c == 0 => return ExtJit::Leaf { writes: Some((a, 1)), leaf: new_object_leaf },
        code::ITERATE if c != code::ITERATE_RECORD => return ExtJit::Leaf { writes: Some((a, 2)), leaf: iterate_leaf },
        code::DEFINE if insn.aux & 1 != 0 => return ExtJit::Leaf { writes: None, leaf: define_leaf },
        code::NATIVE => match Native::ALL.get(insn.aux as usize) {
            // Only an object converts.
            Some(Native::ToKey) => {
                return ExtJit::Move { dst: a, src: insn.b() as u8, deny: 1 << crate::bytecode::shared::emit::TAG_OBJ, holes: false };
            }
            // Only `undefined` (tag 0) and `null` (tag 2) stand for the global object.
            Some(Native::NilToGlobals) => return ExtJit::Move { dst: a, src: insn.b() as u8, deny: 1 << 0 | 1 << 2, holes: false },
            Some(Native::AllKeys) => return ExtJit::Leaf { writes: Some((a, 1)), leaf: all_keys_leaf },
            Some(Native::TypeName) => return ExtJit::Leaf { writes: Some((a, 1)), leaf: type_name_leaf },
            Some(Native::HasAttribute) if c == 2 => return ExtJit::Leaf { writes: Some((a, 1)), leaf: contains_leaf },
            Some(Native::HasOwn) => {
                return ExtJit::Leaf { writes: Some((a, 1)), leaf: own_leaf };
            }
            _ => Some((a, 1)),
        },
        code::GET_OWN | code::SET_OWN | code::ADD_OWN => {
            use lumen_vm::bytecode::jit::OwnUse;
            let how = match insn.opcode() {
                code::GET_OWN => OwnUse::Get,
                code::SET_OWN => OwnUse::Put,
                _ => OwnUse::Add,
            };
            return ExtJit::Own { dst: a, on: insn.b() as u8, how, site: insn.aux >> 16, leaf: own_site_leaf };
        }
        code::GET_PARENT => return ExtJit::Leaf { writes: Some((a, 1)), leaf: parent_leaf },
        code::NEW_TARGET => return ExtJit::Leaf { writes: Some((a, 1)), leaf: target_leaf },
        code::BINARY => return ExtJit::Leaf { writes: Some((a, 1)), leaf: binary_leaf },
        code::NEW_LIST => return ExtJit::Leaf { writes: Some((a, 1)), leaf: list_leaf },
        code::NEW_LITERAL if insn.b() == 1 => return ExtJit::Leaf { writes: Some((a, 1)), leaf: pattern_leaf },
        code::FORMAT => return ExtJit::Leaf { writes: Some((a, 1)), leaf: format_leaf },
        code::APPEND => return ExtJit::Leaf { writes: None, leaf: append_leaf },
        code::EXTEND if c == 0 => return ExtJit::Leaf { writes: None, leaf: extend_leaf },
        code::EXTEND => return ExtJit::Leaf { writes: Some((insn.b() as u8 + 1, 1)), leaf: rest_leaf },
        code::CLOSE => return ExtJit::Leaf { writes: None, leaf: close_leaf },
        code::DELETE => Some((c, 1)),
        code::UNPACK if c > 0 => return ExtJit::Leaf { writes: Some((a, c)), leaf: unpack_leaf },
        code::UNPACK => None,
        code::DEFINE | code::ACCESSOR | code::SET_PROTOTYPE | code::THROW | code::FAIL
        | code::SET_HIDDEN | code::SET_STRICT => None,
        _ => Some((a, 1)),
    };
    ExtJit::Call { writes, branch: None }
}

/// The object literal an instruction makes.
#[cfg(feature = "jit")]
pub(crate) fn jit_record(
    p: &lumen_vm::bytecode::Proto<JsLang>,
    insn: &lumen_vm::bytecode::Insn,
) -> Option<lumen_vm::bytecode::jit::RecordMake<JsLang>> {
    use crate::bytecode::shared::emit::records;
    use lumen_vm::bytecode::jit::{RecordField, RecordMake, MOST_VALUES};
    if insn.opcode() == code::NEW_LIST {
        let (first, count) = (insn.b(), insn.c());
        return (count <= MOST_VALUES).then(|| RecordMake {
            dst: insn.a() as u8,
            clears: 0,
            fields: (first..first + count).map(|r| RecordField::Reg(r as u8)).collect(),
            of: std::sync::Arc::new(records::List::of(count)),
            by: None,
            next: None,
            fill: None,
        });
    }
    if insn.opcode() == code::NEW_LITERAL {
        let Literal::Pattern(pattern) = p.data.ir.as_ref()?.literals.get(insn.aux as usize)? else { return None };
        return Some(RecordMake {
            dst: insn.a() as u8,
            clears: 0,
            fields: vec![RecordField::Const(&pattern.first)],
            of: std::sync::Arc::new(records::Matcher(&**pattern)),
            by: None,
            next: None,
            fill: None,
        });
    }
    if insn.opcode() != code::NEW_RECORD {
        return None;
    }
    let template = p.data.ir.as_ref()?.templates.get(insn.aux as usize)?;
    let (first, count) = (insn.b() + 1, insn.c());
    (template.keys.len() == count && first + 2 * count <= 256).then(|| RecordMake {
        dst: insn.a() as u8,
        clears: 0,
        fields: (0..count).map(|k| RecordField::Reg((first + 2 * k) as u8)).collect(),
        of: std::sync::Arc::new(records::Literal(template)),
        by: None,
        next: None,
        fill: None,
    })
}

pub(crate) fn list_of(i: &mut Interp, items: &[Value]) -> Value {
    if items.iter().any(|v| matches!(v, Value::Empty)) { array(i, items.to_vec()) } else { i.make_array_iter(items.iter().cloned()) }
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
        code::ITERATE | code::INVERT | code::FORMAT | code::UNPACK | code::GET_PROTOTYPE => [one(b), NONE],
        code::NEW_OBJECT if c == 0 => [NONE, NONE],
        code::NEW_OBJECT | code::NEW_CLASS | code::NEW_COPY => [one(b), NONE],
        code::BINARY | code::SAME | code::GET_PARENT => [one(b), one(c as u8)],
        code::DELETE | code::SET_PROTOTYPE => [one(a), one(b)],
        code::EXTEND => [one(a), (b, 1 + c as u8)],
        code::DEFINE | code::ACCESSOR => [one(a), span(b, c as u8)],
        code::NEW_LIST | code::COPY_FIELDS => [from_b(c), NONE],
        code::GET_OWN => [from_b(2), NONE],
        code::SET_OWN | code::ADD_OWN => [from_b(3), NONE],
        code::APPEND => [one(a), from_b(c)],
        // The debugger looks at the whole frame.
        code::NATIVE if Native::ALL.get(insn.aux as usize).is_some_and(|n| matches!(n, Native::BreakIntoDebugger)) => return None,
        code::NATIVE => [from_b(c), NONE],
        code::THROW | code::CHECK_SET | code::SET_HIDDEN => [one(a), NONE],
        code::CLOSE if insn.aux == 0 => [(a, 2), NONE],
        code::FAIL | code::GLOBAL_OPTIONAL | code::GET_HIDDEN | code::GET_HELPER | code::IMPORT_META | code::IMPORT | code::NEW_TARGET
        | code::NEW_LITERAL => [NONE, NONE],
        _ => return None,
    })
}

/// The registers the instruction gives new values when it does not raise.
#[cfg(feature = "jit")]
pub(crate) fn jit_sets(insn: &lumen_vm::bytecode::Insn) -> Option<(u8, u8)> {
    use lumen_vm::bytecode::jit::ExtJit;
    match jit(insn) {
        ExtJit::Call { writes, branch: None } | ExtJit::Leaf { writes, .. } => writes,
        ExtJit::Own { dst, .. } => Some((dst, 1)),
        ExtJit::Move { dst, src, .. } if dst != src => Some((dst, 1)),
        _ => None,
    }
}

/// [`code::NEW_RECORD`] as an `ExtLeaf`: the object, without the dispatch of [`run`]; declines
/// under memory pressure.
#[cfg(feature = "jit")]
unsafe extern "C" fn new_record_leaf(lang: *mut u8, proto: *const u8, pc: u32, regs: *mut u8) -> u32 {
    new_record_moving(lang, proto, pc, regs, 0)
}

/// A literal takes over a dead register's reference. Live inputs keep theirs.
#[cfg(feature = "jit")]
#[inline]
fn field_input(slot: &mut Value, k: usize, moved: u32) -> Value {
    if k < u32::BITS as usize && moved >> k & 1 != 0 {
        std::mem::replace(slot, Value::Undefined)
    } else {
        slot.clone()
    }
}

#[cfg(all(test, feature = "jit"))]
#[test]
fn literal_inputs_move_only_the_selected_references() {
    let child = Object::new(None);
    let mut slot = Value::Obj(child.clone());
    let live = field_input(&mut slot, 1, 1 << 31);
    assert_eq!(Gc::strong_count(&child), 3);
    let last = field_input(&mut slot, 31, 1 << 31);
    assert!(matches!(slot, Value::Undefined));
    assert_eq!(Gc::strong_count(&child), 3);
    drop((live, last));
    assert_eq!(Gc::strong_count(&child), 1);
}

#[cfg(feature = "jit")]
#[inline]
pub(crate) unsafe extern "C" fn new_record_moving(lang: *mut u8, proto: *const u8, pc: u32, regs: *mut u8, moved: u32) -> u32 {
    use lumen_vm::bytecode::insn::{a_of, b_of, c_of};
    if crate::bytecode::shared::emit::records::record_busy(lang) {
        return 1;
    }
    let i = &mut (*(lang as *mut JsLang)).0;
    let p = &*(proto as *const lumen_vm::bytecode::Proto<JsLang>);
    let w = p.code[pc as usize];
    let (a, b, c) = (a_of(w), b_of(w), c_of(w));
    let Some(t) = p.data.ir.as_ref().and_then(|f| f.templates.get(p.code[pc as usize + 1] as usize)) else { return 1 };
    let regs = regs as *mut Value;
    let values = (0..c).map(|k| field_input(&mut *regs.add(b + 2 * k + 1), k, moved));
    let o = i.make_plain_object_templated(&t.props, &t.keys, values);
    *regs.add(a) = o;
    0
}

/// [`code::NEW_LITERAL`] of a pattern as an `ExtLeaf`; declines under memory pressure.
#[cfg(feature = "jit")]
unsafe extern "C" fn pattern_leaf(lang: *mut u8, proto: *const u8, pc: u32, regs: *mut u8) -> u32 {
    let p = &*(proto as *const lumen_vm::bytecode::Proto<JsLang>);
    let literal = p.data.ir.as_ref().and_then(|f| f.literals.get(p.code[pc as usize + 1] as usize));
    let Some(Literal::Pattern(pattern)) = literal.filter(|_| !crate::bytecode::shared::emit::records::record_busy(lang)) else { return 1 };
    let Ok(o) = pattern.object(&mut (*(lang as *mut JsLang)).0) else { return 1 };
    *(regs as *mut Value).add(operands(proto, pc).0) = o;
    0
}

/// What a [`code::NEW_OBJECT`] with this aux word makes: its low byte tells the place, the others for how
/// many properties.
fn empty_object(i: &Interp, aux: u32) -> Gc {
    i.sized_object(aux as u8, (aux >> 8) as usize)
}

/// [`code::NEW_OBJECT`] without a prototype of its own as an `ExtLeaf`; declines under memory pressure.
#[cfg(feature = "jit")]
unsafe extern "C" fn new_object_leaf(lang: *mut u8, proto: *const u8, pc: u32, regs: *mut u8) -> u32 {
    if crate::bytecode::shared::emit::records::record_busy(lang) {
        return 1;
    }
    let p = &*(proto as *const lumen_vm::bytecode::Proto<JsLang>);
    let (a, _, _) = operands(proto, pc);
    let o = empty_object(&(*(lang as *const JsLang)).0, p.code[pc as usize + 1]);
    *(regs as *mut Value).add(a) = Value::Obj(o);
    0
}

/// [`code::NEW_COPY`] of an object that needs no code of its own to be read as an `ExtLeaf`; declines
/// under memory pressure.
#[cfg(feature = "jit")]
unsafe extern "C" fn new_copy_leaf(lang: *mut u8, proto: *const u8, pc: u32, regs: *mut u8) -> u32 {
    if crate::bytecode::shared::emit::records::record_busy(lang) {
        return 1;
    }
    let p = &*(proto as *const lumen_vm::bytecode::Proto<JsLang>);
    let (a, b, c) = operands(proto, pc);
    let regs = regs as *mut Value;
    let Some(o) = (*(lang as *const JsLang)).0.copy_object(&*regs.add(b), c) else { return 1 };
    note_copied(&*regs.add(b), p.ic(p.code[pc as usize + 1] as usize));
    *regs.add(a) = Value::Obj(o);
    0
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

/// What `typeof` gives for `v`: one of the texts that stay.
fn type_name(i: &crate::interpreter::Interp, v: &Value) -> Value {
    Value::Str(crate::jstr::type_name(if i.is_htmldda(v) { "undefined" } else { v.type_of() }))
}

/// [`Native::TypeName`] as an `ExtLeaf`.
#[cfg(feature = "jit")]
unsafe extern "C" fn type_name_leaf(lang: *mut u8, proto: *const u8, pc: u32, regs: *mut u8) -> u32 {
    let (a, b, _) = operands(proto, pc);
    let regs = regs as *mut Value;
    *regs.add(a) = type_name(&(*(lang as *const JsLang)).0, &*regs.add(b));
    0
}

/// [`type_name_leaf`] on words.
#[cfg(feature = "jit")]
unsafe extern "C" fn type_name_word(lang: *mut u8, of: u64, _: u64, _: u64) -> u64 {
    use crate::builtins::collections::{borrowed, kept_word};
    kept_word(Some(type_name(&(*(lang as *const JsLang)).0, &borrowed(of))))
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

/// [`all_keys_leaf`] on words.
#[cfg(feature = "jit")]
unsafe extern "C" fn all_keys_word(lang: *mut u8, of: u64, _: u64, _: u64) -> u64 {
    crate::builtins::string_words::own_word((*(lang as *mut JsLang)).0.for_in_list(&crate::builtins::collections::borrowed(of)))
}

/// Whether the instruction is `instanceof`.
#[cfg(feature = "jit")]
pub(crate) fn is_instance_of(insn: &lumen_vm::bytecode::Insn) -> bool {
    insn.opcode() == code::BINARY && insn.aux != 0
}

/// Whether the instruction asks for a property of an object itself.
#[cfg(feature = "jit")]
pub(crate) fn asks_own(insn: &lumen_vm::bytecode::Insn) -> bool {
    insn.opcode() == code::NATIVE && insn.c() == 2 && matches!(Native::ALL.get(insn.aux as usize), Some(Native::HasOwn))
}

/// `Lang::jit_ext_words`
#[cfg(feature = "jit")]
pub(crate) fn jit_words(insn: &lumen_vm::bytecode::Insn) -> Option<lumen_vm::bytecode::jit::ExtWords> {
    use lumen_vm::bytecode::jit::{ExtWords, WordFn, WordGives};
    use crate::bytecode::shared::emit::layout::{has_key_word, instance_word, KEY_MEMO};
    const CONTAINS: WordFn = WordFn {
        call: contains_word,
        inline: Some(has_key_word),
        args: 1,
        least: 1,
        gives: WordGives::Truth,
        writes: &[],
        caches: KEY_MEMO,
        releases: false,
        spares_numbers: false,
        makes: None,
        wide: None, many: None, counts: None,
    };
    const KEYS: WordFn = WordFn {
        call: all_keys_word,
        inline: None,
        args: 0,
        least: 0,
        gives: WordGives::Own,
        writes: crate::bytecode::shared::emit::layout::LIST_WRITES,
        caches: &[],
        ..CONTAINS
    };
    const TYPE_NAME: WordFn = WordFn { call: type_name_word, inline: None, args: 0, least: 0, gives: WordGives::Kept, caches: &[], ..CONTAINS };
    const INSTANCE_OF: WordFn = WordFn { call: instance_of_word, inline: Some(instance_word), caches: &[], ..CONTAINS };
    let [a, b, c] = [insn.a(), insn.b(), insn.c()].map(|r| r as u8);
    let (call, on, with) = match insn.opcode() {
        code::NATIVE if insn.aux == Native::HasAttribute as u32 && c == 2 => (CONTAINS, b, b + 1),
        code::NATIVE if insn.aux == Native::AllKeys as u32 => (KEYS, b, 0),
        code::NATIVE if insn.aux == Native::TypeName as u32 => (TYPE_NAME, b, 0),
        code::BINARY if is_instance_of(insn) => (INSTANCE_OF, b, c),
        code::BINARY => (CONTAINS, c, b),
        _ => return None,
    };
    Some(ExtWords { call, from: [on, with, 0], dst: a })
}

/// `instanceof` as a `WordFn`, where no code runs for it and nothing is thrown.
#[cfg(feature = "jit")]
unsafe extern "C" fn instance_of_word(lang: *mut u8, v: u64, class: u64, _: u64) -> u64 {
    use crate::builtins::collections::{borrowed, kept_word};
    let i = &(*(lang as *const JsLang)).0;
    kept_word(i.plain_instance(&borrowed(v), &borrowed(class)).map(Value::Bool))
}

/// [`code::BINARY`] as an `ExtLeaf`, where no code runs for it and nothing is thrown.
#[cfg(feature = "jit")]
unsafe extern "C" fn binary_leaf(lang: *mut u8, proto: *const u8, pc: u32, regs: *mut u8) -> u32 {
    let i = &(*(lang as *const JsLang)).0;
    let p = &*(proto as *const lumen_vm::bytecode::Proto<JsLang>);
    let (a, b, c) = operands(proto, pc);
    let regs = regs as *mut Value;
    let (x, y) = (&*regs.add(b), &*regs.add(c));
    let is = if p.code[pc as usize + 1] == 0 { contains(i, y, x) } else { i.plain_instance(x, y) };
    let Some(is) = is else { return 1 };
    *regs.add(a) = Value::Bool(is);
    0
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
    let Value::Obj(o) = on else { return None };
    #[cfg(feature = "embed")]
    if i.has_window_proxies() {
        return None;
    }
    let key = match key {
        Value::Num(n) => return crate::interpreter::Interp::has_plain_index(o, crate::eval::array_index(*n)?),
        Value::Str(key) => key,
        _ => return None,
    };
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

/// Have the inline cache `site` know the shape of `from`, whose properties were copied there, if they are
/// all plain ones: native code copies by it.
#[cfg(not(feature = "jit"))]
fn note_copied(_: &Value, _: &std::cell::Cell<crate::bytecode::IcState>) {}
#[cfg(feature = "jit")]
fn note_copied(from: &Value, site: &std::cell::Cell<crate::bytecode::IcState>) {
    let Value::Obj(from) = from else { return };
    let Ok(b) = from.try_borrow() else { return };
    let shape = b.props.shape();
    let known = |way: crate::bytecode::IcState| way.depth == 0 && way.recv_shape == shape;
    // SAFETY: the site is one of a prototype.
    if known(site.get()) || unsafe { crate::bytecode::PropCaches::ways(site) }.any(|way| known(way.get())) {
        return;
    }
    let plain = b.is_plain(Kinds::ORDINARY) && shape & crate::value::SHAPE_ODD == 0;
    if plain && b.props.all_plain() && b.props.names().is_some() {
        // SAFETY: as above.
        unsafe { crate::bytecode::PropCaches::insert(site, crate::bytecode::IcState { recv_shape: shape, depth: 0, ..crate::bytecode::IcState::EMPTY }) };
    }
}

/// What the instruction copies fields to.
#[cfg(feature = "jit")]
pub(crate) fn copies(insn: &lumen_vm::bytecode::Insn) -> Option<lumen_vm::bytecode::jit::CopyUse> {
    use lumen_vm::bytecode::jit::CopyUse;
    let (dst, b) = (insn.a() as u8, insn.b() as u8);
    match insn.opcode() {
        code::NEW_COPY => Some(CopyUse::New { dst, from: b }),
        code::COPY_FIELDS => Some(CopyUse::Into { dst, on: b, from: b + 1, without: insn.c() as u8 - 2 }),
        _ => None,
    }
}

/// [`code::COPY_FIELDS`] as an `ExtLeaf`.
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
    let p = &*(proto as *const lumen_vm::bytecode::Proto<JsLang>);
    note_copied(&args[1], p.ic(p.code[pc as usize + 1] as usize));
    *regs.add(a) = Value::Undefined;
    0
}

/// [`code::GET_OWN`], [`code::SET_OWN`] and [`code::ADD_OWN`] as an `ExtLeaf`.
#[cfg(feature = "jit")]
unsafe extern "C" fn own_site_leaf(_: *mut u8, proto: *const u8, pc: u32, regs: *mut u8) -> u32 {
    let (a, b, _) = operands(proto, pc);
    let p = &*(proto as *const lumen_vm::bytecode::Proto<JsLang>);
    let (which, count) = own_native(lumen_vm::bytecode::insn::op_of(p.code[pc as usize]));
    let regs = regs as *mut Value;
    let args = std::slice::from_raw_parts(regs.add(b), count);
    let Some(value) = own_at(p, which, p.code[pc as usize + 1], args) else { return 1 };
    *regs.add(a) = value;
    0
}

/// [`own_entry`] as an `ExtLeaf`.
#[cfg(feature = "jit")]
unsafe extern "C" fn own_leaf(_: *mut u8, proto: *const u8, pc: u32, regs: *mut u8) -> u32 {
    let (a, b, c) = operands(proto, pc);
    let which = (&(*(proto as *const lumen_vm::bytecode::Proto<JsLang>)).code)[pc as usize + 1];
    let regs = regs as *mut Value;
    let Some(&which) = Native::ALL.get(which as usize) else { return 1 };
    let Some(value) = own_entry(which, std::slice::from_raw_parts(regs.add(b), c)) else { return 1 };
    *regs.add(a) = value;
    0
}

/// [`code::GET_PARENT`] of a data property as an `ExtLeaf`.
#[cfg(feature = "jit")]
unsafe extern "C" fn parent_leaf(_: *mut u8, proto: *const u8, pc: u32, regs: *mut u8) -> u32 {
    let (a, _, c) = operands(proto, pc);
    let p = &*(proto as *const lumen_vm::bytecode::Proto<JsLang>);
    let Some(Value::Str(name)) = p.consts.get(p.code[pc as usize + 1] as usize) else { return 1 };
    let regs = regs as *mut Value;
    let Some(value) = inherited(&*regs.add(c), name.as_str()) else { return 1 };
    *regs.add(a) = value;
    0
}

/// [`code::NEW_TARGET`] as an `ExtLeaf`.
#[cfg(feature = "jit")]
unsafe extern "C" fn target_leaf(lang: *mut u8, proto: *const u8, pc: u32, regs: *mut u8) -> u32 {
    let (a, ..) = operands(proto, pc);
    *(regs as *mut Value).add(a) = (*(lang as *mut JsLang)).0.new_target.clone();
    0
}

/// [`code::NEW_LIST`] as an `ExtLeaf`; declines under memory pressure.
#[cfg(feature = "jit")]
unsafe extern "C" fn list_leaf(lang: *mut u8, proto: *const u8, pc: u32, regs: *mut u8) -> u32 {
    list_moving(lang, proto, pc, regs, 0)
}

#[cfg(feature = "jit")]
#[inline]
pub(crate) unsafe extern "C" fn list_moving(lang: *mut u8, proto: *const u8, pc: u32, regs: *mut u8, moved: u32) -> u32 {
    if crate::bytecode::shared::emit::records::record_busy(lang) {
        return 1;
    }
    let (a, b, c) = operands(proto, pc);
    let regs = regs as *mut Value;
    let items = std::slice::from_raw_parts_mut(regs.add(b), c);
    let i = &mut (*(lang as *mut JsLang)).0;
    let list = if moved == 0 || items.iter().any(|v| matches!(v, Value::Empty)) {
        list_of(i, items)
    } else {
        i.make_array_iter(items.iter_mut().enumerate().map(|(k, slot)| field_input(slot, k, moved)))
    };
    *regs.add(a) = list;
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
    let note = |n| (*(proto as *const lumen_vm::bytecode::Proto<JsLang>)).jit.note_count(pc as usize + 1, n);
    if !crate::bytecode::iter_fast::array_ok(i, from) {
        if let Some(items) = crate::builtins::spread_matches(i, from) {
            note(usize::MAX);
            ext_ops::append_words(list, items);
            return 0;
        }
        let Some(items) = spread_entries(i, &*regs.add(b)) else { return 1 };
        note(usize::MAX);
        append(list, items);
        return 0;
    }
    if extend_array_leaf(list, from, note) == 0 {
        return 0;
    }
    let Some(items) = i.dense_array_values(from) else { return 1 };
    note(usize::MAX);
    append(list, items);
    0
}

/// The array part of the spread leaf, after the iteration proof. Use the same copy and
/// count during warmup: one unknown count would rule out a fixed-size spread for good.
/// Returns the leaf status (zero on success, one with the destination untouched).
#[inline]
fn extend_array_leaf(list: &Gc, from: &Gc, note: impl FnOnce(usize)) -> u32 {
    if !Gc::ptr_eq(list, from) {
        let b = from.borrow();
        if let Some(all) = b.props.full_packed() {
            note(all.len());
            if !ext_ops::append_run(list, all) {
                ext_ops::append_to(list, all.iter().map(crate::value::PackedValue::unpack), false);
            }
            return 0;
        }
    }
    1
}

/// [`code::EXTEND`] with what an iterator has left as an `ExtLeaf`.
#[cfg(feature = "jit")]
unsafe extern "C" fn rest_leaf(lang: *mut u8, proto: *const u8, pc: u32, regs: *mut u8) -> u32 {
    let (a, b, _) = operands(proto, pc);
    let regs = regs as *mut Value;
    let Value::Obj(list) = &*regs.add(a) else { return 1 };
    if crate::bytecode::shared::emit::records::record_busy(lang) {
        return 1;
    }
    u32::from(!rest(&mut (*(lang as *mut JsLang)).0, list, &*regs.add(b), &mut *regs.add(b + 1)))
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
    if i.terminating {
        return 1;
    }
    let Some((iterator, position)) = started(i, src, |o| held_by_loop(p, a, c_of(w), o, |r| &*regs.add(r))) else { return 1 };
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

/// [`code::UNPACK`] of what [`take`] knows as an `ExtLeaf`.
#[cfg(feature = "jit")]
unsafe extern "C" fn unpack_leaf(lang: *mut u8, proto: *const u8, pc: u32, regs: *mut u8) -> u32 {
    let i = &mut (*(lang as *mut JsLang)).0;
    let (a, b, c) = operands(proto, pc);
    let regs = regs as *mut Value;
    if c > TAKEN || crate::bytecode::shared::emit::records::record_busy(lang) {
        return 1;
    }
    let mut found: [Value; TAKEN] = Default::default();
    if !take(i, &*regs.add(b), &mut found[..c]) {
        return 1;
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

/// The registers of the list that [`code::EXTEND`] adds to and of what it goes over.
#[cfg(feature = "jit")]
pub(crate) fn extends(insn: &lumen_vm::bytecode::Insn) -> Option<(u8, u8)> {
    (insn.opcode() == code::EXTEND && insn.c() == 0).then_some((insn.a() as u8, insn.b() as u8))
}

/// The registers of the list that [`code::APPEND`] adds to and of the first value, and how many there are.
#[cfg(feature = "jit")]
pub(crate) fn appends(insn: &lumen_vm::bytecode::Insn) -> Option<(u8, u8, u8)> {
    (insn.opcode() == code::APPEND).then_some((insn.a() as u8, insn.b() as u8, insn.c() as u8))
}

/// `SequenceSpec::next`: [`next_fast`] into the slot `to`.
#[cfg(feature = "jit")]
pub(crate) unsafe extern "C" fn next_leaf(lang: *mut u8, at: *mut u8, to: *mut u8) -> u32 {
    let i = &mut (*(lang as *mut JsLang)).0;
    let at = at as *mut Value;
    let Some(step) = next_fast(i, &*at, &mut *at.add(1)) else {
        if !asked(&*at.add(1)) {
            return 2;
        }
        *(to as *mut Value) = Value::Undefined;
        return 3;
    };
    let has = step.is_some();
    *(to as *mut Value) = step.unwrap_or(Value::Undefined);
    u32::from(has)
}

/// Where a loop over the characters of `text` starts. Its steps are quick once it is known what it is made of.
fn first_character(text: &crate::lstr::LStr) -> f64 {
    if !text.ascii_hint() && text.as_str().is_ascii() {
        text.mark_ascii();
    }
    0.0
}

/// `SequenceSpec::start_entries`.
///
/// # Safety
/// `lang` is the running interpreter and `over` the word of a live value.
#[cfg(feature = "jit")]
pub(crate) unsafe extern "C" fn word_start(lang: *mut u8, over: u64) -> f64 {
    let over = crate::builtins::collections::borrowed(over);
    let i = &(*(lang as *const JsLang)).0;
    let o = match &*over {
        Value::Obj(o) => o,
        Value::Str(text) if crate::bytecode::iter_fast::text_ok(i) => return first_character(text),
        _ => return f64::NAN,
    };
    crate::bytecode::iter_fast::coll_ok(i, o).map_or(f64::NAN, |kind| LoopAt::start(kind).number())
}

/// How many handles of `o` the registers `reg` of a frame of `p` have that nothing reads after the
/// [`code::ITERATE`] over it into the two from `a` on, whose last operand is `c`.
fn held_by_loop<'a>(p: &lumen_vm::bytecode::Proto<JsLang>, a: usize, c: usize, o: &Gc, reg: impl Fn(usize) -> &'a Value) -> usize {
    let live = c.checked_sub(code::ITERATE_LAST.into()).and_then(|n| p.data.ir.as_ref()?.lives.get(n));
    let Some(live) = live else { return 0 };
    let read = |r: usize| r != a && r != a + 1 && live[r >> 6] >> (r & 63) & 1 != 0;
    (0..usize::from(p.max_stack).min(256)).filter(|&r| !read(r) && matches!(reg(r), Value::Obj(x) if Gc::ptr_eq(x, o))).count()
}

/// What [`code::ITERATE`] leaves for a loop over `v`. Without a position, the loop asks the value for an
/// iterator itself.
fn started(i: &Interp, v: &Value, held: impl Fn(&Gc) -> usize) -> Option<(Value, Value)> {
    match v {
        Value::Obj(o) => Some(loop_of(i, o, || held(o)).unwrap_or_else(|| (v.clone(), Value::Undefined))),
        Value::Str(text) if crate::bytecode::iter_fast::text_ok(i) => Some((v.clone(), Value::Num(first_character(text)))),
        Value::Str(_) => Some((v.clone(), Value::Undefined)),
        _ => None,
    }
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
    if crate::split_view::is_view(o) && i.pristine_view_iteration(o) || i.plain_list_iteration(o) {
        return Some((Value::Obj(o.clone()), Value::Num(0.0)));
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
/// How a round of `yield*` was resumed when the iterator already gave its last value, which was sent.
pub(super) const ENDED: f64 = 3.0;

pub(super) fn record(v: &Value) -> Option<[Value; 3]> {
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
fn element(array: &Value, index: f64, kind: u8) -> Option<Option<Value>> {
    let Value::Obj(array) = array else { return None };
    let a = array.try_borrow().ok()?;
    match a.exotic {
        Exotic::SplitView => {
            let Callable::SplitView(view) = &a.call else { return None };
            Some(view.get(index as usize))
        }
        Exotic::None => {
            let len = crate::builtins::typedarray::win_len(array)?;
            Some(if index < len as f64 { Some(crate::builtins::typedarray::win_get(array, index as usize)?) } else { None })
        }
        _ => plain_element(&a, index, kind),
    }
}

/// [`lumen_vm::bytecode::Lang::asks`]: the iterator has a `next` that the language does not step itself.
#[inline(always)]
pub(crate) fn asked(position: &Value) -> bool {
    matches!(position, Value::Obj(next) if !crate::builtins::steps_itself(next))
}

/// [`lumen_vm::bytecode::Lang::next_value_fast`] for the iterator of [`code::ITERATE`].
/// The position is the index in an array or a text, a [`LoopAt`] in a Map or Set, null for an iterator of
/// those whose `next` is the built-in one, the function `next` of another iterator, and `true` once it
/// is done.
#[inline(always)]
pub(crate) fn next_fast(i: &mut Interp, iterator: &Value, position: &mut Value) -> Option<Option<Value>> {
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
        Value::Obj(next) => {
            let step = crate::builtins::quick_step(i, next, iterator.as_obj()?)?;
            if step.is_none() {
                *position = Value::Bool(true);
            }
            return Some(step);
        }
        _ => return None,
    };
    if let Value::Str(text) = iterator {
        let step = crate::builtins::character_at(text, index as usize);
        *position = step.as_ref().map_or(Value::Bool(true), |(_, next)| Value::Num(*next as f64));
        return Some(step.map(|(character, _)| character));
    }
    let (place, kind) = place_of(index);
    let value = element(iterator, place, kind)?;
    *position = match value {
        Some(_) => Value::Num(index + 1.0),
        None => Value::Bool(true),
    };
    Some(value.map(|v| given_at(i, place, v, kind)))
}

/// The next value of the iterator that [`code::ITERATE`] put in slots `at` and `at + 1`, `None` once
/// it is done. An error from it finishes it.
pub(crate) fn step(l: &mut JsLang, th: &mut Thread<JsLang>, at: usize) -> Result<Option<Value>, Value> {
    if let (Value::Obj(_), Value::Obj(_)) = (th.slot(at + 1), th.slot(at)) {
        // SAFETY: the frame that goes over the iterator keeps both where they are until the step is made.
        let held = |k: usize| std::mem::ManuallyDrop::new(unsafe { std::ptr::read(th.slot(k)) });
        let (iterator, next, mut v) = (held(at), held(at + 1), Value::Undefined);
        if let Some(went) = crate::builtins::go_on(&mut l.0, &iterator, &next, &mut v) {
            if went == Went::Yielded && !l.0.yield_raw_result {
                return Ok(Some(v));
            }
            return went_on(l, th, at, went, v);
        }
    }
    let (iterator, mut position) = (th.slot(at).clone(), th.slot(at + 1).clone());
    if let Some(value) = next_fast(&mut l.0, &iterator, &mut position) {
        th.window_mut(at + 1, at + 2)[0] = position;
        return Ok(value);
    }
    let Value::Num(index) = position else {
        // One that fails is done.
        th.window_mut(at + 1, at + 2)[0] = Value::Bool(true);
        let r = l.0.iterator_step(&iterator, &position);
        let step = l.lift(r)?;
        if step.is_some() {
            th.window_mut(at + 1, at + 2)[0] = position;
        }
        return Ok(step);
    };
    if let Value::Obj(o) = &iterator {
        // The next step finds the elements of a typed array there.
        crate::builtins::typedarray::win_fill(&mut l.0, o);
    }
    // One that fails is done.
    th.window_mut(at + 1, at + 2)[0] = Value::Bool(true);
    let step = crate::builtins::array_iterator::step_at(&mut l.0, &iterator, index)?;
    if step.is_some() {
        th.window_mut(at + 1, at + 2)[0] = Value::Num(index + 1.0);
    }
    Ok(step)
}

/// [`step`] with what came of resuming a generator, when that is no plain value.
#[cold]
#[inline(never)]
fn went_on(l: &mut JsLang, th: &mut Thread<JsLang>, at: usize, went: Went, v: Value) -> Result<Option<Value>, Value> {
    let state = std::mem::replace(&mut th.window_mut(at + 1, at + 2)[0], Value::Bool(true));
    if went != Went::Yielded {
        return if went == Went::Threw { Err(v) } else { Ok(None) };
    }
    // The result object of another iterator.
    l.0.yield_raw_result = false;
    let r = l.0.iterator_result(&v);
    let step = l.lift(r)?;
    if step.is_some() {
        th.window_mut(at + 1, at + 2)[0] = state;
    }
    Ok(step)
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

/// Put the first values that `src` yields in `to`, undefined where there are none. False, `src` being as it was,
/// when code of the program may have a say in it.
fn take(i: &mut Interp, src: &Value, to: &mut [Value]) -> bool {
    use crate::bytecode::iter_fast::{closes_free, iterator_closes_free};
    // The iterator goes on from there for whoever else has it, so it stays what the values come from.
    let Some((mut over, mut position)) = started(i, src, |_| 0) else { return false };
    let mut moves = None;
    if matches!(position, Value::Undefined) {
        let Value::Obj(o) = src else { return false };
        #[cfg(feature = "jit")]
        let found = crate::builtins::array_iterator::loop_over(i, o).filter(|_| crate::builtins::array_iterator::may_move(o));
        #[cfg(not(feature = "jit"))]
        let found = None;
        let Some(found) = found else { return false };
        (over, position) = found;
        moves = Some(o);
    }
    let free = match (&position, moves.or(over.as_obj())) {
        (Value::Num(at), _) if moves.is_none() => closes_free(i, &over, *at),
        (Value::Num(_) | Value::Null, Some(iterator)) => iterator_closes_free(i, iterator),
        _ => false,
    };
    if !free {
        return false;
    }
    for v in to {
        let Some(step) = next_fast(i, &over, &mut position) else { return false };
        *v = step.unwrap_or(Value::Undefined);
    }
    if let Some(iterator) = moves {
        crate::builtins::array_iterator::left_at(iterator, &position);
    }
    true
}

/// Append all that `iterator`, which is at `position`, has left to the array literal `list`. False when code of the
/// program may have a say in what it still has, which is then to be asked for from there on.
fn rest(i: &mut Interp, list: &Gc, iterator: &Value, position: &mut Value) -> bool {
    match *position {
        Value::Bool(true) => return true,
        Value::Num(at) if at >= 0.0 && at.fract() == 0.0 => {
            let from = iterator.as_obj().filter(|from| !Gc::ptr_eq(from, list));
            if let Some(b) = from.and_then(|from| from.try_borrow().ok()).filter(|b| matches!(b.exotic, Exotic::Array) && b.ic_plain.get()) {
                let all = b.props.full_packed();
                if all.is_some_and(|all| ext_ops::append_run(list, all.get(at as usize..).unwrap_or(&[]))) {
                    *position = Value::Bool(true);
                    return true;
                }
            }
        }
        Value::Num(_) | Value::Null | Value::Obj(_) => {}
        _ => return false,
    }
    if let Some(items) = crate::builtins::quick_rest(i, position, iterator) {
        ext_ops::append_words(list, items);
        *position = Value::Bool(true);
        return true;
    }
    let (mut now, mut items) = (position.clone(), Vec::new());
    let all = loop {
        match next_fast(i, iterator, &mut now) {
            Some(Some(v)) => items.push(v),
            Some(None) => break true,
            None => break false,
        }
    };
    // An iterator that keeps its place itself is past what it gave.
    if !all && !matches!(now, Value::Obj(_)) {
        return false;
    }
    append(list, items);
    *position = now;
    all
}

/// The first `n` values `src` yields, padded with undefined.
fn unpack(l: &mut JsLang, src: &Value, n: usize) -> Result<Vec<Value>, Value> {
    let mut values = vec![Value::Undefined; n];
    if take(&mut l.0, src, &mut values) {
        return Ok(values);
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
/// wrote, and record it as a class for the interpreter's `new`. False when that is no class that
/// waits for its constructor.
fn register_class(i: &mut Interp, proto: &Value, ctor: &Value) -> bool {
    let (Value::Obj(p), Value::Obj(f)) = (proto, ctor) else { return false };
    let class = match p.borrow().props.get("constructor").map(|c| c.value()) {
        Some(Value::Obj(c)) if c.borrow().is_constructor && matches!(c.borrow().call, Callable::None) => c,
        _ => return false,
    };
    let user = match &f.borrow().call {
        Callable::User(u) => u.clone(),
        _ => return false,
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
    true
}

/// [`define`] of an enumerable property that is no function, whose name it would show.
fn define_fast(i: &Interp, on: &Value, key: &Value, value: &Value) -> bool {
    match (on, key) {
        (Value::Obj(o), Value::Str(k)) => !value.is_callable() && i.define_plain(o, k.as_str(), value),
        _ => false,
    }
}

/// The pointer of a text.
#[inline(always)]
fn text_word(text: &crate::lstr::LStr) -> usize {
    const _: () = assert!(std::mem::size_of::<crate::lstr::LStr>() == std::mem::size_of::<usize>());
    // SAFETY: a text is one pointer; its bits are copied, not the count.
    unsafe { std::mem::transmute_copy::<crate::lstr::LStr, usize>(text) }
}

/// `Lang::jit_own_key`.
#[cfg(feature = "jit")]
pub(crate) fn own_key(p: &lumen_vm::bytecode::Proto<JsLang>, insn: &lumen_vm::bytecode::Insn) -> Option<(u8, usize)> {
    let word = p.data.ir.as_ref()?.own_keys.get(insn.aux as usize & 0xffff)?.word();
    (word != 0).then_some((crate::bytecode::shared::emit::TAG_STR, word))
}

/// The text of the key whose payload [`own_key`] gave.
#[cfg(feature = "jit")]
pub(crate) fn own_text<'a>(payload: usize) -> &'a str {
    // SAFETY: a text is its pointer, and the site holds every key it had.
    unsafe { std::mem::transmute::<&str, &'a str>((*std::ptr::from_ref(&payload).cast::<crate::lstr::LStr>()).as_str()) }
}

/// What the instruction with this opcode does with an entry of an object itself, and how many registers
/// it reads.
#[inline(always)]
fn own_native(op: u8) -> (Native, usize) {
    match op {
        code::GET_OWN => (Native::GetOwn, 2),
        code::SET_OWN => (Native::SetOwn, 3),
        _ => (Native::AddOwn, 3),
    }
}

/// [`own_entry`] of the site that `aux` names.
#[inline]
fn own_at(p: &lumen_vm::bytecode::Proto<JsLang>, which: Native, aux: u32, args: &[Value]) -> Option<Value> {
    let [Value::Obj(on), key @ Value::Str(text), rest @ ..] = args else { return None };
    let own = p.data.ir.as_ref()?.own_keys.get(aux as usize & 0xffff)?;
    let (cache, word) = (p.ic((aux >> 16) as usize), text_word(text));
    if own.word() == word {
        let hit = match (which, rest) {
            (Native::SetOwn, [value]) => Interp::ic_own_put(on, value, cache).then_some(Value::Undefined),
            (Native::GetOwn, _) => Interp::ic_own_hit(on, cache),
            _ => None,
        };
        if hit.is_some() {
            return hit;
        }
    }
    let done = own_entry(which, args)?;
    if own.take(key, word, cache) && !matches!(which, Native::AddOwn) {
        Interp::ic_own_fill(on, text.as_str(), cache);
    }
    Some(done)
}

/// What the operations on an entry of an object itself do when the object has it, or for
/// [`Native::AddOwn`] when it can get it. No other object and no code of the program has a say.
fn own_entry(which: Native, args: &[Value]) -> Option<Value> {
    let [Value::Obj(on), Value::Str(key), rest @ ..] = args else { return None };
    match (which, rest) {
        (Native::GetOwn, []) => {
            let on = on.try_borrow().ok()?;
            on.props.get(key.as_str()).filter(|p| !p.accessor()).map(|p| p.value())
        }
        (Native::HasOwn, []) if Interp::is_private_key(key.as_str()) || Interp::is_sym_key(key.as_str()) => {
            Some(Value::Bool(on.try_borrow().ok()?.props.contains(key.as_str())))
        }
        (Native::SetOwn, [value]) => {
            let old = {
                let mut on = on.try_borrow_mut().ok()?;
                let mut p = on.props.get_mut(key.as_str()).filter(|p| !p.accessor())?;
                let old = p.value();
                p.set_value(value.clone());
                old
            };
            drop(old);
            Some(Value::Undefined)
        }
        (Native::AddOwn, [value]) => {
            let mut on = on.try_borrow_mut().ok()?;
            if !on.extensible || on.props.contains(key.as_str()) {
                return None;
            }
            on.props.insert(key.as_str(), Property::plain(value.clone()));
            Some(Value::Undefined)
        }
        _ => None,
    }
}

/// The data property `name` that an object inherits from the prototype of `home`, when finding it
/// runs no code. None for anything else.
fn inherited(home: &Value, name: &str) -> Option<Value> {
    let Value::Obj(home) = home else { return None };
    let mut at = home.try_borrow().ok()?.proto.clone();
    while let Some(o) = at {
        let b = o.try_borrow().ok()?;
        if !b.is_plain(Kinds::PLAIN) {
            return None;
        }
        if let Some(p) = b.props.get(name) {
            return (!p.accessor()).then(|| p.value()).filter(|v| !matches!(v, Value::Empty));
        }
        at = b.proto.clone();
    }
    None
}

const DECORATOR_INPUTS: [&str; 6] = [
    "Object.defineProperty", "Object.create", "Reflect.apply", "Symbol.metadata", "String", "TypeError",
];
const DECORATOR_BUILTINS: &str = "#%decoratorBuiltins\u{1}";

/// Decorators are compiled lazily, possibly after the program has replaced the builtins.
pub(crate) fn record_decorator_intrinsics(i: &mut Interp) {
    let originals = Object::new_bare(None);
    for path in DECORATOR_INPUTS {
        let value = crate::sync_callbacks::resolve(i, path).expect("installed decorator intrinsic");
        originals.borrow_mut().props.insert(path, Property::data(value, false, false, false));
    }
    i.global.borrow_mut().props.insert(DECORATOR_BUILTINS, Property::data(Value::Obj(originals), false, false, false));
}

/// The function of [`super::library::HELPERS`] at `at`, which every realm makes once and keeps
/// where no script finds it.
fn helper(l: &mut JsLang, at: usize) -> Result<Value, Value> {
    use super::library::{part, HELPERS};
    let Some(&(name, trigger)) = HELPERS.get(at) else { return Err(error(l, "InternalError", "an unknown helper")) };
    let hidden = |name: &str| format!("#{name}\u{1}");
    if let Some(p) = l.0.global.borrow().props.get(&hidden(name)) {
        return Ok(p.value());
    }
    let own: Option<(usize, crate::value::NativeFn)> = match name {
        "%setParent" => Some((5, set_parent)),
        _ => None,
    };
    let mut made = Vec::new();
    match own {
        Some((length, f)) => made.push((name, Value::Obj(l.0.make_native(name, length, f)))),
        None => {
            let code = part(trigger).unwrap_or_default();
            let env = l.0.global_env.clone();
            let r = l.0.perform_eval(code, &env, false);
            let install = l.lift(r)?;
            let all = Value::Obj(Object::new_bare(None));
            let mut args = vec![all.clone()];
            {
                let global = l.0.global.borrow();
                let originals = global.props.get(DECORATOR_BUILTINS).unwrap().value();
                let originals = originals.as_obj().unwrap().borrow();
                for path in DECORATOR_INPUTS { args.push(originals.props.get(path).unwrap().value()); }
            }
            let r = l.0.call(install, Value::Undefined, &args);
            l.lift(r)?;
            for (name, _) in HELPERS.iter().filter(|(_, t)| *t == trigger) {
                let r = l.0.get_member(&all, name);
                made.push((name, l.lift(r)?));
            }
        }
    }
    let mut global = l.0.global.borrow_mut();
    let mut found = Value::Undefined;
    for (n, f) in made {
        if n == name {
            found = f.clone();
        }
        global.props.insert(hidden(n), Property::data(f, true, false, true));
    }
    Ok(found)
}

/// The key of the private name spelled in the first argument, which is another one every time.
fn private_key(i: &mut Interp, name: &Value) -> Value {
    i.accessor_seq += 1;
    let name = match name {
        Value::Str(s) => s.as_str(),
        _ => "",
    };
    Value::from_string(format!("#{name}\u{1}{}", i.accessor_seq))
}

/// `super[key] = value`: `(parent, receiver, key, value, strict)`.
pub(crate) fn set_parent(i: &mut Interp, _: Value, args: &[Value]) -> Result<Value, Value> {
    let [parent, receiver, key, value, strict] = args else { return Ok(Value::Undefined) };
    let done = if matches!(parent, Value::Undefined | Value::Null) {
        Err(i.throw("TypeError", "cannot set a property of a null super base"))
    } else {
        i.to_property_key(key)
            .and_then(|key| Ok((i.set_member_recv(parent, &key, value.clone(), receiver.clone())?, key)))
            .and_then(|(done, key)| match strict {
                Value::Bool(true) if !done => Err(i.throw("TypeError", format!("cannot assign to read only property '{key}'"))),
                _ => Ok(()),
            })
    };
    done.map(|()| Value::Undefined).map_err(crate::interpreter::abrupt_value)
}

/// Give `on` the own property `key`. Object literals and fields define it like an assignment to a
/// new property would; class members are not enumerable.
pub(crate) fn define(l: &mut JsLang, on: &Value, key: &Value, value: Value, enumerable: bool) -> Result<(), Value> {
    if enumerable && define_fast(&l.0, on, key, &value) {
        return Ok(());
    }
    let key = key_of(l, key)?;
    if &*key == INIT && register_class(&mut l.0, on, &value) {
        return Ok(());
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
        "length" | "name" if !value.is_callable() && (on.is_callable() || o.borrow().is_constructor) => Property::data(value, false, false, true),
        _ => Property::data(value, true, false, true),
    };
    o.borrow_mut().props.insert(key, property);
    Ok(())
}

/// What makes the container of constants `value`. `constant` gives the values of the constants in it,
/// and `alike` has its templates by their keys.
pub(super) fn made<'c>(
    constant: &dyn Fn(&Const) -> Result<Value, String>, value: &'c Const, alike: &mut HashMap<Vec<&'c str>, Rc<Template>>,
) -> Result<Literal, String> {
    Ok(match value {
        Const::List(items) => Literal::List(items.iter().map(|v| made(constant, v, alike)).collect::<Result<_, _>>()?),
        Const::Map(pairs) => match plain_names(pairs) {
            Some(names) => {
                let keys = || names.iter().map(|&n| Rc::from(n)).collect();
                let template = match alike.get(&names) {
                    Some(t) => t.clone(),
                    None => Rc::new(Template { keys: keys(), props: Default::default() }),
                };
                alike.entry(names).or_insert_with(|| template.clone());
                Literal::Record(template, pairs.iter().map(|(_, v)| made(constant, v, alike)).collect::<Result<_, _>>()?)
            }
            None => Literal::Fields(pairs.iter().map(|(k, v)| Ok((constant(k)?, made(constant, v, alike)?))).collect::<Result<_, String>>()?),
        },
        value => Literal::Value(constant(value)?),
    })
}

/// The keys of a literal when one template can hold them: a few different names, none of them an
/// array index or `__proto__`.
fn plain_names(pairs: &[(Const, Const)]) -> Option<Vec<&str>> {
    const MOST: usize = 16;
    if pairs.is_empty() || pairs.len() > MOST { return None; }
    let mut names: Vec<&str> = Vec::with_capacity(pairs.len());
    for (key, _) in pairs {
        let Const::Text(text) = key else { return None };
        let name = std::str::from_utf8(text).ok()?;
        let index = !name.is_empty() && name.bytes().all(|c| c.is_ascii_digit());
        if index || name == "__proto__" || name.starts_with('\0') || names.contains(&name) { return None; }
        names.push(name);
    }
    Some(names)
}

/// What `literal` makes, new at every level.
fn make_literal(l: &mut JsLang, literal: &Literal) -> Result<Value, Value> {
    Ok(match literal {
        Literal::Value(v) => v.clone(),
        Literal::List(items) => {
            let items = items.iter().map(|v| make_literal(l, v)).collect::<Result<Vec<_>, _>>()?;
            array(&mut l.0, items)
        }
        Literal::Record(template, values) => {
            let values = values.iter().map(|v| make_literal(l, v)).collect::<Result<Vec<_>, _>>()?;
            l.0.make_plain_object_templated(&template.props, &template.keys, values)
        }
        Literal::Fields(fields) => {
            let on = Value::Obj(l.0.new_object());
            for (key, value) in fields {
                let value = make_literal(l, value)?;
                define(l, &on, key, value, true)?;
            }
            on
        }
        Literal::Pattern(pattern) => {
            let o = pattern.object(&mut l.0);
            l.lift(o)?
        }
        Literal::Spelled(s) => {
            if !s.again.replace(true) {
                return crate::builtins::literal(&mut l.0, &s.text);
            }
            if s.made.get().is_none() {
                let i = &l.0;
                let constant = |c: &Const| Ok(match c {
                    Const::Null => Value::Null,
                    Const::Bool(b) => Value::Bool(*b),
                    Const::Num(n) => Value::Num(*n),
                    Const::Text(t) => i.program_text(&String::from_utf8_lossy(t)),
                    c => return Err(format!("{c:?} in a literal of constants")),
                });
                let value = Const::spelled(&s.text).ok_or_else(|| "a literal that is not constant".to_string());
                let literal = match value.and_then(|value| made(&constant, &value, &mut HashMap::new())) {
                    Ok(literal) => literal,
                    Err(why) => return Err(error(l, "TypeError", &why)),
                };
                _ = s.made.set(literal);
            }
            match s.made.get() {
                Some(literal) => make_literal(l, literal)?,
                None => Value::Undefined,
            }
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
            if matches!(on, Value::Undefined | Value::Null) {
                return Err(error(l, "TypeError", "cannot convert undefined or null to an object"));
            }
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
            let Some(literal) = cx.proto.data.ir.as_ref().and_then(|f| f.literals.get(aux as usize)) else {
                return Err(error(l, "TypeError", "a literal without its contents"));
            };
            let made = make_literal(l, literal)?;
            th.set_slot(base + a, made);
        }
        code::NEW_OBJECT => {
            let o = if c == 0 {
                empty_object(&l.0, aux)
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
        code::NEW_COPY => {
            let from = reg(th, b);
            note_copied(&from, cx.proto.ic(aux as usize));
            let o = match l.0.copy_object(&from, c) {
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
        code::COPY_FIELDS => {
            let args: Vec<Value> = (0..c).map(|k| reg(th, b + k)).collect();
            note_copied(&args[1], cx.proto.ic(aux as usize));
            let value = native(l, Native::CopyProperties, &args)?;
            th.set_slot(base + a, value);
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
                let mut position = th.slot(base + b + 1).clone();
                if rest(&mut l.0, &list, &from, &mut position) {
                    th.set_slot(base + b + 1, position);
                    return Ok(ExtFlow::Next);
                }
                while let Some(v) = step(l, th, base + b)? {
                    ext_ops::append_one(&list, v);
                }
            } else {
                let note = |_n: usize| {
                    #[cfg(feature = "jit")]
                    cx.proto.jit.note_count(cx.pc + cx.insn.len as usize - 1, _n);
                };
                if let Value::Obj(o) = &from {
                    if crate::bytecode::iter_fast::array_ok(&l.0, o) && extend_array_leaf(&list, o, note) == 0 {
                        return Ok(ExtFlow::Next);
                    }
                }
                let all = l.0.iterate(&from);
                let all = l.lift(all)?;
                note(usize::MAX);
                append(&list, all);
            }
        }
        code::SET_PROTOTYPE => {
            if let Value::Obj(o) = reg(th, a) {
                match reg(th, b) {
                    Value::Obj(p) => o.borrow_mut().set_proto(Some(p)),
                    Value::Null => o.borrow_mut().set_proto(None),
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
                code::NOT_ITERABLE => ("TypeError", "value is not iterable"),
                code::NO_ITERATOR => ("TypeError", "@@iterator returned a non-object"),
                code::NO_RESULT => ("TypeError", "iterator result is not an object"),
                _ => ("TypeError", "invalid operation"),
            };
            return Err(error(l, kind, message));
        }
        code::NATIVE => {
            let Some(&which) = Native::ALL.get(aux as usize) else {
                return Err(error(l, "InternalError", "an unknown native"));
            };
            let quick = match which {
                Native::ToKey => Some(th.slot(base + b)).filter(|v| !matches!(v, Value::Obj(_))).cloned(),
                Native::HasOwn => {
                    own_entry(which, th.window_mut(base + b, base + b + c))
                }
                _ => None,
            };
            if let Some(v) = quick {
                th.set_slot(base + a, v);
                return Ok(ExtFlow::Next);
            }
            let args: Vec<Value> = (0..c).map(|k| reg(th, b + k)).collect();
            if matches!(which, Native::BreakIntoDebugger) {
                lumen_vm::bytecode::debug::stop(l, th, cx.pc);
                th.set_slot(base + a, Value::Undefined);
                return Ok(ExtFlow::Next);
            }
            let value = native(l, which, &args)?;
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
            let found = match kept_record {
                false => started(&l.0, th.slot(base + b), |o| held_by_loop(cx.proto, a, c, o, |r| th.slot(base + r))),
                true => None,
            };
            let (iterator, position) = match found {
                Some(found) => found,
                None => {
                    let r = l.0.get_iterator(&reg(th, b));
                    let (iterator, next) = l.lift(r)?;
                    if kept_record {
                        th.set_slot(base + a, new_record([iterator, next, Value::Bool(false)]));
                        return Ok(ExtFlow::Next);
                    }
                    (iterator, if next.is_callable() { next } else { Value::Undefined })
                }
            };
            #[cfg(feature = "jit")]
            cx.proto.jit.note_start::<JsLang>(cx.pc + cx.insn.len as usize - 1, &iterator, &position);
            th.set_slot(base + a, iterator);
            th.set_slot(base + a + 1, position);
        }
        code::CLOSE => {
            let (iterator, position) = (reg(th, a), reg(th, a + 1));
            let (mut value, mut called) = (Value::Undefined, false);
            let open = match &position {
                // The loop made no iterator: one with a `return` to call gets one now.
                Value::Num(at) if crate::bytecode::iter_fast::closes_free(&l.0, &iterator, *at) => None,
                Value::Num(at) => Some(match (LoopAt::of(*at), &iterator) {
                    (Some(at), Value::Obj(over)) => at.cursor(&l.0, over),
                    (_, Value::Str(_)) => {
                        let r = l.0.get_iterator(&iterator);
                        l.lift(r)?.0
                    }
                    _ => iterator_at(&l.0, &iterator, *at),
                }),
                Value::Bool(_) => None,
                _ => Some(iterator.clone()),
            };
            th.set_slot(base + a + 1, Value::Bool(true));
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
        code::GET_HELPER => {
            let f = helper(l, aux as usize)?;
            th.set_slot(base + a, f);
        }
        op @ (code::GET_OWN | code::SET_OWN | code::ADD_OWN) => {
            let (which, count) = own_native(op);
            let value = match own_at(cx.proto, which, aux, th.window_mut(base + b, base + b + count)) {
                Some(v) => v,
                None => {
                    let args: Vec<Value> = (0..count).map(|k| reg(th, b + k)).collect();
                    native(l, which, &args)?
                }
            };
            th.set_slot(base + a, value);
        }
        code::IMPORT_META => {
            let env = l.0.vm_shared.env();
            let meta = l.0.import_meta_in(&env);
            th.set_slot(base + a, meta);
        }
        code::SET_STRICT => {
            let (on, value) = (reg(th, a), reg(th, c));
            let key = match aux {
                code::IN_REGISTER => key_of(l, &reg(th, b))?.to_string(),
                aux => text(cx, aux).to_string(),
            };
            let saved = std::mem::replace(&mut l.0.strict, true);
            let r = l.0.set_member(&on, &key, value);
            l.0.strict = saved;
            l.lift(r)?;
        }
        code::NEW_TARGET => {
            let v = l.0.new_target.clone();
            th.set_slot(base + a, v);
        }
        code::GET_PARENT => {
            let name = text(cx, aux);
            if let Some(v) = inherited(th.slot(base + c), &name) {
                th.set_slot(base + a, v);
                return Ok(ExtFlow::Next);
            }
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
            if mode == ENDED {
                set_state(&rec, Value::Bool(true));
                th.set_slot(base + a, received);
                return Ok(ExtFlow::Next);
            }
            if mode == 0.0 {
                if let Some(given) = crate::builtins::generator_sent(&mut l.0, &iterator, &next, received.clone()) {
                    use crate::builtins::Given;
                    let v = match given? {
                        Given::Object(result) => {
                            l.0.yield_raw_result = true;
                            result
                        }
                        Given::Value(v) => v,
                        Given::End(v) => {
                            set_state(&rec, Value::Bool(true));
                            th.set_slot(base + a, v);
                            return Ok(ExtFlow::Next);
                        }
                    };
                    return Ok(ExtFlow::Suspend { s: Suspend::Yield(v), dst: a as u8, want: 1 });
                }
            }
            let mut stack = vec![received, Value::Num(mode)];
            let r = generator::delegate_step(&mut l.0, &[iterator, next], 0, &mut stack);
            match l.lift(r)? {
                Some(result) => {
                    return Ok(ExtFlow::Suspend { s: Suspend::Yield(result), dst: a as u8, want: 1 });
                }
                None => {
                    let returning = matches!(stack.pop(), Some(Value::Bool(true)));
                    let value = stack.pop().unwrap_or_default();
                    set_state(&rec, Value::Bool(true));
                    if returning {
                        return Err(super::suspend::closing(value));
                    }
                    th.set_slot(base + a, value);
                }
            }
        }
        code::DELEGATE_ASYNC => {
            let rec = reg(th, b);
            let Some(mut parts) = record(&rec) else { return Err(not_an_iterator(l)) };
            let r = generator::delegate_step_async(&mut l.0, &mut parts, reg(th, a));
            let [_, _, state] = parts;
            set_state(&rec, state);
            let s = match l.lift(r)? {
                Delegated::Await(v) => Suspend::Await(v),
                Delegated::Yield(v) => Suspend::Yield(v),
                Delegated::Done { value, returning: true } => return Err(super::suspend::closing(value)),
                Delegated::Done { value, .. } => {
                    th.set_slot(base + a, value);
                    return Ok(ExtFlow::Next);
                }
            };
            return Ok(ExtFlow::Suspend { s, dst: a as u8, want: 1 });
        }
        code::IMPORT => {
            let env = l.0.vm_shared.env();
            let f = l.0.new_native_fn("import", 1, Rc::new(move |i: &mut Interp, _, args: &[Value]| {
                let arg = |k: usize| args.get(k).cloned().unwrap_or_default();
                let phase = match arg(2) {
                    Value::Num(n) if n == 1.0 => ImportPhase::Source,
                    Value::Num(n) if n == 2.0 => ImportPhase::Defer,
                    _ => ImportPhase::Evaluation,
                };
                let options = Some(arg(1)).filter(|v| !matches!(v, Value::Undefined));
                i.import_call_finish(arg(0), options, phase, &env).map_err(crate::interpreter::abrupt_value)
            }));
            th.set_slot(base + a, f);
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
            type_name(&l.0, &arg(0))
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
        Native::ConstructList => {
            let list = list_values(l, &arg(1))?;
            let r = match arg(2) {
                target @ Value::Obj(_) => l.0.construct_nt(arg(0), &list, target),
                _ => l.0.construct(arg(0), &list),
            };
            l.lift(r)?
        }
        Native::RegexCompile => {
            let text = |v: Value| if let Value::Str(s) = v { s } else { crate::jstr::empty() };
            let r = l.0.compiled_regexp(&text(arg(0)), &text(arg(1)));
            let compiled = l.lift(r)?;
            l.0.new_regexp(compiled)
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
        Native::ShareElement => {
            if let (Value::Obj(arguments), Value::Num(at), Value::Obj(cell)) = (arg(0), arg(1), arg(2)) {
                l.0.share_argument(&arguments, at as usize, cell);
            }
            Value::Undefined
        }
        Native::HasGlobal => {
            let name = key_of(l, &arg(0))?;
            let env = l.0.vm_shared.env();
            let r = l.0.names_variable(&name, &env);
            Value::Bool(l.lift(r)?)
        }
        // The cases that [`own_entry`] leaves.
        Native::GetOwn | Native::SetOwn | Native::AddOwn => {
            let message = match (which, arg(0)) {
                (Native::AddOwn, Value::Obj(o)) if o.borrow().extensible => "cannot give an object the same private member twice",
                (Native::AddOwn, _) => "cannot give this value a private member",
                _ => "cannot access a private member of an object whose class did not declare it",
            };
            return Err(error(l, "TypeError", message));
        }
        Native::OwnName => private_key(&mut l.0, &arg(0)),
        Native::ToDouble => {
            let r = l.0.to_number(&arg(0));
            Value::Num(l.lift(r)?)
        }
        Native::HasOwn => match arg(0) {
            on @ Value::Obj(_) => {
                let key = key_of(l, &arg(1))?;
                Value::Bool(crate::builtins::has_own_property_trapped(&mut l.0, &on, &key)?)
            }
            _ => Value::Bool(false),
        },
        Native::ToObject => match arg(0) {
            v @ Value::Obj(_) => v,
            Value::Undefined | Value::Null => return Err(error(l, "TypeError", "cannot convert undefined or null to an object")),
            v => crate::builtins::box_primitive_pub(&mut l.0, v),
        },
        Native::NameFunction => {
            let key = key_of(l, &arg(1))?;
            let name = shown_name(&l.0, &key);
            l.0.set_fn_name(&arg(0), &name);
            arg(0)
        }
        Native::DeclareFunction => {
            let name = key_of(l, &arg(0))?;
            let env = l.0.vm_shared.env();
            l.0.declare_function(&name, arg(1), &env);
            Value::Undefined
        }
        Native::IsClosing => Value::Bool(super::suspend::is_closing(&arg(0))),
        Native::GetFieldFor => {
            let on = arg(0);
            if matches!(on, Value::Undefined | Value::Null) {
                return Err(error(l, "TypeError", "cannot read a property of a null super base"));
            }
            let key = key_of(l, &arg(1))?;
            let r = l.0.get_member_recv(&on, &key, arg(2));
            l.lift(r)?
        }
        Native::PromiseResolve => l.0.promise_resolve_checked(arg(0))?,
        Native::BreakIntoDebugger => Value::Undefined,
    })
}
