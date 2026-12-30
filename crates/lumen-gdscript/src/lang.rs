//! `impl Lang for Runtime`: GDScript on the shared dispatch loop. Fast hooks cover ints,
//! floats, bools, strings and instance fields/methods behind inline caches; everything else
//! goes through the Variant semantics in `ops`.

use std::cell::Cell;
use std::rc::Rc;

#[cfg(feature = "jit")]
use lumen_vm::bytecode::jit::{CallSpec, CellSpec, ExtJit, Int64Op, IntDivSpec, IntRound, JitSpec, RcSpec, Truth};
use lumen_vm::bytecode::{
    ArithOp, CallOther, Callee, Closure, CmpOp, ExtCtx, ExtFlow, FoldUses, Insn, IterStep, Lang, MathCall, Moved, NativeCall, NativeRet, Proto, Site,
    VmError,
};
use lumen_vm::exec::{IcSlot, Suspend};
use lumen_vm::heap::{Gc, GcBox};

use crate::class::{class_ref, instance_ref, ClassObj, Conn, Instance};
use crate::compile::GdProto;
use crate::obj::{alloc, payload, CallableObj, FuncState, GdFn, Obj, ObjKind};
use crate::ops::{self, err, Op, R};
use crate::runtime::{Runtime, VmThread};
use crate::types::TypeSpec;
use crate::value::{vt, Value, T_BOOL, T_FLOAT, T_INT};
#[cfg(feature = "jit")]
use crate::value::{T_CELL, T_FUNC};

/// Extension opcodes (from `EXT_BASE`). Ops with a `k` take it from one aux word.
pub mod ext {
    use lumen_vm::bytecode::EXT_BASE;
    /// `R(A) = coerce(R(A), types[k])`; `B`: 0 assignment, 1 literal, 2 return; `C`: 0, or
    /// one more than the value tag of a scalar `types[k]` (a value of that tag passes as is).
    pub const COERCE: u8 = EXT_BASE;
    /// `R(A) = [R(B)..R(B+n)]`, `n` in aux.
    pub const NEWARRAY: u8 = EXT_BASE + 1;
    /// `R(A) = {R(B): R(B+1), ...}`, `n` pairs in aux.
    pub const NEWDICT: u8 = EXT_BASE + 2;
    /// `R(A) = R(B) <op> R(C)`, `ops::Op` in aux.
    pub const BIN: u8 = EXT_BASE + 3;
    /// `R(A) = +R(B)` (`C == 0`) or `~R(B)` (`C == 1`).
    pub const UNOP: u8 = EXT_BASE + 4;
    /// `R(A) = R(B) is types[k]` (negated when `C == 1`).
    pub const IS: u8 = EXT_BASE + 5;
    /// `R(A) = R(B) as types[k]`.
    pub const AS: u8 = EXT_BASE + 6;
    /// `R(A).K(k) = R(B)`, copying a shared value type first; `R(A)` receives the result.
    pub const SETF: u8 = EXT_BASE + 7;
    /// `R(A)[R(B)] = R(C)`, copy-on-write as `SETF`.
    pub const SETI: u8 = EXT_BASE + 8;
    /// `R(A) = R(B).fields[k]` (no getter).
    pub const GETRAW: u8 = EXT_BASE + 9;
    /// `R(B).fields[k] = R(A)` (no setter, converted to the field's type).
    pub const SETRAW: u8 = EXT_BASE + 10;
    /// `R(A) = static K(k) of class R(B)` (no getter).
    pub const GETRAW_STATIC: u8 = EXT_BASE + 11;
    /// `static K(k) of class R(B) = R(A)` (no setter).
    pub const SETRAW_STATIC: u8 = EXT_BASE + 12;
    /// `R(A) = method K(k) of the parent of the function's class`.
    pub const SUPER: u8 = EXT_BASE + 13;
    /// `R(A) = await R(B)`.
    pub const AWAIT: u8 = EXT_BASE + 14;
    /// Numeric `for` over `range(R(B)..R(B+C))`: `R(A)` limit, `R(A+1)` step, `R(A+2)` start.
    pub const RANGE: u8 = EXT_BASE + 15;
    /// `R(A) = $K(k)` (`C == 1`: `%K(k)`).
    pub const GETNODE: u8 = EXT_BASE + 16;
    /// `R(A) = R(B)` matches literal pattern `R(C)`.
    pub const MATCH: u8 = EXT_BASE + 17;
    /// `R(A) = R(B)` is an array of `n` (aux) elements (at least `n` when `C == 1`).
    pub const MATCH_ARR: u8 = EXT_BASE + 18;
    /// As `MATCH_ARR` for dictionaries.
    pub const MATCH_DICT: u8 = EXT_BASE + 19;
    /// `assert(R(A), R(B))`.
    pub const ASSERT: u8 = EXT_BASE + 20;
    /// `R(A) = Callable(R(A), self = R(0))`: a lambda (`C == 1`) or a bound parent method;
    /// name K(k).
    pub const LAMBDA: u8 = EXT_BASE + 21;
    /// `R(A) = Callable(R(B))` for a utility function used as a value; name K(k).
    pub const MKCALLABLE: u8 = EXT_BASE + 22;
    /// `R(A) = float(R(B))` (`C == 0`), `int(R(B))` (`C == 1`) or `bool(R(B))` (`C == 2`).
    pub const CONV: u8 = EXT_BASE + 23;
    /// Binds the hidden argument-count register `A` of a function with defaults (the dispatch
    /// loop did so on entry; the dynamic tier derives it from the arguments).
    pub const ARGC: u8 = EXT_BASE + 24;
    /// The one instruction of a synthesized module body (dynamic tier only).
    pub const MODULE: u8 = EXT_BASE + 25;
    /// `R(A) = new instance of class aux` (dynamic tier only).
    pub const NEW: u8 = EXT_BASE + 26;
    /// `R(A) =` a vector of type aux built from the arguments in `R(0)..` (dynamic tier only).
    pub const VNEW: u8 = EXT_BASE + 27;
    /// The three steps of an object iteration hook: start or advance, then read (dynamic tier only).
    pub const ITER_START: u8 = EXT_BASE + 28;
    pub const ITER_ADVANCE: u8 = EXT_BASE + 29;
    pub const ITER_GET: u8 = EXT_BASE + 30;
    /// `R(A) =` the global utility function number aux of `R(0)` (dynamic tier only).
    pub const UTIL: u8 = EXT_BASE + 31;
    /// `R(A) =` the vector method aux (type in the high bits) of `R(0)` and `R(1)` (dynamic tier only).
    pub const VMETH: u8 = EXT_BASE + 32;
    /// `R(A) = R(B)` is a reference value (an object, array or dictionary).
    pub const ISREF: u8 = EXT_BASE + 33;
    /// `R(A) =` the iterator over `R(B)`: an array holding the sequence, the position and the control.
    pub const ITER_NEW: u8 = EXT_BASE + 35;
    /// `R(A) =` the next value of iterator `R(B)`, and `R(C)` is whether there was one.
    pub const ITER_NEXT: u8 = EXT_BASE + 36;
    /// `R(A) =` the code of the type of `R(B)` that `abi::TypeCode` returns.
    pub const TYPE_CODE: u8 = EXT_BASE + 37;
    /// `R(A) =` the collection `R(B)` labelled with the types in `R(B+1)..R(B+5)`: key, value, flags, mode, class.
    pub const TYPE_LABEL: u8 = EXT_BASE + 38;
    /// `R(A) = R(B)` is an instance of class `R(C)`.
    pub const INSTANCEOF: u8 = EXT_BASE + 39;
    /// `R(A) = R(B)`, a copy when it is a value type that others share.
    pub const COPYVALUE: u8 = EXT_BASE + 40;
    /// `R(A) =` method K(aux) of the parent of class `R(C)`.
    pub const PARENT: u8 = EXT_BASE + 41;
    /// `R(A) = Callable(function R(B), self = R(C))`.
    pub const BIND: u8 = EXT_BASE + 42;
    /// Jump to aux when `R(A)` is null (`B == 1`) or is not (`B == 0`); with `C == 1` also when it is empty.
    pub const JNIL: u8 = EXT_BASE + 43;
    /// `R(A) =` the callable of the utility function `R(B)`, which knows its name.
    pub const CALLABLE: u8 = EXT_BASE + 44;

    /// Words an extension op takes.
    pub fn len(op: u8) -> usize {
        match op {
            COERCE | NEWARRAY | NEWDICT | BIN | IS | AS | SETF | GETRAW | SETRAW | GETRAW_STATIC | SETRAW_STATIC | SUPER | GETNODE | MATCH_ARR | MATCH_DICT | NEW | VNEW | UTIL | VMETH
            | LAMBDA | MKCALLABLE | PARENT | JNIL => 2,
            _ => 1,
        }
    }
}

/// An inline cache slot: `key` identifies the receiver's layout (class address, or a builtin
/// type tag), `val` the cached field index or function address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ic {
    key: usize,
    val: usize,
    kind: u8,
    /// For typed field stores: the tag a stored value must have (255: any).
    tag: u8,
}

impl IcSlot for Ic {
    const EMPTY: Ic = Ic { key: 0, val: 0, kind: 0, tag: 0 };

    fn is_empty(&self) -> bool {
        self.kind == 0
    }
}

const IC_FIELD: u8 = 1;
const IC_METHOD: u8 = 2;
const IC_GLOBAL: u8 = 3;
const IC_STATIC: u8 = 4;
const ANY_TAG: u8 = 255;

/// A cached function address back to a value.
///
/// # Safety
/// `p` is the box of a live function object (the class or type table keeping it alive is
/// reachable from the receiver).
#[inline(always)]
unsafe fn func_from(p: usize) -> Value {
    let p = p as *const GcBox<Obj>;
    Gc::increment_strong_count(p);
    Value::Func(Gc::from_raw(p))
}

#[inline(always)]
fn class_key(g: &Gc<Obj>) -> usize {
    Gc::as_ptr(g) as usize
}

/// The key of a builtin receiver type in method caches.
#[inline(always)]
fn builtin_key(v: &Value) -> usize {
    1 + v.tag() as usize
}

#[cfg(feature = "jit")]
fn kind_offset() -> i32 {
    (GcBox::<Obj>::VALUE_OFFSET + std::mem::offset_of!(Obj, kind)) as i32
}

#[cfg(feature = "jit")]
fn closure_offset() -> i32 {
    #[repr(C)]
    struct Variant {
        tag: u8,
        f: GdFn,
    }
    kind_offset() + (std::mem::offset_of!(Variant, f) + std::mem::offset_of!(GdFn, cl)) as i32
}

#[cfg(feature = "jit")]
fn cell_offset() -> i32 {
    #[repr(C)]
    struct Variant {
        tag: u8,
        v: Value,
    }
    kind_offset() + std::mem::offset_of!(Variant, v) as i32
}

impl Runtime {
    #[inline]
    fn set_th(&mut self, th: &mut VmThread) {
        self.th = th;
    }

    /// The sequence, position and control that a loop over `it` keeps.
    pub(crate) fn iter_start(&mut self, it: Value) -> R<[Value; 3]> {
        let (seq, state) = match &it {
            Value::Array(_) | Value::Packed(_) => (it.clone(), Value::Int(0)),
            Value::Dict(g) => (ops::new_array(ops::dict_entries(g).into_iter().map(|e| e.0).collect(), None), Value::Int(0)),
            Value::Int(_) => (it.clone(), Value::Int(0)),
            Value::Float(f) => (Value::Int(f.ceil() as i64), Value::Int(0)),
            Value::Str(s) | Value::StrName(s) => (ops::new_array(s.chars().map(|c| Value::string(c.to_string())).collect(), None), Value::Int(0)),
            Value::Object(_) => {
                let arg = ops::new_array(vec![Value::Nil], None);
                let ok = self.call_method(&it, "_iter_init", std::slice::from_ref(&arg)).map_err(|_| {
                    err(format!("Unable to iterate on object of type '{}'.", ops::type_name(&it)))
                })?;
                return Ok([it, arg, Value::Bool(ops::truthy(&ok))]);
            }
            Value::Host(_) => match crate::bind::host_iter(self, &it) {
                Some(items) => (ops::new_array(items, None), Value::Int(0)),
                None => return Err(err(format!("Unable to iterate on value of type '{}'.", ops::type_name(&it)))),
            },
            _ => return Err(err(format!("Unable to iterate on value of type '{}'.", ops::type_name(&it)))),
        };
        Ok([seq, state, Value::Bool(true)])
    }

    /// The next step of a loop: the new control and the value, or `None` at its end.
    pub(crate) fn iter_step(&mut self, seq: &Value, state: &mut Value, flag: &Value) -> R<Option<(Value, Value)>> {
        let Value::Int(i) = state.clone() else {
            let arg = state.clone();
            let first = matches!(flag, Value::Bool(_));
            if first {
                if !ops::truthy(flag) {
                    return Ok(None);
                }
            } else {
                let more = self.call_method(seq, "_iter_next", std::slice::from_ref(&arg))?;
                if !ops::truthy(&more) {
                    return Ok(None);
                }
            }
            let v = self.call_method(seq, "_iter_get", &[ops::array_items(&arg).and_then(|x| x.first().cloned()).unwrap_or_default()])?;
            return Ok(Some((Value::Int(1), v)));
        };
        let item = match seq {
            Value::Array(g) => ops::with_array(g, |x| x.items.get(i as usize).cloned()),
            Value::Packed(g) => ops::with_packed(g, |p| p.get(i as usize)),
            Value::Int(n) => (i < *n).then_some(Value::Int(i)),
            _ => None,
        };
        Ok(item.map(|v| {
            *state = Value::Int(i + 1);
            (Value::Int(i + 1), v)
        }))
    }
}

/// The function value a method call on `obj` runs (`Method` op slow path).
pub fn method_of(rt: &mut Runtime, obj: &Value, name: &str) -> R<Value> {
    match obj {
        Value::Object(g) => {
            // SAFETY: instances are only borrowed mutably for short writes.
            if let Some(i) = unsafe { instance_ref(g) } {
                let freed = i.freed;
                let class = i.class.clone();
                // SAFETY: classes are immutable once built.
                let k = unsafe { class_ref(&class) };
                if let Some(m) = k.methods.get(name) {
                    if freed {
                        return Err(err(format!("Attempt to call function '{name}' in base 'previously freed' on a null instance.")));
                    }
                    if m.func.is_nil() {
                        return Err(err(format!("Attempt to call abstract method \"{name}()\".")));
                    }
                    return Ok(m.func.clone());
                }
                if let Some(f) = k.natives.get(name) {
                    if freed && name != "is_queued_for_deletion" {
                        return Err(err(format!("Attempt to call function '{name}' in base 'previously freed' on a null instance.")));
                    }
                    return Ok(f.clone());
                }
                if freed {
                    return Err(err(format!("Attempt to call function '{name}' in base 'previously freed' on a null instance.")));
                }
                return Err(err(format!("Invalid call. Nonexistent function '{name}' in base '{}'.", ops::base_desc(obj))));
            }
            if let Some(f) = crate::builtins::object_native(rt, obj, name) {
                return Ok(f);
            }
            Err(err(format!("Invalid call. Nonexistent function '{name}' in base '{}'.", ops::base_desc(obj))))
        }
        Value::Class(g) => {
            // SAFETY: as above.
            let k = unsafe { class_ref(g) };
            if let Some(m) = k.methods.get(name) {
                if !m.is_static {
                    return Err(err(format!(
                        "Cannot call non-static function \"{name}()\" on the class \"{}\" directly. Make an instance instead.",
                        k.name
                    )));
                }
                return Ok(m.func.clone());
            }
            if let Some(f) = crate::builtins::class_native(rt, g, name) {
                return Ok(f);
            }
            Err(err(format!("Invalid call. Nonexistent function '{name}' in base '{}'.", ops::base_desc(obj))))
        }
        Value::Nil => Err(err(format!("Attempt to call function '{name}' in base 'null instance' on a null instance."))),
        _ => match crate::builtins::builtin_method(rt, obj, name) {
            Some(f) => Ok(f),
            None => Err(err(format!("Invalid call. Nonexistent function '{name}' in base '{}'.", ops::base_desc(obj)))),
        },
    }
}

/// The declaration of script method `name` of `obj` (an instance or a class).
pub fn method_info(_rt: &mut Runtime, obj: &Value, name: &str) -> Option<Rc<crate::class::MethodInfo>> {
    let c = ops::class_of(obj)?;
    // SAFETY: classes are immutable once built.
    unsafe { class_ref(&c) }.methods.get(name).cloned()
}

/// Declared parameters of a script function value (lambdas included).
pub fn func_param_count(f: &Value) -> i64 {
    match f {
        // SAFETY: function objects are immutable.
        Value::Func(g) => match unsafe { &payload(g).kind } {
            ObjKind::Closure(c) | ObjKind::CoClosure(c) => c.cl.proto.data.nuser as i64,
            _ => 0,
        },
        _ => 0,
    }
}

/// `name in obj` for objects: a property, method or signal.
pub fn has_property(_rt: &mut Runtime, obj: &Value, name: &str) -> bool {
    match ops::class_of(obj) {
        // SAFETY: as above.
        Some(c) => {
            let k = unsafe { class_ref(&c) };
            k.field_map.contains_key(name) || crate::builtins::native_property(&k.native, name).is_some()
        }
        None => false,
    }
}

/// Read member `name` of `obj` (`GetField` slow path).
pub fn get_member(rt: &mut Runtime, obj: &Value, name: &str) -> R<Value> {
    if let Some(raw) = name.strip_prefix("@raw.") {
        return Ok(raw_get(obj, raw));
    }
    match obj {
        Value::Object(g) => {
            // SAFETY: as above.
            let Some(i) = (unsafe { instance_ref(g) }) else {
                return crate::builtins::object_get(rt, obj, name);
            };
            if i.freed {
                return Err(err(format!("Invalid access to property or key '{name}' on a base object of type 'previously freed'.")));
            }
            let class = i.class.clone();
            // SAFETY: as above.
            let k = unsafe { class_ref(&class) };
            if let Some(&idx) = k.field_map.get(name) {
                if let Some(getter) = k.fields[idx as usize].getter.clone() {
                    return rt.call_method(obj, &getter, &[]);
                }
                return Ok(i.fields[idx as usize].clone());
            }
            if k.methods.contains_key(name) || k.natives.contains_key(name) {
                return Ok(ops::new_callable(CallableObj::Method { obj: obj.clone(), name: name.into() }));
            }
            if k.signals.contains_key(name) {
                return Ok(ops::new_signal(obj.clone(), name));
            }
            if let Some(v) = static_get(rt, &class, name) {
                return v;
            }
            if let Some(v) = crate::builtins::native_property(&k.native, name) {
                return v(rt, obj);
            }
            Err(err(format!("Invalid access to property or key '{name}' on a base object of type '{}'.", ops::base_desc(obj))))
        }
        Value::Class(g) => {
            if let Some(v) = static_get(rt, g, name) {
                return v;
            }
            // SAFETY: as above.
            let k = unsafe { class_ref(g) };
            let constructor = name == "new" && crate::builtins::class_native(rt, g, name).is_some();
            if constructor || k.methods.contains_key(name) || k.natives.contains_key(name) {
                return Ok(ops::new_callable(CallableObj::Method { obj: obj.clone(), name: name.into() }));
            }
            if let Some(v) = crate::builtins::class_property(rt, g, name) {
                return Ok(v);
            }
            Err(err(format!("Invalid access to property or key '{name}' on a base object of type '{}'.", ops::base_desc(obj))))
        }
        Value::Dict(g) => match ops::dict_get(g, &Value::str(name)) {
            Some(v) => Ok(v),
            None => Err(err(format!("Invalid access to property or key '{name}' on a base object of type 'Dictionary'."))),
        },
        Value::Host(_) => match crate::bind::host_get(rt, obj, name) {
            Some(r) => r,
            None => Err(err(format!("Invalid access to property or key '{name}' on a base object of type '{}'.", ops::type_name(obj)))),
        },
        Value::Nil => Err(err(format!("Invalid access to property or key '{name}' on a base object of type 'Nil'."))),
        _ => match crate::builtins::builtin_method(rt, obj, name) {
            Some(f) => Ok(ops::new_callable(CallableObj::Native { func: f, this: Some(obj.clone()), name: name.into() })),
            None => match crate::builtins::builtin_property(rt, obj, name) {
                Some(v) => Ok(v),
                None => Err(err(format!("Invalid access to property or key '{name}' on a base object of type '{}'.", ops::type_name(obj)))),
            },
        },
    }
}

/// A static variable or constant of `class` (or its bases).
fn static_get(rt: &mut Runtime, class: &Gc<Obj>, name: &str) -> Option<R<Value>> {
    if let Some((c, i)) = ClassObj::static_slot(class, name) {
        // SAFETY: as above.
        let sv = &unsafe { class_ref(&c) }.statics[i];
        if let Some(g) = sv.getter.clone() {
            return Some(rt.call_method(&Value::Class(c.clone()), &g, &[]));
        }
        return Some(Ok(sv.value.clone()));
    }
    // SAFETY: as above.
    unsafe { class_ref(class) }.constant(name).map(Ok)
}

/// Write member `name` of `obj` (`SetField` slow path).
pub fn set_member(rt: &mut Runtime, obj: &Value, name: &str, val: Value) -> R<()> {
    if let Some(raw) = name.strip_prefix("@raw.") {
        return raw_set(rt, obj, raw, val);
    }
    match obj {
        Value::Object(g) => {
            // SAFETY: as above.
            let Some(i) = (unsafe { instance_ref(g) }) else {
                return Err(err(format!("Invalid assignment of property or key '{name}' with value of type '{}' on a base object of type '{}'.", ops::type_name(&val), ops::base_desc(obj))));
            };
            if i.freed {
                return Err(err(format!("Invalid assignment of property or key '{name}' with value of type '{}' on a base object of type 'previously freed'.", ops::type_name(&val))));
            }
            let class = i.class.clone();
            // SAFETY: as above.
            let k = unsafe { class_ref(&class) };
            if let Some(&idx) = k.field_map.get(name) {
                let f = &k.fields[idx as usize];
                if let Some(setter) = f.setter.clone() {
                    rt.call_method(obj, &setter, &[val])?;
                    return Ok(());
                }
                let ty = f.ty.clone();
                let v = match ops::coerce(rt, val.clone(), &ty, ops::Coerce::Assign) {
                    Ok(v) => v,
                    Err(_) => {
                        return Err(err(format!(
                            "Invalid assignment of property or key '{name}' with value of type '{}' on a base object of type '{}'.",
                            ops::type_name(&val),
                            ops::base_desc(obj)
                        )))
                    }
                };
                set_field(g, idx as usize, v);
                return Ok(());
            }
            if ClassObj::static_slot(&class, name).is_some() {
                return static_set(rt, &class, name, val);
            }
            if crate::builtins::native_property_set(rt, obj, name, val.clone())? {
                return Ok(());
            }
            Err(err(format!(
                "Invalid assignment of property or key '{name}' with value of type '{}' on a base object of type '{}'.",
                ops::type_name(&val),
                ops::base_desc(obj)
            )))
        }
        Value::Class(g) => {
            if ClassObj::static_slot(g, name).is_some() {
                return static_set(rt, g, name, val);
            }
            Err(err(format!(
                "Invalid assignment of property or key '{name}' with value of type '{}' on a base object of type '{}'.",
                ops::type_name(&val),
                ops::base_desc(obj)
            )))
        }
        Value::Dict(_) => set_index(rt, obj, &Value::str(name), val),
        Value::Host(_) => match crate::bind::host_set(rt, obj, name, val.clone()) {
            Some(r) => r,
            None => Err(err(format!(
                "Invalid assignment of property or key '{name}' with value of type '{}' on a base object of type '{}'.",
                ops::type_name(&val),
                ops::type_name(obj)
            ))),
        },
        _ => Err(err(format!(
            "Invalid assignment of property or key '{name}' with value of type '{}' on a base object of type '{}'.",
            ops::type_name(&val),
            ops::type_name(obj)
        ))),
    }
}

pub(crate) fn set_field(g: &Gc<Obj>, idx: usize, v: Value) {
    if let ObjKind::Instance(i) = &mut g.borrow_mut().kind {
        if let Some(slot) = i.fields.get_mut(idx) {
            *slot = v;
        }
    }
}

fn static_set(rt: &mut Runtime, class: &Gc<Obj>, name: &str, val: Value) -> R<()> {
    let Some((c, i)) = ClassObj::static_slot(class, name) else { return Ok(()) };
    // SAFETY: as above.
    let (setter, ty) = {
        let sv = &unsafe { class_ref(&c) }.statics[i];
        (sv.setter.clone(), sv.ty.clone())
    };
    if let Some(s) = setter {
        rt.call_method(&Value::Class(c.clone()), &s, &[val])?;
        return Ok(());
    }
    let v = ops::coerce(rt, val, &ty, ops::Coerce::Assign)?;
    raw_static_set(&c, i, v);
    Ok(())
}

fn raw_static_set(c: &Gc<Obj>, i: usize, v: Value) {
    if let ObjKind::Class(k) = &mut c.borrow_mut().kind {
        k.statics[i].value = v;
    }
}

/// `obj[key]`.
pub fn get_index(rt: &mut Runtime, obj: &Value, key: &Value) -> R<Value> {
    match (obj, key) {
        (Value::Array(g), Value::Int(_) | Value::Float(_)) => {
            let idx = key.as_f64().map(|f| f as i64).unwrap_or(0);
            ops::with_array(g, |a| {
                let n = a.items.len() as i64;
                let j = if idx < 0 { idx + n } else { idx };
                if j < 0 || j >= n {
                    Err(err(format!("Out of bounds get index '{idx}' (on base: 'Array')")))
                } else {
                    Ok(a.items[j as usize].clone())
                }
            })
        }
        (Value::Dict(g), _) => match ops::dict_get(g, key) {
            Some(v) => Ok(v),
            None => Err(err(format!("Invalid access to property or key '{}' on a base object of type '{}'.", key_text(rt, key), dict_type_name(g)))),
        },
        (Value::Str(s) | Value::StrName(s), Value::Int(i)) => {
            let n = s.chars().count() as i64;
            let j = if *i < 0 { i + n } else { *i };
            match s.chars().nth(j.max(0) as usize).filter(|_| j >= 0) {
                Some(c) => Ok(Value::string(c.to_string())),
                None => Err(err(format!("Out of bounds get index '{i}' (on base: 'String')"))),
            }
        }
        (Value::Packed(g), Value::Int(i)) => ops::with_packed(g, |p| {
            let n = p.len() as i64;
            let j = if *i < 0 { i + n } else { *i };
            if j < 0 {
                return Err(err(format!("Out of bounds get index '{i}' (on base: '{}')", p.kind().name())));
            }
            p.get(j as usize).ok_or_else(|| err(format!("Out of bounds get index '{i}' (on base: '{}')", p.kind().name())))
        }),
        (Value::Object(_), _) if key.as_text().is_some() => get_member(rt, obj, key.as_text().unwrap()),
        (Value::Host(_), _) => match crate::bind::host_index(rt, obj, key) {
            Some(r) => r,
            None => Err(err(format!("Invalid access to property or key '{}' on a base object of type '{}'.", key_text(rt, key), ops::type_name(obj)))),
        },
        _ => {
            if let (Value::Array(_), _) = (obj, key) {
                return Err(err(format!("Invalid access to property or key '{}' on a base object of type 'Array'.", key_text(rt, key))));
            }
            Err(err(format!("Invalid access to property or key '{}' on a base object of type '{}'.", key_text(rt, key), ops::type_name(obj))))
        }
    }
}

fn key_text(rt: &mut Runtime, k: &Value) -> String {
    ops::stringify(rt, k)
}

fn dict_type_name(g: &Gc<Obj>) -> String {
    ops::with_dict(g, |d| match (&d.key, &d.val) {
        (None, None) => "Dictionary".to_string(),
        (k, v) => format!(
            "Dictionary[{}, {}]",
            k.as_deref().map_or("Variant".into(), |t| t.name()),
            v.as_deref().map_or("Variant".into(), |t| t.name())
        ),
    })
}

/// `obj[key] = val`.
pub fn set_index(rt: &mut Runtime, obj: &Value, key: &Value, val: Value) -> R<()> {
    match obj {
        Value::Array(g) => {
            let Some(idx) = key.as_f64().map(|f| f as i64).filter(|_| !matches!(key, Value::Bool(_))) else {
                return Err(err(format!("Invalid assignment of property or key '{}' with value of type '{}' on a base object of type 'Array'.", key_text(rt, key), ops::type_name(&val))));
            };
            let (ro, elem, n) = ops::with_array(g, |a| (a.read_only, a.elem.clone(), a.items.len() as i64));
            if ro {
                return Err(err("Invalid assignment on read-only value (on base: 'Array')."));
            }
            let val = match &elem {
                Some(t) => crate::builtins::array::typed_value(rt, val, t)?,
                None => val,
            };
            let j = if idx < 0 { idx + n } else { idx };
            if j < 0 || j >= n {
                return Err(err(format!("Out of bounds set index '{idx}' (on base: 'Array')")));
            }
            ops::with_array_mut(g, |a| a.items[j as usize] = val);
            Ok(())
        }
        Value::Dict(g) => {
            let (ro, kt, vt_) = ops::with_dict(g, |d| (d.read_only, d.key.clone(), d.val.clone()));
            if ro {
                return Err(err("Invalid assignment on read-only value (on base: 'Dictionary')."));
            }
            let bad = |rt: &mut Runtime| {
                err(format!(
                    "Invalid assignment of property or key '{}' with value of type '{}' on a base object of type '{}'.",
                    key_text(rt, key),
                    ops::type_name(&val),
                    dict_type_name(g)
                ))
            };
            let k = match &kt {
                Some(t) => match ops::coerce(rt, key.clone(), t, ops::Coerce::Assign) {
                    Ok(k) => k,
                    Err(_) => return Err(bad(rt)),
                },
                None => key.clone(),
            };
            let v = match &vt_ {
                Some(t) => match ops::coerce(rt, val.clone(), t, ops::Coerce::Assign) {
                    Ok(v) => v,
                    Err(_) => return Err(bad(rt)),
                },
                None => val,
            };
            ops::dict_set(g, k, v);
            Ok(())
        }
        Value::Packed(g) => {
            let Value::Int(i) = key else {
                return Err(err(format!("Invalid assignment of property or key '{}' with value of type '{}' on a base object of type '{}'.", key_text(rt, key), ops::type_name(&val), ops::type_name(obj))));
            };
            crate::builtins::packed::set(rt, g, *i, val)
        }
        Value::Object(_) if key.as_text().is_some() => set_member(rt, obj, key.as_text().unwrap(), val),
        Value::Host(_) => match crate::bind::host_set_index(rt, obj, key, val.clone()) {
            Some(r) => r,
            None => Err(err(format!(
                "Invalid assignment of property or key '{}' with value of type '{}' on a base object of type '{}'.",
                key_text(rt, key),
                ops::type_name(&val),
                ops::type_name(obj)
            ))),
        },
        _ => Err(err(format!(
            "Invalid assignment of property or key '{}' with value of type '{}' on a base object of type '{}'.",
            key_text(rt, key),
            ops::type_name(&val),
            ops::type_name(obj)
        ))),
    }
}

/// Create an instance of a script or native class (`Class.new(args...)`).
pub fn instantiate(rt: &mut Runtime, class: &Gc<Obj>, args: &[Value]) -> R<Value> {
    // SAFETY: as above.
    let k = unsafe { class_ref(class) };
    if k.is_abstract {
        return Err(err("Invalid call function 'new' in base 'GDScript': Can't instantiate an abstract class."));
    }
    let obj = rt.alloc_instance(class);
    // Field initializers, base classes first.
    let mut chain = Vec::new();
    let mut c = Some(class.clone());
    while let Some(x) = c {
        // SAFETY: as above.
        let kx = unsafe { class_ref(&x) };
        if let Some(i) = &kx.init {
            chain.push(i.clone());
        }
        c = kx.base.clone();
    }
    for f in chain.iter().rev() {
        rt.call_fn(f, std::slice::from_ref(&obj))?;
    }
    if let Some(m) = k.methods.get("_init").cloned() {
        if !m.func.is_nil() {
            let mut full = Vec::with_capacity(args.len() + 1);
            full.push(obj.clone());
            full.extend_from_slice(args);
            rt.call_fn(&m.func, &full)?;
        }
    } else if !args.is_empty() {
        return Err(err("Invalid call to function 'new' in base 'GDScript'. Expected 0 arguments.".to_string()));
    }
    Ok(obj)
}

/// Emit signal `name` of `obj` with `args`.
pub fn emit_signal(rt: &mut Runtime, obj: &Value, name: &str, args: &[Value]) -> R<()> {
    let Value::Object(g) = obj else { return Ok(()) };
    let conns: Vec<(Value, i64)> = match &g.borrow().kind {
        ObjKind::Instance(i) => i.conns.iter().filter(|c| c.signal.as_str() == name).map(|c| (c.callable.clone(), c.flags)).collect(),
        _ => Vec::new(),
    };
    // One-shot connections (and awaiting coroutines) go before they run.
    if let ObjKind::Instance(i) = &mut g.borrow_mut().kind {
        i.conns.retain(|c| !(c.signal.as_str() == name && c.flags & crate::builtins::CONNECT_ONE_SHOT != 0));
    }
    for (c, _) in conns {
        match &c {
            Value::Object(s) if matches!(unsafe { &payload(s).kind }, ObjKind::State(_)) => {
                let v = match args.len() {
                    0 => Value::Nil,
                    1 => args[0].clone(),
                    _ => ops::new_array(args.to_vec(), None),
                };
                resume_state(rt, s, v);
            }
            _ => {
                if let Err(e) = rt.call_callable(&c, args) {
                    if crate::runtime::is_interrupt(&e) {
                        return Err(e);
                    }
                    if let Value::Str(m) = &e {
                        rt.engine_error(m, None);
                    }
                }
            }
        }
    }
    Ok(())
}

/// Connect `callable` to signal `name` of instance `obj`.
pub fn connect(obj: &Gc<Obj>, name: &str, callable: Value, flags: i64) {
    if let ObjKind::Instance(i) = &mut obj.borrow_mut().kind {
        i.conns.push(Conn { signal: name.into(), callable, flags });
    }
}

/// Resume a suspended coroutine with the value its `await` evaluates to.
pub fn resume_state(rt: &mut Runtime, s: &Gc<Obj>, v: Value) {
    let th = match &mut s.borrow_mut().kind {
        ObjKind::State(st) => st.th.take(),
        _ => None,
    };
    let Some(mut th) = th else { return };
    th.deliver_resume(&[v]);
    run_coroutine(rt, s, th);
}

/// Run a coroutine thread until it returns or suspends again; `s` is its state object.
fn run_coroutine(rt: &mut Runtime, s: &Gc<Obj>, mut th: Box<VmThread>) {
    let saved = rt.th;
    rt.th = &mut *th;
    let r = lumen_vm::bytecode::run(rt, &mut th, None);
    rt.th = saved;
    match r {
        Ok(lumen_vm::bytecode::Exit::Return(n)) => {
            let v = if n > 0 { th.slot(th.top() - n).clone() } else { Value::Nil };
            finish_state(rt, s, v);
        }
        Ok(lumen_vm::bytecode::Exit::Suspend(Suspend::Await(w))) => {
            if let ObjKind::State(st) = &mut s.borrow_mut().kind {
                st.th = Some(th);
            }
            wait_on(rt, &w, Value::Object(s.clone()));
        }
        Ok(lumen_vm::bytecode::Exit::Suspend(_)) => finish_state(rt, s, Value::Nil),
        Err(_) => finish_state(rt, s, Value::Nil),
    }
}

fn finish_state(rt: &mut Runtime, s: &Gc<Obj>, v: Value) {
    let waiters = match &mut s.borrow_mut().kind {
        ObjKind::State(st) => {
            st.done = true;
            st.result = v.clone();
            std::mem::take(&mut st.waiters)
        }
        _ => Vec::new(),
    };
    for w in waiters {
        match &w {
            Value::Object(g) if matches!(unsafe { &payload(g).kind }, ObjKind::State(_)) => resume_state(rt, g, v.clone()),
            c => {
                let _ = rt.call_callable(c, std::slice::from_ref(&v));
            }
        }
    }
}

/// Make `waiter` (a state object) resume when `on` (a signal or a state) fires.
fn wait_on(rt: &mut Runtime, on: &Value, waiter: Value) {
    match on {
        Value::Signal(g) => {
            let (obj, name) = match &g.borrow().kind {
                ObjKind::Signal(s) => (s.obj.clone(), s.name.clone()),
                _ => return,
            };
            match &obj {
                Value::Object(o) if matches!(unsafe { &payload(o).kind }, ObjKind::Instance(_)) => {
                    connect(o, name.as_str(), waiter, crate::builtins::CONNECT_ONE_SHOT);
                }
                Value::Object(o) if name.as_str() == "completed" => {
                    if let ObjKind::State(st) = &mut o.borrow_mut().kind {
                        st.waiters.push(waiter);
                    }
                }
                _ => {}
            }
        }
        Value::Object(o) => {
            let done = match &mut o.borrow_mut().kind {
                ObjKind::State(st) if !st.done => {
                    st.waiters.push(waiter.clone());
                    None
                }
                ObjKind::State(st) => Some(st.result.clone()),
                _ => Some(Value::Nil),
            };
            if let (Some(v), Value::Object(w)) = (done, &waiter) {
                resume_state(rt, w, v);
            }
        }
        _ => {}
    }
}

/// Call a coroutine function: run it on its own thread until it returns (its value) or awaits
/// (a function state the caller can await).
fn call_coroutine(rt: &mut Runtime, f: &GdFn, args: &[Value]) -> R<Value> {
    let fv = Value::Func(alloc(ObjKind::Closure(GdFn { cl: Closure::over(f.cl.proto.clone(), f.cl.upvals.clone()) })));
    let mut th = Box::new(VmThread::new());
    th.set_yieldable(true);
    th.set_max_depth(crate::runtime::MAX_DEPTH);
    th.prepare(rt, fv, args)?;
    let saved = rt.th;
    rt.th = &mut *th;
    let r = lumen_vm::bytecode::run(rt, &mut th, None);
    rt.th = saved;
    match r? {
        lumen_vm::bytecode::Exit::Return(n) => Ok(if n > 0 { th.slot(th.top() - n).clone() } else { Value::Nil }),
        lumen_vm::bytecode::Exit::Suspend(Suspend::Await(w)) => {
            let s = alloc(ObjKind::State(FuncState { th: Some(th), waiters: Vec::new(), done: false, result: Value::Nil, name: f.cl.proto.data.func.clone() }));
            wait_on(rt, &w, Value::Object(s.clone()));
            Ok(Value::Object(s))
        }
        lumen_vm::bytecode::Exit::Suspend(_) => Ok(Value::Nil),
    }
}

fn is_state(v: &Value) -> Option<&Gc<Obj>> {
    match v {
        // SAFETY: state objects are borrowed mutably only for short updates.
        Value::Object(g) if matches!(unsafe { &payload(g).kind }, ObjKind::State(_)) => Some(g),
        _ => None,
    }
}

impl Lang for Runtime {
    type Value = Value;
    type Ic = Ic;
    type ProtoData = GdProto;
    type JitView = ();
    type JitLook = ();

    const HAS_INT: bool = true;
    const TYPED_ARITH: bool = true;

    #[cfg(feature = "jit")]
    const JIT: Option<JitSpec> = Some(JitSpec {
        num_tag: 3,
        nil_tag: 0,
        null_tag: None,
        trivial: 1 << 0 | 1 << 1 | 1 << 2 | 1 << 3,
        truth: &[Truth::False, Truth::Bool, Truth::Nonzero, Truth::Slow],
        kinds: &const { lumen_vm::bytecode::jit::tag_kinds(crate::value::KINDS) },
        ieee: &[ArithOp::Add, ArithOp::Sub, ArithOp::Mul, ArithOp::Div],
        rc: Some(RcSpec {
            tags: 1 << 4 | 1 << 5 | 1 << 6 | 1 << 7 | 1 << 8 | 1 << 9 | 1 << 10 | 1 << 11 | 1 << 12 | 1 << 13 | 1 << 14 | 1 << 15 | 1 << 16,
            offset: 0,
            wide: false,
            sticky: true,
            quiet: false,
        }),
        cell: Some(CellSpec { tag: T_CELL, offset: cell_offset, packed: None, kind: None, kind_class: lumen_vm::bytecode::jit::HEAP, class: lumen_vm::bytecode::jit::HEAP, relied: None }),
        call: Some(CallSpec { tag: T_FUNC, kind: Some((kind_offset, 1)), closure: closure_offset }),
        int_tag: Some(2),
        num_ints: false,
        int_div: Some(IntDivSpec { div: ArithOp::Div, round: IntRound::Trunc, checked_rem: false }),
        float_mod: None,
        vector: None,
    });

    #[inline(always)]
    fn num(v: &Value) -> Option<f64> {
        match v {
            Value::Float(f) => Some(*f),
            _ => None,
        }
    }
    #[inline(always)]
    fn from_num(n: f64) -> Value {
        Value::Float(n)
    }
    #[inline(always)]
    fn int(v: &Value) -> Option<i64> {
        match v {
            Value::Int(i) => Some(*i),
            _ => None,
        }
    }
    #[inline(always)]
    fn from_int(i: i64) -> Value {
        Value::Int(i)
    }
    #[inline(always)]
    fn from_bool(b: bool) -> Value {
        Value::Bool(b)
    }
    #[inline(always)]
    fn trivial(v: &Value) -> bool {
        v.tag() <= 3
    }
    #[inline(always)]
    fn is_nil(v: &Value) -> bool {
        matches!(v, Value::Nil)
    }

    #[inline(always)]
    fn arith_num(op: ArithOp, a: f64, b: f64) -> Option<f64> {
        match op {
            ArithOp::Add => Some(a + b),
            ArithOp::Sub => Some(a - b),
            ArithOp::Mul => Some(a * b),
            ArithOp::Div => Some(a / b),
            ArithOp::Pow => Some(lumen_vm::bytecode::power(a, b)),
            _ => None,
        }
    }

    #[inline(always)]
    fn arith_int(op: ArithOp, a: i64, b: i64) -> Option<Value> {
        match op {
            ArithOp::Add => Some(Value::Int(a.wrapping_add(b))),
            ArithOp::Sub => Some(Value::Int(a.wrapping_sub(b))),
            ArithOp::Mul => Some(Value::Int(a.wrapping_mul(b))),
            ArithOp::Div if b != 0 => Some(Value::Int(a.wrapping_div(b))),
            ArithOp::Mod if b != 0 => Some(Value::Int(a.wrapping_rem(b))),
            _ => None,
        }
    }

    #[inline]
    fn add_borrowed(
        _: &lumen_vm::bytecode::Proto<Self>,
        _: usize,
        a: &Value,
        b: &Value,
    ) -> Option<Value> {
        let x = a.as_string_like()?;
        let y = b.as_string_like()?;
        Some(Value::Str(crate::value::GStr::concat2(x, y)))
    }

    fn arith_slow(&mut self, th: &mut VmThread, op: ArithOp, a: Value, b: Value) -> R<Value> {
        self.set_th(th);
        let o = match op {
            ArithOp::Add => Op::Add,
            ArithOp::Sub => Op::Sub,
            ArithOp::Mul => Op::Mul,
            ArithOp::Div | ArithOp::IDiv => Op::Div,
            ArithOp::Mod => Op::Mod,
            ArithOp::Pow => Op::Pow,
        };
        ops::binop(self, o, &a, &b)
    }

    fn neg_slow(&mut self, _th: &mut VmThread, a: Value) -> R<Value> {
        ops::neg(&a)
    }

    #[inline(always)]
    fn compare_fast(op: CmpOp, a: &Value, b: &Value) -> Option<bool> {
        let (x, y) = match (a, b) {
            (Value::Int(x), Value::Int(y)) => {
                return Some(match op {
                    CmpOp::Eq => x == y,
                    CmpOp::Ne => x != y,
                    CmpOp::Lt => x < y,
                    CmpOp::Le => x <= y,
                    CmpOp::Gt => x > y,
                    CmpOp::Ge => x >= y,
                })
            }
            (Value::Float(x), Value::Float(y)) => (*x, *y),
            (Value::Int(x), Value::Float(y)) => (*x as f64, *y),
            (Value::Float(x), Value::Int(y)) => (*x, *y as f64),
            (Value::Str(x), Value::Str(y)) if matches!(op, CmpOp::Eq | CmpOp::Ne) => {
                let e = x.as_str() == y.as_str();
                return Some(if op == CmpOp::Eq { e } else { !e });
            }
            _ => return None,
        };
        Some(match op {
            CmpOp::Eq => x == y,
            CmpOp::Ne => x != y,
            CmpOp::Lt => x < y,
            CmpOp::Le => x <= y,
            CmpOp::Gt => x > y,
            CmpOp::Ge => x >= y,
        })
    }

    fn compare_slow(&mut self, th: &mut VmThread, op: CmpOp, a: Value, b: Value) -> R<Value> {
        self.set_th(th);
        let o = match op {
            CmpOp::Eq => Op::Eq,
            CmpOp::Ne => Op::Ne,
            CmpOp::Lt => Op::Lt,
            CmpOp::Le => Op::Le,
            CmpOp::Gt => Op::Gt,
            CmpOp::Ge => Op::Ge,
        };
        ops::binop(self, o, &a, &b)
    }

    #[inline]
    fn kind_of(&self, v: &Value) -> u8 {
        crate::value::KINDS[v.tag() as usize]
    }

    #[inline(always)]
    fn truthy(v: &Value) -> Option<bool> {
        match v {
            Value::Nil => Some(false),
            Value::Bool(b) => Some(*b),
            Value::Int(i) => Some(*i != 0),
            _ => None,
        }
    }

    fn truthy_slow(&mut self, _th: &mut VmThread, v: Value) -> R<bool> {
        Ok(ops::truthy(&v))
    }

    fn len_slow(&mut self, _th: &mut VmThread, v: Value) -> R<Value> {
        let n = match &v {
            Value::Array(g) => ops::with_array(g, |a| a.items.len()),
            Value::Dict(g) => ops::with_dict(g, |d| d.map.len()),
            Value::Str(s) | Value::StrName(s) => s.chars().count(),
            Value::Packed(g) => ops::with_packed(g, |p| p.len()),
            _ => return Err(err(format!("Invalid call. Nonexistent function 'size' in base '{}'.", ops::type_name(&v)))),
        };
        Ok(Value::Int(n as i64))
    }

    fn concat(&mut self, th: &mut VmThread, first: usize, n: usize) -> R<Value> {
        let mut s = String::new();
        for i in 0..n {
            let v = th.slot(first + i).clone();
            s.push_str(&ops::stringify(self, &v));
        }
        Ok(Value::string(s))
    }

    // ---- indexing ---------------------------------------------------------------------------------

    #[inline]
    fn get_index_fast(&mut self, obj: &Value, key: &Value) -> Option<Value> {
        if let (Value::Array(g), Value::Int(i)) = (obj, key) {
            // SAFETY: arrays are only borrowed mutably for short writes.
            if let ObjKind::Array(a) = unsafe { &payload(g).kind } {
                if *i >= 0 {
                    return a.items.get(*i as usize).cloned();
                }
            }
        }
        if let Value::Dict(g) = obj {
            // SAFETY: dictionaries are only borrowed mutably for short writes.
            if let ObjKind::Dict(d) = unsafe { &payload(g).kind } {
                let h = ops::key_hash(key);
                return d.map.find(h, |x| ops::key_eq(x, key)).and_then(|p| d.map.get(p)).map(|e| e.val.clone());
            }
        }
        None
    }

    fn get_index_slow(&mut self, th: &mut VmThread, obj: Value, key: Value) -> R<Value> {
        self.set_th(th);
        get_index(self, &obj, &key)
    }

    #[inline]
    fn set_index_fast(&mut self, obj: &Value, key: &Value, val: &Value) -> bool {
        if let (Value::Array(g), Value::Int(i)) = (obj, key) {
            if let Ok(mut b) = g.try_borrow_mut() {
                if let ObjKind::Array(a) = &mut b.kind {
                    if a.elem.is_none() && !a.read_only && *i >= 0 {
                        if let Some(slot) = a.items.get_mut(*i as usize) {
                            *slot = val.clone();
                            return true;
                        }
                    }
                }
            }
        }
        if let (Value::Dict(g), Value::Nil | Value::Bool(_) | Value::Int(_) | Value::Float(_) | Value::Str(_) | Value::StrName(_)) = (obj, key) {
            if let Ok(mut b) = g.try_borrow_mut() {
                if let ObjKind::Dict(d) = &mut b.kind {
                    if d.key.is_none() && d.val.is_none() && !d.read_only {
                        let h = ops::key_hash(key);
                        match d.map.find_or_vacant(h, |x| ops::key_eq(x, key)) {
                            Ok(p) => {
                                if let Some(slot) = d.map.val_mut(p) {
                                    *slot = val.clone();
                                }
                            }
                            Err(vac) => {
                                d.map.insert_vacant(vac, h, key.clone(), val.clone());
                            }
                        }
                        return true;
                    }
                }
            }
        }
        false
    }

    fn set_index_slow(&mut self, th: &mut VmThread, obj: Value, key: Value, val: Value) -> R<()> {
        self.set_th(th);
        set_index(self, &obj, &key, val)
    }

    // ---- fields -----------------------------------------------------------------------------------

    #[inline]
    fn get_field_fast(&mut self, obj: &Value, _name: &Value, ic: &Cell<Ic>) -> Option<Value> {
        let c = ic.get();
        if let Value::Object(g) = obj {
            if c.kind == IC_FIELD {
                // SAFETY: instances are only borrowed mutably for short writes.
                if let ObjKind::Instance(i) = unsafe { &payload(g).kind } {
                    if class_key(&i.class) == c.key {
                        return i.fields.get(c.val).cloned();
                    }
                }
            }
        } else if let Value::Class(g) = obj {
            if c.kind == IC_STATIC && class_key(g) == c.key {
                // SAFETY: as above.
                if let ObjKind::Class(k) = unsafe { &payload(g).kind } {
                    return k.statics.get(c.val).map(|s| s.value.clone());
                }
            }
        }
        None
    }

    fn get_field_slow(&mut self, th: &mut VmThread, obj: Value, name: &Value, ic: &Cell<Ic>) -> R<Value> {
        self.set_th(th);
        let n = name.as_text().unwrap_or("");
        match &obj {
            Value::Object(g) => {
                // SAFETY: as above.
                if let Some(i) = unsafe { instance_ref(g) } {
                    if !i.freed {
                        let k = unsafe { class_ref(&i.class) };
                        if let Some(&idx) = k.field_map.get(n) {
                            if k.fields[idx as usize].getter.is_none() {
                                ic.set(Ic { key: class_key(&i.class), val: idx as usize, kind: IC_FIELD, tag: ANY_TAG });
                            }
                        }
                    }
                }
            }
            Value::Class(g) => {
                // SAFETY: as above.
                let k = unsafe { class_ref(g) };
                if let Some(i) = k.statics.iter().position(|s| &*s.name == n) {
                    if k.statics[i].getter.is_none() {
                        ic.set(Ic { key: class_key(g), val: i, kind: IC_STATIC, tag: ANY_TAG });
                    }
                }
            }
            _ => {}
        }
        get_member(self, &obj, n)
    }

    #[inline]
    fn set_field_fast(&mut self, obj: &Value, _name: &Value, val: &Value, ic: &Cell<Ic>) -> bool {
        let c = ic.get();
        if c.kind != IC_FIELD || (c.tag != ANY_TAG && c.tag != val.tag()) {
            return false;
        }
        if let Value::Object(g) = obj {
            if let Ok(mut b) = g.try_borrow_mut() {
                if let ObjKind::Instance(i) = &mut b.kind {
                    if class_key(&i.class) == c.key {
                        if let Some(slot) = i.fields.get_mut(c.val) {
                            *slot = val.clone();
                            return true;
                        }
                    }
                }
            }
        }
        false
    }

    fn set_field_slow(&mut self, th: &mut VmThread, obj: Value, name: &Value, val: Value, ic: &Cell<Ic>) -> R<()> {
        self.set_th(th);
        let n = name.as_text().unwrap_or("");
        if let Value::Object(g) = &obj {
            // SAFETY: as above.
            if let Some(i) = unsafe { instance_ref(g) } {
                if !i.freed {
                    let k = unsafe { class_ref(&i.class) };
                    if let Some(&idx) = k.field_map.get(n) {
                        let f = &k.fields[idx as usize];
                        if f.setter.is_none() {
                            let tag = match &f.ty {
                                TypeSpec::Variant => Some(ANY_TAG),
                                TypeSpec::Builtin(vt::INT) => Some(2),
                                TypeSpec::Builtin(vt::FLOAT) => Some(3),
                                TypeSpec::Builtin(vt::BOOL) => Some(1),
                                TypeSpec::Builtin(vt::STRING) => Some(4),
                                _ => None,
                            };
                            if let Some(tag) = tag {
                                ic.set(Ic { key: class_key(&i.class), val: idx as usize, kind: IC_FIELD, tag });
                            }
                        }
                    }
                }
            }
        }
        set_member(self, &obj, n, val)
    }

    #[inline]
    fn get_method_fast(&mut self, obj: &Value, _name: &Value, ic: &Cell<Ic>) -> Option<Value> {
        let c = ic.get();
        if c.kind != IC_METHOD {
            return None;
        }
        let key = match obj {
            Value::Object(g) => {
                // SAFETY: as above.
                match unsafe { &payload(g).kind } {
                    ObjKind::Instance(i) if !i.freed => class_key(&i.class),
                    _ => return None,
                }
            }
            Value::Class(g) => class_key(g) ^ 1,
            Value::Nil => return None,
            v => builtin_key(v),
        };
        if key == c.key {
            // SAFETY: the class (or type table) holding the function is alive.
            return Some(unsafe { func_from(c.val) });
        }
        None
    }

    fn get_method_slow(&mut self, th: &mut VmThread, obj: Value, name: &Value, ic: &Cell<Ic>) -> R<Value> {
        self.set_th(th);
        let n = name.as_text().unwrap_or("");
        let f = method_of(self, &obj, n)?;
        if let Value::Func(fg) = &f {
            let key = match &obj {
                Value::Object(g) => match unsafe { &payload(g).kind } {
                    ObjKind::Instance(i) => Some(class_key(&i.class)),
                    _ => None,
                },
                // The cache keeps a bare pointer, so only functions the class itself holds: `new`
                // and the other class natives are made per lookup.
                // SAFETY: classes are immutable once built.
                Value::Class(g) if unsafe { class_ref(g) }.methods.contains_key(n) => Some(class_key(g) ^ 1),
                Value::Class(_) | Value::Host(_) | Value::Nil => None,
                v => Some(builtin_key(v)),
            };
            if let Some(key) = key {
                ic.set(Ic { key, val: Gc::as_ptr(fg) as usize, kind: IC_METHOD, tag: 0 });
            }
        }
        Ok(f)
    }

    #[inline]
    fn get_global_fast(&mut self, _name: &Value, ic: &Cell<Ic>) -> Option<Value> {
        let c = ic.get();
        if c.kind == IC_GLOBAL {
            return self.globals.get(c.val).cloned();
        }
        None
    }

    fn get_global_slow(&mut self, th: &mut VmThread, name: &Value, ic: &Cell<Ic>) -> R<Value> {
        self.set_th(th);
        let n = name.as_text().unwrap_or("");
        if let Some(&i) = self.global_map.get(n) {
            ic.set(Ic { key: 0, val: i as usize, kind: IC_GLOBAL, tag: 0 });
            return Ok(self.globals[i as usize].clone());
        }
        if let Some(v) = self.global_class(n) {
            return Ok(v);
        }
        Err(err(format!("Identifier '{n}' not declared in the current scope.")))
    }

    fn set_global_slow(&mut self, _th: &mut VmThread, name: &Value, val: Value, _ic: &Cell<Ic>) -> R<()> {
        let n = name.as_text().unwrap_or("").to_string();
        self.set_global(&n, val);
        Ok(())
    }

    // ---- cells and closures -----------------------------------------------------------------------

    fn new_cell(&mut self, v: Value) -> Value {
        Value::Cell(alloc(ObjKind::Cell(v)))
    }
    fn cell_get(cell: &Value) -> Value {
        match cell {
            // SAFETY: cells are borrowed mutably only by `cell_set`.
            Value::Cell(g) => match unsafe { &payload(g).kind } {
                ObjKind::Cell(v) => v.clone(),
                _ => Value::Nil,
            },
            _ => Value::Nil,
        }
    }
    fn cell_set(cell: &Value, v: Value) {
        if let Value::Cell(g) = cell {
            if let ObjKind::Cell(x) = &mut g.borrow_mut().kind {
                *x = v;
            }
        }
    }
    fn new_closure(&mut self, c: Closure<Self>) -> Value {
        if c.proto.data.coroutine {
            Value::Func(alloc(ObjKind::CoClosure(GdFn { cl: c })))
        } else {
            Value::Func(alloc(ObjKind::Closure(GdFn { cl: c })))
        }
    }

    // ---- calls ------------------------------------------------------------------------------------

    #[inline(always)]
    fn callee(v: &Value) -> Callee<'_, Self> {
        if let Value::Func(g) = v {
            // SAFETY: a function object never changes kind; `v` keeps it alive.
            match unsafe { &payload(g).kind } {
                ObjKind::Closure(f) => Callee::Closure(&f.cl),
                ObjKind::Native(_) => Callee::Native,
                _ => Callee::Other,
            }
        } else {
            Callee::Other
        }
    }

    fn call_native(&mut self, th: &mut VmThread, call: NativeCall) -> R<NativeRet> {
        self.set_th(th);
        let Value::Func(g) = th.slot(call.func).clone() else { unreachable!("call_native on a non-function") };
        // SAFETY: native function objects are immutable.
        let f = match unsafe { &payload(&g).kind } {
            ObjKind::Native(n) => n.f,
            _ => unreachable!("call_native on a bytecode function"),
        };
        let args: Vec<Value> = th.args(&call).to_vec();
        let saved = self.callee.replace(g);
        let r = f(self, &args);
        self.callee = saved;
        let v = r?;
        th.push(v);
        Ok(NativeRet::Return(1))
    }

    fn call_other(&mut self, th: &mut VmThread, call: NativeCall) -> R<CallOther> {
        self.set_th(th);
        let f = th.slot(call.func).clone();
        match &f {
            Value::Callable(_) => {
                let args = th.args(&call).to_vec();
                let (func, full) = self.resolve_callable(&f, &args)?;
                for (i, a) in full.iter().enumerate() {
                    th.set_slot(call.first() + i, a.clone());
                }
                th.set_slot(call.func, func);
                Ok(CallOther::Retry { nargs: full.len() })
            }
            Value::Func(g) => {
                // SAFETY: as above.
                match unsafe { &payload(g).kind } {
                    ObjKind::CoClosure(cf) => {
                        let args = th.args(&call).to_vec();
                        let v = call_coroutine(self, cf, &args)?;
                        th.push(v);
                        Ok(CallOther::Return(1))
                    }
                    _ => Err(err("Attempt to call a non-callable value.")),
                }
            }
            Value::Class(g) => {
                let args = th.args(&call).to_vec();
                let v = crate::builtins::construct(self, g, &args)?;
                th.push(v);
                Ok(CallOther::Return(1))
            }
            _ => Err(self.vm_error(VmError::NotCallable(&f))),
        }
    }

    const NATIVE_LEAVES: bool = true;

    #[inline]
    fn native_leaf(&mut self, _: (&Proto<Self>, usize), f: &Value, _: Option<&Value>, args: &[Value]) -> Option<R<Value>> {
        let Value::Func(g) = f else { return None };
        // SAFETY: native function objects are immutable.
        let ObjKind::Native(n) = (unsafe { &payload(g).kind }) else { return None };
        n.leaf.then(|| (n.f)(self, args))
    }

    const RAW_ENTRIES: bool = true;

    #[cfg(feature = "jit")]
    fn raw_entry(&self, f: &Value) -> Option<lumen_bind::RawEntry> {
        let Value::Func(g) = f else { return None };
        // SAFETY: as in `callee`.
        let ObjKind::Native(n) = (unsafe { &payload(g).kind }) else { return None };
        n.raw
    }

    #[cfg(feature = "jit")]
    fn raw_error(&mut self, th: &mut VmThread, _: NativeCall, error: lumen_bind::NativeError) -> Value {
        self.set_th(th);
        <crate::bind::Gd as lumen_bind::Host>::error(self, error)
    }

    #[cfg(feature = "jit")]
    fn raw_wide(&mut self, th: &mut VmThread, _: NativeCall, n: i128) -> R<Value> {
        self.set_th(th);
        <crate::bind::Gd as lumen_bind::Host>::from_int(self, n)
    }

    const BIND_ARGS: bool = true;

    fn bind_args(&mut self, th: &mut VmThread, c: &Closure<Self>, call: NativeCall) -> R<()> {
        let d = &c.proto.data;
        let np = c.proto.nparams as usize;
        let user = call.nargs.saturating_sub(1);
        if (user < d.required as usize) || (user > d.nuser as usize && !d.rest) {
            let what = if d.required == d.nuser && !d.rest {
                format!("{}", d.nuser)
            } else if user < d.required as usize {
                format!("at least {}", d.required)
            } else {
                format!("at most {}", d.nuser)
            };
            let fname = d.func.rsplit('.').next().unwrap_or(&d.func).to_string();
            let base = ops::base_desc(th.slot(call.first()));
            return Err(err(format!("Invalid call to function '{fname}' in base '{base}'. Expected {what} argument(s).")));
        }
        let first = call.first();
        let mut args: Vec<Value> = th.slots_mut(first, call.nargs).iter_mut().map(std::mem::take).collect();
        let nuser = d.nuser as usize;
        let rest = if d.rest {
            let extra: Vec<Value> = if args.len() > 1 + nuser { args.drain(1 + nuser..).collect() } else { Vec::new() };
            Some(ops::new_array(extra, None))
        } else {
            None
        };
        th.set_top(first + np);
        for (k, v) in args.into_iter().enumerate() {
            th.set_slot(first + k, v);
        }
        for k in (1 + user.min(nuser))..(1 + nuser) {
            th.set_slot(first + k, Value::Nil);
        }
        let mut at = first + 1 + nuser;
        if let Some(r) = rest {
            th.set_slot(at, r);
            at += 1;
        }
        if at < first + np {
            th.set_slot(at, Value::Int(user.min(nuser) as i64));
        }
        Ok(())
    }

    // ---- generic for ------------------------------------------------------------------------------

    fn iter_prep(&mut self, th: &mut VmThread, a: usize) -> R<()> {
        self.set_th(th);
        let it = th.slot(a).clone();
        let [seq, state, flag] = self.iter_start(it)?;
        th.set_slot(a, seq);
        th.set_slot(a + 1, state);
        th.set_slot(a + 2, flag);
        Ok(())
    }

    fn iter_next(&mut self, th: &mut VmThread, a: usize, _nvars: usize) -> R<IterStep> {
        self.set_th(th);
        let seq = th.slot(a).clone();
        let mut state = th.slot(a + 1).clone();
        let flag = th.slot(a + 2).clone();
        match self.iter_step(&seq, &mut state, &flag)? {
            None => Ok(IterStep::Done),
            Some((control, value)) => {
                th.set_slot(a + 1, state);
                th.set_slot(a + 3, control);
                th.set_slot(a + 4, value);
                Ok(IterStep::Values)
            }
        }
    }

    // ---- extension ops ----------------------------------------------------------------------------

    fn ext_suspends(insn: &Insn) -> bool {
        insn.opcode() == ext::AWAIT
    }

    fn ext_len(op: u8, _word: u32) -> usize {
        ext::len(op)
    }

    const EXT_FAST: bool = true;
    #[cfg(feature = "jit")]
    const JIT_FAST_HOOKS: bool = true;

    #[inline(always)]
    unsafe fn ext_fast(i: &Insn, regs: *mut Value, _consts: *const Value) -> bool {
        let r = |k: usize| &*regs.add(k);
        let v = match i.opcode() {
            ext::BIN => int_bits(op_from(i.aux), r(i.b()), r(i.c())),
            ext::CONV => conv(r(i.b()), i.c()),
            ext::COERCE => return i.c() != 0 && r(i.a()).tag() as usize + 1 == i.c(),
            _ => return false,
        };
        let Some(v) = v else { return false };
        *regs.add(i.a()) = v;
        true
    }

    fn fold_uses(i: &Insn) -> Option<FoldUses> {
        let (a, b, c) = (i.a() as u8, i.b() as u8, i.c() as u8);
        let uses = |r1, r2, writes| Some(FoldUses { reads: [r1, r2], writes });
        let (none, dst) = ((0, 0), (a, 1));
        match i.opcode() {
            ext::COERCE => uses(dst, none, dst),
            ext::BIN | ext::MATCH => uses((b, 1), (c, 1), dst),
            ext::UNOP | ext::IS | ext::AS | ext::AWAIT | ext::GETRAW | ext::GETRAW_STATIC | ext::CONV | ext::MATCH_ARR | ext::MATCH_DICT
            | ext::MKCALLABLE => uses((b, 1), none, dst),
            ext::ISREF => uses((b, 1), none, dst),
            ext::NEWARRAY => uses((b, u8::try_from(i.aux).ok()?), none, dst),
            ext::NEWDICT => uses((b, u8::try_from(i.aux.checked_mul(2)?).ok()?), none, dst),
            ext::SETF => uses(dst, (b, 1), dst),
            ext::SETRAW | ext::SETRAW_STATIC | ext::ASSERT => uses(dst, (b, 1), none),
            ext::RANGE => uses((b, c), none, (a, 3)),
            ext::LAMBDA => uses(dst, (0, 1), dst),
            ext::SUPER => uses(none, none, dst),
            ext::GETNODE => uses((0, 1), none, dst),
            _ => None,
        }
    }

    fn fold_ext<'a>(i: &Insn, reg: &dyn Fn(usize) -> Option<&'a Value>) -> Option<Value> {
        match i.opcode() {
            ext::BIN => int_bits(op_from(i.aux), reg(i.b())?, reg(i.c())?),
            ext::CONV => conv(reg(i.b())?, i.c()),
            ext::COERCE => {
                let v = reg(i.a())?;
                match v {
                    Value::Int(x) if i.c() == T_FLOAT as usize + 1 => Some(Value::Float(*x as f64)),
                    _ => (i.c() == v.tag() as usize + 1).then(|| v.clone()),
                }
            }
            _ => None,
        }
    }

    fn fold_moved(data: &mut GdProto, moved: &Moved) {
        if let Some((pc, _)) = &mut data.catch {
            *pc = moved.to(*pc);
        }
    }

    const MATH: bool = true;

    #[inline]
    fn math_call(&self, f: &Value, _: &[Value]) -> Option<MathCall> {
        let Value::Func(g) = f else { return None };
        // SAFETY: as in `callee`.
        let ObjKind::Native(n) = (unsafe { &payload(g).kind }) else { return None };
        crate::math::math_fn(n.f as usize).map(|&f| MathCall { f, at: 0 })
    }

    #[cfg(feature = "jit")]
    fn jit_ext(i: &Insn) -> ExtJit {
        let (a, b, c) = (i.a() as u8, i.b() as u8, i.c() as u8);
        let one = ExtJit::Call { writes: Some((a, 1)), branch: None };
        match i.opcode() {
            ext::BIN => {
                let op = match op_from(i.aux) {
                    Op::BitAnd => Int64Op::And,
                    Op::BitOr => Int64Op::Or,
                    Op::BitXor => Int64Op::Xor,
                    Op::Shl => Int64Op::Shl,
                    Op::Shr => Int64Op::Shr,
                    _ => return one,
                };
                ExtJit::Int64 { op, dst: a, x: b, y: c }
            }
            ext::CONV if c == 0 => ExtJit::ToNum { dst: a, src: b },
            ext::COERCE if c == T_FLOAT + 1 => ExtJit::ToNum { dst: a, src: a },
            ext::COERCE if c != 0 => ExtJit::Pass { reg: a, tags: 1 << (c - 1), writes: Some((a, 1)) },
            ext::RANGE => ExtJit::Call { writes: Some((a, 3)), branch: None },
            ext::SETRAW | ext::SETRAW_STATIC | ext::ASSERT => ExtJit::Call { writes: None, branch: None },
            ext::AWAIT | ext::CALLABLE | ext::ITER_NEW | ext::ITER_NEXT | ext::TYPE_CODE | ext::TYPE_LABEL | ext::INSTANCEOF | ext::COPYVALUE | ext::PARENT | ext::BIND | ext::JNIL => ExtJit::Deopt,
            _ => one,
        }
    }

    fn ext(&mut self, th: &mut VmThread, cx: ExtCtx<'_, Self>) -> R<ExtFlow<Value>> {
        self.set_th(th);
        let i = cx.insn;
        let base = cx.base;
        let (a, b, c) = (base + i.a(), base + i.b(), base + i.c());
        let aux = || i.aux;
        match i.opcode() {
            ext::COERCE => {
                let t = &cx.proto.data.types[aux() as usize];
                let v = th.slot(a).clone();
                let mode = if i.b() == 1 { ops::Coerce::Literal } else { ops::Coerce::Assign };
                let r = match (&v, t, i.b()) {
                    (Value::Nil, TypeSpec::Array(_) | TypeSpec::Dict(..) | TypeSpec::Builtin(vt::ARRAY) | TypeSpec::Builtin(vt::DICTIONARY), 1) => {
                        Ok(crate::types::default_value(t))
                    }
                    (Value::Nil, TypeSpec::Builtin(id), 1) if !matches!(*id, vt::NIL | vt::OBJECT) => Ok(crate::types::default_value(t)),
                    _ => ops::coerce(self, v.clone(), t, mode),
                };
                match r {
                    Ok(x) => th.set_slot(a, x),
                    Err(e) => {
                        if i.b() == 2 {
                            return Err(err(format!(
                                "Trying to return value of type \"{}\" from a function whose return type is \"{}\".",
                                ops::type_name(&v),
                                t.name()
                            )));
                        }
                        return Err(e);
                    }
                }
            }
            ext::NEWARRAY => {
                let n = aux() as usize;
                let items: Vec<Value> = (0..n).map(|k| th.slot(b + k).clone()).collect();
                th.set_slot(a, ops::new_array(items, None));
            }
            ext::NEWDICT => {
                let n = aux() as usize;
                let d = ops::new_dict(None, None);
                let Value::Dict(g) = &d else { unreachable!() };
                for k in 0..n {
                    let key = th.slot(b + 2 * k).clone();
                    let val = th.slot(b + 2 * k + 1).clone();
                    ops::dict_set(g, key, val);
                }
                th.set_slot(a, d);
            }
            ext::BIN => {
                let op = op_from(aux());
                let (x, y) = (th.slot(b).clone(), th.slot(c).clone());
                let r = ops::binop(self, op, &x, &y)?;
                th.set_slot(a, r);
            }
            ext::UNOP => {
                let x = th.slot(b).clone();
                let r = if i.c() == 0 { ops::pos(&x)? } else { ops::bit_not(&x)? };
                th.set_slot(a, r);
            }
            ext::IS => {
                let t = &cx.proto.data.types[aux() as usize];
                let x = th.slot(b).clone();
                let r = match t {
                    TypeSpec::Object(_) if x.is_nil() => false,
                    TypeSpec::Builtin(vt::OBJECT) => matches!(x, Value::Object(_)),
                    TypeSpec::Array(_) | TypeSpec::Dict(..) => ops::type_matches(self, &x, t),
                    TypeSpec::Builtin(vt::ARRAY) => matches!(x, Value::Array(_)),
                    TypeSpec::Builtin(vt::DICTIONARY) => matches!(x, Value::Dict(_)),
                    _ => ops::type_matches(self, &x, t),
                };
                th.set_slot(a, Value::Bool(r != (i.c() == 1)));
            }
            ext::AS => {
                let t = &cx.proto.data.types[aux() as usize];
                let x = th.slot(b).clone();
                let r = cast(self, x, t)?;
                th.set_slot(a, r);
            }
            ext::SETF => {
                let name = cx.proto.consts[aux() as usize].clone();
                let v = th.slot(b).clone();
                let mut obj = th.slot(a).clone();
                if let Value::Host(g) = &obj {
                    if Gc::strong_count(g) > 2 {
                        obj = crate::bind::host_clone(&obj);
                    }
                }
                set_member(self, &obj, name.as_text().unwrap_or(""), v)?;
                th.set_slot(a, obj);
            }
            ext::SETI => {
                let (k, v) = (th.slot(b).clone(), th.slot(c).clone());
                let mut obj = th.slot(a).clone();
                if let Value::Host(g) = &obj {
                    if Gc::strong_count(g) > 2 {
                        obj = crate::bind::host_clone(&obj);
                    }
                }
                set_index(self, &obj, &k, v)?;
                th.set_slot(a, obj);
            }
            ext::GETRAW => {
                let idx = aux() as usize;
                let v = match th.slot(b) {
                    // SAFETY: as above.
                    Value::Object(g) => unsafe { instance_ref(g) }.and_then(|x| x.fields.get(idx).cloned()).unwrap_or_default(),
                    _ => Value::Nil,
                };
                th.set_slot(a, v);
            }
            ext::SETRAW => {
                let idx = aux() as usize;
                let v = th.slot(a).clone();
                if let Value::Object(g) = th.slot(b).clone() {
                    // SAFETY: as above.
                    let ty = unsafe { instance_ref(&g) }.map(|x| unsafe { class_ref(&x.class) }.fields.get(idx).map(|f| f.ty.clone()).unwrap_or(TypeSpec::Variant));
                    let v = match ty {
                        Some(t) if !t.is_variant() => ops::coerce(self, v, &t, ops::Coerce::Literal)?,
                        _ => v,
                    };
                    set_field(&g, idx, v);
                }
            }
            ext::GETRAW_STATIC => {
                let name = cx.proto.consts[aux() as usize].clone();
                let n = name.as_text().unwrap_or("");
                let v = match th.slot(b) {
                    Value::Class(g) => match ClassObj::static_slot(g, n) {
                        Some((cc, k)) => unsafe { class_ref(&cc) }.statics[k].value.clone(),
                        None => Value::Nil,
                    },
                    _ => Value::Nil,
                };
                th.set_slot(a, v);
            }
            ext::SETRAW_STATIC => {
                let name = cx.proto.consts[aux() as usize].clone();
                let n = name.as_text().unwrap_or("");
                let v = th.slot(a).clone();
                if let Value::Class(g) = th.slot(b).clone() {
                    if let Some((cc, k)) = ClassObj::static_slot(&g, n) {
                        let ty = unsafe { class_ref(&cc) }.statics[k].ty.clone();
                        let v = ops::coerce(self, v, &ty, ops::Coerce::Literal)?;
                        raw_static_set(&cc, k, v);
                    }
                }
            }
            ext::SUPER => {
                let name = cx.proto.consts[aux() as usize].clone();
                let n = name.as_text().unwrap_or("");
                let class = cx.closure.upvals.first().cloned().unwrap_or_default();
                let Value::Class(cg) = class else { return Err(err("super outside a class")) };
                // SAFETY: as above.
                let base = unsafe { class_ref(&cg) }.base.clone();
                let f = match &base {
                    Some(bc) => {
                        let k = unsafe { class_ref(bc) };
                        match k.methods.get(n) {
                            Some(m) if !m.func.is_nil() => m.func.clone(),
                            _ => k.natives.get(n).cloned().unwrap_or_default(),
                        }
                    }
                    None => Value::Nil,
                };
                if f.is_nil() {
                    return Err(err(format!("Function \"{n}()\" not found in the parent class.")));
                }
                th.set_slot(a, f);
            }
            ext::AWAIT => {
                let x = th.slot(b).clone();
                let pending = match &x {
                    Value::Signal(_) => true,
                    Value::Object(_) => match is_state(&x) {
                        Some(s) => match &s.borrow().kind {
                            ObjKind::State(st) if !st.done => true,
                            ObjKind::State(st) => {
                                let r = st.result.clone();
                                th.set_slot(a, r);
                                return Ok(ExtFlow::Next);
                            }
                            _ => false,
                        },
                        None => false,
                    },
                    _ => false,
                };
                if !pending {
                    th.set_slot(a, x);
                    return Ok(ExtFlow::Next);
                }
                if !th.yieldable() {
                    th.set_slot(a, Value::Nil);
                    return Ok(ExtFlow::Next);
                }
                return Ok(ExtFlow::Suspend { s: Suspend::Await(x), dst: i.a() as u8, want: 1 });
            }
            ext::RANGE => {
                let n = i.c();
                let mut v = [0i64; 3];
                for k in 0..n {
                    let x = th.slot(b + k).clone();
                    v[k] = match x {
                        Value::Int(q) => q,
                        Value::Float(f) => f as i64,
                        Value::Bool(q) => q as i64,
                        other => {
                            return Err(err(format!(
                                "Invalid type in function 'range' in base 'GDScript'. Cannot convert argument {} from {} to int.",
                                k + 1,
                                other.variant_name()
                            )))
                        }
                    };
                }
                let (start, end, step) = match n {
                    1 => (0, v[0], 1),
                    2 => (v[0], v[1], 1),
                    _ => (v[0], v[1], v[2]),
                };
                if step == 0 {
                    self.engine_error("Step argument is zero!", None);
                    th.set_slot(a, Value::Int(-1));
                    th.set_slot(a + 1, Value::Int(1));
                    th.set_slot(a + 2, Value::Int(0));
                } else {
                    let limit = if step > 0 { end.saturating_sub(1) } else { end.saturating_add(1) };
                    th.set_slot(a, Value::Int(limit));
                    th.set_slot(a + 1, Value::Int(step));
                    th.set_slot(a + 2, Value::Int(start));
                }
            }
            ext::GETNODE => {
                let path = cx.proto.consts[aux() as usize].clone();
                let selfv = th.slot(base).clone();
                let p = path.as_text().unwrap_or("").to_string();
                let unique = i.c() == 1;
                let r = match self.node_hook.take() {
                    Some(mut h) => {
                        let r = h(self, &selfv, &p, unique);
                        self.node_hook = Some(h);
                        r.map_err(err)?
                    }
                    None => return Err(err(format!("Node not found: \"{}{p}\" (relative to \"{}\").", if unique { "%" } else { "" }, ops::type_name(&selfv)))),
                };
                th.set_slot(a, r);
            }
            ext::MATCH => {
                let (x, p) = (th.slot(b).clone(), th.slot(c).clone());
                th.set_slot(a, Value::Bool(match_lit(&x, &p)));
            }
            ext::MATCH_ARR => {
                let n = aux() as usize;
                let open = i.c() == 1;
                let ok = match th.slot(b) {
                    Value::Array(g) => ops::with_array(g, |x| if open { x.items.len() >= n } else { x.items.len() == n }),
                    _ => false,
                };
                th.set_slot(a, Value::Bool(ok));
            }
            ext::MATCH_DICT => {
                let n = aux() as usize;
                let open = i.c() == 1;
                let ok = match th.slot(b) {
                    Value::Dict(g) => ops::with_dict(g, |x| if open { x.map.len() >= n } else { x.map.len() == n }),
                    _ => false,
                };
                th.set_slot(a, Value::Bool(ok));
            }
            ext::ASSERT => {
                let cond = th.slot(a).clone();
                if !ops::truthy(&cond) {
                    let m = th.slot(b).clone();
                    let msg = if m.is_nil() { "Assertion failed.".to_string() } else { format!("Assertion failed: {}", ops::stringify(self, &m)) };
                    return Err(err(msg));
                }
            }
            ext::LAMBDA => {
                let name = cx.proto.consts[aux() as usize].clone();
                let f = th.slot(a).clone();
                let this = th.slot(base).clone();
                th.set_slot(a, ops::new_callable(CallableObj::Lambda { func: f, this, name: name.as_text().unwrap_or("").into() }));
            }
            ext::MKCALLABLE => {
                let name = cx.proto.consts[aux() as usize].clone();
                let f = th.slot(b).clone();
                let v = crate::builtins::utility_callable(name.as_text().unwrap_or(""), f);
                th.set_slot(a, v);
            }
            ext::CONV => {
                let x = th.slot(b).clone();
                let (r, ty) = if i.c() == 0 { (crate::builtins::to_float(&x), "float") } else { (crate::builtins::to_int(&x), "int") };
                let r = r.ok_or_else(|| err(format!("Invalid call. Nonexistent constructor of \"{ty}\" for the given arguments.")))?;
                th.set_slot(a, r);
            }
            ext::ISREF => {
                let r = matches!(th.slot(b), Value::Object(_) | Value::Array(_) | Value::Dict(_));
                th.set_slot(a, Value::Bool(r));
            }
            ext::ITER_NEW => {
                let x = th.slot(b).clone();
                let [seq, state, flag] = self.iter_start(x)?;
                th.set_slot(a, ops::new_array(vec![seq, state, flag], None));
            }
            ext::ITER_NEXT => {
                let it = th.slot(b).clone();
                let Value::Array(g) = &it else { return Err(err("Unable to iterate on a value that is not an iterator.")) };
                let [seq, mut state, flag]: [Value; 3] = ops::array_items(&it).and_then(|v| v.try_into().ok()).unwrap_or_default();
                match self.iter_step(&seq, &mut state, &flag)? {
                    Some((control, value)) => {
                        ops::with_array_mut(g, |x| {
                            x.items[1] = state;
                            x.items[2] = control;
                        });
                        th.set_slot(a, value);
                        th.set_slot(c, Value::Bool(true));
                    }
                    None => {
                        th.set_slot(a, Value::Nil);
                        th.set_slot(c, Value::Bool(false));
                    }
                }
            }
            ext::TYPE_CODE => {
                let code = type_code(th.slot(b));
                th.set_slot(a, Value::Int(code));
            }
            ext::TYPE_LABEL => {
                let v = th.slot(b).clone();
                let id = |k: usize| match th.slot(b + k) {
                    Value::Int(n) => *n,
                    _ => 0,
                };
                let (key, value, flags) = (id(1), id(2), id(3));
                let spec = |n: i64, class: &Value| match (n, class) {
                    (0, _) => TypeSpec::Variant,
                    (n, Value::Class(g)) if n == vt::OBJECT => TypeSpec::Object(g.clone()),
                    (n, _) => TypeSpec::Builtin(n),
                };
                let class = th.slot(b + 5).clone();
                let r = match &v {
                    Value::Array(_) if flags == 0 && value != 0 => ops::coerce(self, v.clone(), &TypeSpec::Array(Rc::new(spec(value, &class))), ops::Coerce::Literal)?,
                    Value::Dict(_) if flags == 0 && (key != 0 || value != 0) => {
                        ops::coerce(self, v.clone(), &TypeSpec::Dict(Rc::new(spec(key, &Value::Nil)), Rc::new(spec(value, &class))), ops::Coerce::Literal)?
                    }
                    _ => v,
                };
                th.set_slot(a, r);
            }
            ext::INSTANCEOF => {
                let x = th.slot(b).clone();
                let r = match th.slot(c) {
                    Value::Class(g) if !x.is_nil() => {
                        // SAFETY: as above.
                        let k = unsafe { class_ref(g) };
                        if k.host.is_some() || matches!(x, Value::Host(_)) {
                            ops::type_name(&x) == *k.name
                        } else {
                            ops::type_matches(self, &x, &TypeSpec::Object(g.clone()))
                        }
                    }
                    _ => false,
                };
                th.set_slot(a, Value::Bool(r));
            }
            ext::COPYVALUE => {
                let mut x = th.slot(b).clone();
                if let Value::Host(g) = &x {
                    if Gc::strong_count(g) > 2 {
                        x = crate::bind::host_clone(&x);
                    }
                }
                th.set_slot(a, x);
            }
            ext::PARENT => {
                let name = cx.proto.consts[aux() as usize].clone();
                let n = name.as_text().unwrap_or("");
                let Value::Class(cg) = th.slot(c).clone() else { return Err(err("super outside a class")) };
                // SAFETY: as above.
                let base = unsafe { class_ref(&cg) }.base.clone();
                let f = match &base {
                    Some(bc) => {
                        let k = unsafe { class_ref(bc) };
                        match k.methods.get(n) {
                            Some(m) if !m.func.is_nil() => m.func.clone(),
                            _ => k.natives.get(n).cloned().unwrap_or_default(),
                        }
                    }
                    None => Value::Nil,
                };
                if f.is_nil() {
                    return Err(err(format!("Function \"{n}()\" not found in the parent class.")));
                }
                th.set_slot(a, f);
            }
            ext::BIND => {
                let f = th.slot(b).clone();
                let this = th.slot(c).clone();
                let name: String = match &f {
                    Value::Func(g) => match &g.borrow().kind {
                        ObjKind::Closure(x) | ObjKind::CoClosure(x) => x.cl.proto.data.func.rsplit('.').next().unwrap_or("").to_string(),
                        _ => "".into(),
                    },
                    _ => "".into(),
                };
                th.set_slot(a, ops::new_callable(CallableObj::Lambda { func: f, this, name: name.as_str().into() }));
            }
            ext::CALLABLE => {
                let f = th.slot(b).clone();
                let name: String = match &f {
                    Value::Func(g) => match &g.borrow().kind {
                        ObjKind::Native(n) => n.name.to_string(),
                        _ => String::new(),
                    },
                    _ => String::new(),
                };
                th.set_slot(a, crate::builtins::utility_callable(&name, f));
            }
            ext::JNIL => {
                let x = th.slot(a);
                let hit = x.is_nil() || (i.c() == 1 && matches!(x, Value::Str(s) if s.as_str().is_empty()));
                if hit == (i.b() == 1) {
                    return Ok(ExtFlow::Jump(aux() as usize));
                }
            }
            ext::ARGC | ext::ITER_START | ext::ITER_ADVANCE | ext::ITER_GET | ext::UTIL | ext::VMETH => {}
            op => return Err(self.vm_error(VmError::BadOp(op))),
        }
        Ok(ExtFlow::Next)
    }

    // ---- debugger ---------------------------------------------------------------------------------

    fn debug_slot(&mut self) -> Option<&mut lumen_vm::bytecode::debug::DebugSlot<Self>> {
        Some(&mut self.debug)
    }

    fn debug_repr(&mut self, v: &Value) -> String {
        match v {
            Value::Str(s) => format!("\"{}\"", ops::c_escape(s)),
            v => ops::stringify(self, v),
        }
    }

    fn debug_children(&mut self, v: &Value) -> Vec<(String, Value)> {
        match v {
            Value::Array(g) => ops::with_array(g, |a| a.items.iter().enumerate().map(|(i, x)| (i.to_string(), x.clone())).collect()),
            Value::Dict(g) => ops::dict_entries(g).into_iter().map(|(k, x)| (ops::stringify(self, &k), x)).collect(),
            Value::Object(g) => match unsafe { instance_ref(g) } {
                // SAFETY: as above.
                Some(i) => unsafe { class_ref(&i.class) }.fields.iter().zip(&i.fields).map(|(f, x)| (f.name.to_string(), x.clone())).collect(),
                None => Vec::new(),
            },
            _ => Vec::new(),
        }
    }

    // ---- errors -----------------------------------------------------------------------------------

    fn vm_error(&mut self, e: VmError<'_, Value>) -> Value {
        match e {
            VmError::StackOverflow => err("Stack overflow (stack size: 1024). Check for infinite recursion in your script."),
            VmError::NotCallable(v) => err(format!("Attempt to call a value of type '{}'.", ops::type_name(v))),
            VmError::ForLoop(_, v) => err(format!("Unable to iterate on value of type '{}'.", ops::type_name(v))),
            VmError::YieldOutside => err("Cannot await outside a coroutine."),
            VmError::BadOp(op) => err(format!("internal error: bad opcode {op}")),
            VmError::OutOfTicks(message) => err(message),
        }
    }

    fn throw_at(&mut self, exc: &mut Value, at: Site<'_, Self>) {
        if !at.raised {
            return;
        }
        if let Value::Str(s) = exc {
            let path = at.proto.data.path.clone();
            let func = at.proto.data.func.clone();
            let line = at.line();
            let msg = s.as_str().to_string();
            self.script_error(&path, line, &func, &msg);
            // Reported once: the frames it passes through do not report it again.
            *exc = Value::Bool(false);
        }
    }

    #[inline]
    fn catchable(&self, exc: &Value) -> bool {
        !crate::runtime::is_interrupt(exc)
    }

    const SAFEPOINTS: bool = true;

    #[inline]
    fn tick_budget(&self) -> Option<&lumen_common::limits::TickBudget> {
        self.ticks.as_ref()
    }

    fn safepoint(&mut self, _th: &mut VmThread) -> Result<(), Value> {
        self.poll_interrupt()
    }

    fn frame_pool(&mut self) -> Option<&mut lumen_vm::exec::FramePool<Value>> {
        None
    }

    const FRAME_CATCH: bool = true;

    #[inline]
    fn frame_catch(p: &lumen_vm::bytecode::Proto<Self>) -> Option<(usize, u8)> {
        p.data.catch
    }
}

/// `match` literal comparison: same type (String and StringName alike) and equal.
fn match_lit(x: &Value, p: &Value) -> bool {
    let tx = x.type_id();
    let tp = p.type_id();
    let strish = |t| t == vt::STRING || t == vt::STRING_NAME;
    if tx != tp && !(strish(tx) && strish(tp)) {
        return false;
    }
    ops::variant_eq(x, p) || (strish(tx) && x.as_text() == p.as_text())
}

/// `x as T`.
fn cast(rt: &mut Runtime, x: Value, t: &TypeSpec) -> R<Value> {
    match t {
        TypeSpec::Variant => Ok(x),
        TypeSpec::Object(_) => {
            if ops::is_freed(&x) {
                return Err(err("Trying to cast a freed object."));
            }
            match &x {
                Value::Nil => Ok(x),
                Value::Object(_) => Ok(if ops::type_matches(rt, &x, t) { x } else { Value::Nil }),
                _ => Err(err("Invalid cast: can't convert a non-object value to an object type.")),
            }
        }
        TypeSpec::Builtin(id) => {
            if x.type_id() == *id {
                return Ok(x);
            }
            if matches!(x, Value::Object(_)) || x.is_nil() && *id != vt::NIL {
                if x.is_nil() {
                    return Err(err(format!("Invalid cast: could not convert value to '{}'.", t.name())));
                }
                return Err(err(format!("Invalid cast: could not convert value to '{}'.", t.name())));
            }
            if ops::can_convert_strict(x.type_id(), *id) || crate::builtins::can_cast(x.type_id(), *id) {
                return crate::builtins::convert_any(rt, &x, *id);
            }
            Err(err(format!("Invalid cast: could not convert value to '{}'.", t.name())))
        }
        TypeSpec::Enum(_) => match x {
            Value::Int(_) => Ok(x),
            Value::Float(f) => Ok(Value::Int(f as i64)),
            _ => Err(err("Invalid cast: could not convert value to 'int'.")),
        },
        TypeSpec::Array(_) | TypeSpec::Dict(..) => {
            if ops::type_matches(rt, &x, t) {
                return Ok(x);
            }
            match ops::coerce(rt, x.clone(), t, ops::Coerce::Literal) {
                Ok(v) => Ok(v),
                Err(_) => Err(err(format!("Invalid cast: could not convert value to '{}'.", t.name()))),
            }
        }
        _ => Ok(x),
    }
}

/// The `C` operand of a `COERCE` to `t` (see `ext::COERCE`).
pub(crate) fn coerce_hint(t: &TypeSpec) -> u8 {
    match t {
        TypeSpec::Builtin(vt::INT) => T_INT + 1,
        TypeSpec::Builtin(vt::FLOAT) => T_FLOAT + 1,
        TypeSpec::Builtin(vt::BOOL) => T_BOOL + 1,
        _ => 0,
    }
}

/// A bit operation on two ints; `None` for anything else.
#[inline(always)]
fn int_bits(op: Op, x: &Value, y: &Value) -> Option<Value> {
    let (Value::Int(x), Value::Int(y)) = (x, y) else { return None };
    let (x, y) = (*x, *y);
    Some(Value::Int(match op {
        Op::BitAnd => x & y,
        Op::BitOr => x | y,
        Op::BitXor => x ^ y,
        Op::Shl if (0..64).contains(&y) => x << y,
        Op::Shr if (0..64).contains(&y) => x >> y,
        _ => return None,
    }))
}

/// `ext::CONV` of a number.
#[inline(always)]
fn conv(x: &Value, to: usize) -> Option<Value> {
    Some(match (x, to) {
        (Value::Int(x), 0) => Value::Float(*x as f64),
        (Value::Float(x), 0) => Value::Float(*x),
        (Value::Int(x), 1) => Value::Int(*x),
        _ => return None,
    })
}

pub(crate) fn op_from(n: u32) -> Op {
    match n {
        0 => Op::Add,
        1 => Op::Sub,
        2 => Op::Mul,
        3 => Op::Div,
        4 => Op::Mod,
        5 => Op::Pow,
        6 => Op::Shl,
        7 => Op::Shr,
        8 => Op::BitAnd,
        9 => Op::BitOr,
        10 => Op::BitXor,
        11 => Op::Eq,
        12 => Op::Ne,
        13 => Op::Lt,
        14 => Op::Le,
        15 => Op::Gt,
        16 => Op::Ge,
        _ => Op::In,
    }
}

#[allow(dead_code)]
fn unused(_: &Instance, _: Rc<str>) {}

/// The code `abi::TypeCode` gives a value: its kind, as the shared frontend tests it.
fn type_code(v: &Value) -> i64 {
    use lumen_vm::aot_abi::dynamic as abi;
    let kind = |k: u8| 16 + i64::from(k);
    match v {
        Value::Nil => 0,
        Value::Bool(_) => 3,
        Value::Int(_) => 4,
        Value::Float(_) => 5,
        Value::Str(_) | Value::NodePath(_) => kind(abi::ON_TEXT),
        Value::StrName(_) => abi::SYMBOL_CODE,
        Value::Array(_) => kind(abi::ON_LIST),
        Value::Dict(_) => kind(abi::ON_MAP),
        Value::Func(_) | Value::Callable(_) => kind(abi::ON_FUNCTION),
        Value::Object(_) | Value::Host(_) | Value::Class(_) | Value::Signal(_) => kind(abi::ON_OBJECT),
        _ => -1,
    }
}

/// The stored value of field or static `name`, past its getter.
fn raw_get(obj: &Value, name: &str) -> Value {
    match obj {
        // SAFETY: as above.
        Value::Object(g) => unsafe { instance_ref(g) }
            .and_then(|i| unsafe { class_ref(&i.class) }.field_map.get(name).and_then(|&k| i.fields.get(k as usize).cloned()))
            .unwrap_or_default(),
        Value::Class(g) => match ClassObj::static_slot(g, name) {
            Some((cc, k)) => unsafe { class_ref(&cc) }.statics[k].value.clone(),
            None => Value::Nil,
        },
        _ => Value::Nil,
    }
}

/// Store field or static `name` past its setter.
fn raw_set(rt: &mut Runtime, obj: &Value, name: &str, val: Value) -> R<()> {
    match obj {
        Value::Object(g) => {
            // SAFETY: as above.
            let Some(i) = (unsafe { instance_ref(g) }) else { return Ok(()) };
            let k = unsafe { class_ref(&i.class) };
            if let Some(&idx) = k.field_map.get(name) {
                let ty = k.fields[idx as usize].ty.clone();
                let v = if ty.is_variant() { val } else { ops::coerce(rt, val, &ty, ops::Coerce::Literal)? };
                set_field(g, idx as usize, v);
            }
        }
        Value::Class(g) => {
            if let Some((cc, k)) = ClassObj::static_slot(g, name) {
                let ty = unsafe { class_ref(&cc) }.statics[k].ty.clone();
                let v = ops::coerce(rt, val, &ty, ops::Coerce::Literal)?;
                raw_static_set(&cc, k, v);
            }
        }
        _ => {}
    }
    Ok(())
}

impl Runtime {
    /// A class a script names without declaring it: an engine or host class, a value type under the
    /// name the shared frontend gives its constructor, or a script with a `class_name`.
    fn global_class(&mut self, name: &str) -> Option<Value> {
        let plain = ["@t.", "@v.", "@n."].iter().find_map(|p| name.strip_prefix(p)).unwrap_or(name);
        if let Some(c) = self.class(plain) {
            return Some(Value::Class(c));
        }
        let path = self.global_scripts.get(plain).cloned()?;
        if let Some(c) = self.loading_classes.get(&path) {
            return Some(Value::Class(c.clone()));
        }
        crate::compile::load_script(self, &path).ok()
    }
}
