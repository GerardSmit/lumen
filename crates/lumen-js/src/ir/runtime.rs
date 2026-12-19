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

use crate::bytecode::shared::{extension as ext, JsLang, FN_DERIVED};
use crate::bytecode::{ext_ops, for_await};
use crate::interpreter::{ClassInfo, Interp};
use crate::value::{Callable, Gc, Object, Property, Value};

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
    /// Append everything `R(b)` yields to the array `R(a)`. `R(b)` may be an iterator record.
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
    /// Continue at the aux word when `R(a)` is undefined (with `b` bit 1 also null); with `b` bit 0
    /// clear, when it is not.
    pub const BRANCH_NIL: u8 = ext::IR + 15;
    /// Raise the error of a variable in its temporal dead zone when `R(a)` is the hole. Aux: the
    /// constant with its name.
    pub const CHECK_SET: u8 = ext::IR + 16;
    /// `R(a)` is the variable named by the constant aux, or undefined when there is none.
    pub const GLOBAL_OPTIONAL: u8 = ext::IR + 17;
    /// `R(a)` is whether `R(b)` and `R(c)` are the same value.
    pub const SAME: u8 = ext::IR + 18;
    /// The first `c` values `R(b)` yields go to `R(a)..`.
    pub const UNPACK: u8 = ext::IR + 19;
    /// `R(a)` is an iterator record over `R(b)`.
    pub const ITERATE: u8 = ext::IR + 20;
    /// `R(a)` is the next value of the iterator record `R(b)`, undefined after the last one.
    pub const NEXT: u8 = ext::IR + 21;
    /// `R(a)` is whether the last [`NEXT`] of the iterator record `R(b)` found a value.
    pub const HAS: u8 = ext::IR + 22;
    /// Close the iterator record `R(a)`. With aux 1, `R(b)` receives what `return` gave and `R(c)`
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
}

impl Native {
    const ALL: [Native; 15] = [
        Self::TypeName, Self::HasAttribute, Self::ToKey, Self::ObjectAssign, Self::Freeze, Self::ApplyWithReceiver,
        Self::ConstructList, Self::ConstructorCall, Self::RegexCompile, Self::NilToGlobals, Self::ListSlice,
        Self::Globals, Self::AllKeys, Self::PromiseResolve, Self::BreakIntoDebugger,
    ];

    pub(crate) fn of(id: Intrinsic) -> Option<Native> {
        Some(match id {
            Intrinsic::TypeName => Self::TypeName,
            Intrinsic::HasAttribute => Self::HasAttribute,
            Intrinsic::ToKey => Self::ToKey,
            Intrinsic::ObjectAssign => Self::ObjectAssign,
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
    op == code::BRANCH_NIL || op == code::CLOSE_ASYNC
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
        code::BRANCH_NIL => return ExtJit::Call { writes: None, branch: Some(insn.aux as usize) },
        code::DELETE => Some((c, 1)),
        code::UNPACK => (c > 0).then_some((a, c)),
        code::DEFINE | code::ACCESSOR | code::APPEND | code::EXTEND | code::SET_PROTOTYPE | code::THROW | code::FAIL
        | code::CLOSE | code::SET_HIDDEN => None,
        _ => Some((a, 1)),
    };
    ExtJit::Call { writes, branch: None }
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
    let field_env = user.env.clone();
    class.borrow_mut().call = Callable::User(user);
    i.class_info.insert(
        Gc::as_ptr(&class) as usize,
        ClassInfo {
            fields: Vec::new(),
            field_env,
            derived,
            instance_initializers: Vec::new(),
            private_members: Vec::new(),
            plan: crate::bytecode::ctor_plan::PlanState::Off,
        },
    );
    i.gc_pin(&class);
}

/// Give `on` the own property `key`. Object literals and fields define it like an assignment to a
/// new property would; class members are not enumerable.
fn define(l: &mut JsLang, on: &Value, key: &Value, value: Value, enumerable: bool) -> Result<(), Value> {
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
        code::NEW_OBJECT => {
            let o = if c == 0 {
                l.0.new_object()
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
            match record(&from) {
                Some([iterator, next, state]) => {
                    if !done(&state) {
                        set_state(&from, Value::Bool(true));
                        loop {
                            let step = l.0.iterator_step(&iterator, &next);
                            match l.lift(step)? {
                                Some(v) => ext_ops::append_one(&list, v),
                                None => break,
                            }
                        }
                    }
                }
                None => {
                    let all = l.0.iterate(&from);
                    let all = l.lift(all)?;
                    append(&list, all);
                }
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
        code::BRANCH_NIL => {
            let v = th.slot(base + a);
            let nil = matches!(v, Value::Undefined) || (b & 2 != 0 && matches!(v, Value::Null));
            if nil == (b & 1 != 0) {
                return Ok(ExtFlow::Jump(aux as usize));
            }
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
            let r = l.0.get_iterator(&reg(th, b));
            let (iterator, next) = l.lift(r)?;
            th.set_slot(base + a, new_record([iterator, next, Value::Bool(false)]));
        }
        code::NEXT => {
            let rec = reg(th, b);
            let Some([iterator, next, state]) = record(&rec) else { return Err(not_an_iterator(l)) };
            let value = if done(&state) {
                Value::Undefined
            } else {
                match l.0.iterator_step(&iterator, &next) {
                    Ok(Some(v)) => v,
                    Ok(None) => {
                        set_state(&rec, Value::Bool(true));
                        Value::Undefined
                    }
                    Err(e) => {
                        set_state(&rec, Value::Bool(true));
                        return Err(l.abrupt(e));
                    }
                }
            };
            th.set_slot(base + a, value);
        }
        code::HAS => {
            let finished = record(&reg(th, b)).is_some_and(|[_, _, state]| done(&state));
            th.set_slot(base + a, Value::Bool(!finished));
        }
        code::CLOSE => {
            let rec = reg(th, a);
            let (mut value, mut called) = (Value::Undefined, false);
            if let Some([iterator, _, state]) = record(&rec) {
                if !done(&state) {
                    set_state(&rec, Value::Bool(true));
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
        Native::ObjectAssign => {
            let (Value::Obj(on), from) = (arg(0), arg(1)) else {
                return Err(error(l, "TypeError", "cannot copy properties to a value that is not an object"));
            };
            let r = l.0.copy_data_properties_into(&on, &from, &[]);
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
        Native::AllKeys => {
            let keys = l.0.for_in_keys(&arg(0));
            let keys = l.lift(keys)?;
            l.0.make_array(keys)
        }
        Native::PromiseResolve => l.0.promise_resolve_checked(arg(0))?,
        Native::BreakIntoDebugger => Value::Undefined,
    })
}
