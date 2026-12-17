//! Reflection uses object[] at its boundary. The guest ABI takes scalar
//! arguments directly and struct and byref arguments by address. Keep every
//! address backed by a live, counted object until return values and ref/out
//! arguments have been copied back, including across nested managed calls.

use super::*;
use super::super::reflection::arg_exception;
use crate::corelib::mem;
use crate::types::Prim;
use crate::valuetypes::copy_value;
use std::rc::Rc;

pub(super) const DO_NOT_WRAP_EXCEPTIONS: i32 = 0x0200_0000;

fn unsupported(rt: &mut CilCtx) -> Value {
    exception(rt, "System.NotSupportedException", "This signature cannot be invoked through reflection.")
}

fn mismatch(rt: &mut CilCtx) -> Value {
    arg_exception(rt, "The argument does not match the declared parameter type.")
}

fn body(rt: &mut CilCtx, value: &Value) -> R<usize> {
    match obj_of(value) {
        Some(o) => Ok(o.body() as usize),
        None => rt.null_ref(),
    }
}

/// The default binder widens primitive arguments but never narrows them or
/// reinterprets equal-size signed and unsigned integers. An enum uses its
/// storage type for this conversion.
pub(super) fn widens(from: Prim, to: Prim) -> bool {
    use Prim::*;
    from == to || match from {
        Char | U2 => matches!(to, Char | U2 | U4 | I4 | U8 | I8 | R4 | R8),
        I1 => matches!(to, I2 | I4 | I8 | R4 | R8),
        U1 => matches!(to, Char | U2 | I2 | U4 | I4 | U8 | I8 | R4 | R8),
        I2 => matches!(to, I4 | I8 | R4 | R8),
        I4 => matches!(to, I8 | R4 | R8),
        U4 => matches!(to, U8 | I8 | R4 | R8),
        I8 | U8 => matches!(to, R4 | R8),
        R4 => to == R8,
        _ => false,
    }
}

fn scalar(rt: &mut CilCtx, v: &Value, t: TypeId, to: Prim) -> R<Value> {
    use Prim::*;
    if v.is_null() {
        return Ok(rt.ts.default_of_type(t));
    }
    let Some(actual) = rt.type_of_value(v) else { return Err(mismatch(rt)) };
    if actual == t {
        return rt.unbox_value(v, t);
    }
    let Some(from) = rt.ts.prim_of_type(actual) else { return Err(mismatch(rt)) };
    if from == to {
        return rt.unbox_value(v, actual);
    }
    if !widens(from, to) {
        return Err(mismatch(rt));
    }
    let raw = rt.unbox_value(v, actual)?;
    if let Some(f) = raw.as_float() {
        return Ok(Value::R8(f));
    }
    let Some(n) = raw.as_integer() else { return Err(mismatch(rt)) };
    let n = if from == U4 { n as u32 as i64 } else { n };
    Ok(match to {
        R4 => Value::r4(if from == U8 { n as u64 as f32 } else { n as f32 }),
        R8 => Value::R8(if from == U8 { n as u64 as f64 } else { n as f64 }),
        I8 | U8 => Value::I8(n),
        _ => Value::i4(n as i32),
    })
}

/// Null denotes a zeroed value. The boxed representation of Nullable<T>
/// contains only T, so build a proper Nullable<T> before passing its address.
fn value_storage(rt: &mut CilCtx, arg: &Value, t: TypeId) -> R<Value> {
    if arg.is_null() {
        return rt.new_object(t);
    }
    if rt.type_of_value(arg) == Some(t) {
        return rt.clone_object(arg);
    }
    if !rt.ts.is_nullable(t) {
        return Err(mismatch(rt));
    }
    let holder = rt.new_object(t)?;
    let Some((has, field, inner)) = rt.nullable_parts(t)? else { return Err(mismatch(rt)) };
    if rt.type_of_value(arg) != Some(inner) {
        return Err(mismatch(rt));
    }
    let dst = body(rt, &holder)?;
    let src = body(rt, arg)?;
    let d = rt.ts.ty(inner);
    // SAFETY: the two boxes have the exact Nullable<T> and T layouts.
    unsafe {
        mem::write::<u8>(dst + has, 1);
        copy_value(dst + field, src, d.obj.size.get() as usize, d.mt.ref_offsets());
    }
    Ok(holder)
}

/// Pointer values in object[] are either IntPtr boxes or typed
/// System.Reflection.Pointer objects. The pointer itself is never a GC root.
fn pointer_argument(rt: &mut CilCtx, arg: &Value, t: TypeId) -> R<Value> {
    if arg.is_null() {
        return Ok(Value::Ptr(0));
    }
    let Some(actual) = rt.type_of_value(arg) else { return Err(mismatch(rt)) };
    let native = rt.ts.prim_type(Prim::IntPtr);
    if actual == rt.lift(native)? {
        let value = rt.unbox_value(arg, actual)?;
        return crate::valuetypes::address(&value).map(Value::Ptr).ok_or_else(|| mismatch(rt));
    }
    let pointer = rt.ts.known_type("System.Reflection.Pointer");
    if actual != rt.lift(pointer)? {
        return Err(mismatch(rt));
    }
    let Value::Obj(g) = arg else { return Err(mismatch(rt)) };
    let declared = read_field(g, field_aux(rt, actual, "_ptrType")?);
    let Some(source) = rt.type_of_type_object(&declared) else { return Err(mismatch(rt)) };
    if source != t {
        let void = rt.ts.known_type("System.Void");
        let void = rt.lift(void)?;
        if rt.ts.ty(t).element != Some(void) {
            return Err(mismatch(rt));
        }
    }
    Ok(read_field(g, field_aux(rt, actual, "_ptr")?))
}

fn box_pointer(rt: &mut CilCtx, t: TypeId, value: &Value) -> R<Value> {
    let Some(address) = crate::valuetypes::address(value) else { return rt.bad_program("expected a pointer result") };
    if matches!(rt.ts.ty(t).kind, TypeKind::FunctionPointer(_)) {
        // Unlike a data pointer, reflection exposes a function pointer
        // through a boxed native integer, even when its value is zero.
        let native = rt.ts.prim_type(Prim::IntPtr);
        let native = rt.lift(native)?;
        return rt.box_value(native, &Value::NInt(address as i64));
    }
    let pointer = rt.ts.known_type("System.Reflection.Pointer");
    let pointer = rt.lift(pointer)?;
    let obj = rt.new_object(pointer)?;
    let declared = rt.type_object(t)?;
    set_named(rt, &obj, pointer, "_ptr", Value::Ptr(address))?;
    set_named(rt, &obj, pointer, "_ptrType", declared)?;
    Ok(obj)
}

/// Only a custom binder can extend the default primitive and reference
/// conversions. Its ChangeType callback runs before invoking the target
/// and exceptions from the binder propagate directly to the caller.
pub(in crate::corelib::natives) struct Binding {
    flags: i32,
    binder: Value,
    culture: Value,
}

pub(super) fn custom_binder(rt: &CilCtx, binder: &Value) -> bool {
    !binder.is_null() && !rt.type_of_value(binder).is_some_and(|ty| rt.ts.ty(ty).name.as_ref() == "System.DefaultBinder")
}

impl Binding {
    pub(in crate::corelib::natives) const DEFAULT: Self = Self { flags: 0, binder: Value::Null, culture: Value::Null };

    pub(in crate::corelib::natives) fn new(flags: i32, binder: Value, culture: Value) -> Self {
        Self { flags, binder, culture }
    }

    /// The second result is a replacement for a by-value object[] slot.
    /// A ref/out slot is always copied back from its mutable holder instead.
    pub(in crate::corelib::natives) fn bind(
        &self, rt: &mut CilCtx, arg: &mut Value, t: TypeId, byref: bool,
    ) -> R<(Value, Option<Value>)> {
        match argument(rt, arg, t, byref) {
            Ok(raw) => return Ok((raw, None)),
            Err(e) if self.flags & EXACT_BINDING == 0
                && custom_binder(rt, &self.binder)
                && rt.type_of_value(&e).is_some_and(|ty| rt.ts.ty(ty).name.as_ref() == "System.ArgumentException") => {}
            Err(e) => return Err(e),
        }
        let target = if byref {
            let r = rt.ts.derived_type(TypeKind::ByRef, t);
            rt.lift(r)?
        } else {
            t
        };
        let ty = rt.type_object(target)?;
        let change = rt.corelib_method("System.Reflection.Binder", "ChangeType", 3)?;
        *arg = rt.call_virtual(&self.binder, change, &[arg.clone(), ty, self.culture.clone()])?;
        let replace = (!byref && rt.is_instance(arg, t)).then(|| arg.clone());
        argument(rt, arg, t, byref).map(|raw| (raw, replace))
    }
}

fn argument(rt: &mut CilCtx, arg: &mut Value, t: TypeId, byref: bool) -> R<Value> {
    if rt.ts.ty(t).kind.is_pointer() {
        // The default binder only converts Pointer/IntPtr for by-value
        // parameters. A ref T* requires an exact box of T*, which neither
        // object supplies. A null has no raw data for the byref invoker.
        // Fail before dispatch, without treating a GC slot as pointer storage.
        if byref {
            return if arg.is_null() { rt.null_ref() } else { Err(mismatch(rt)) };
        }
        return pointer_argument(rt, arg, t);
    }
    if !rt.ts.is_value_type(t) {
        if !arg.is_null() && rt.type_of_value(arg) != Some(t) && !rt.is_instance(arg, t) {
            return Err(mismatch(rt));
        }
        if !byref {
            return Ok(arg.clone());
        }
        let (holder, address) = rt.reference_slot(arg)?;
        *arg = holder;
        return Ok(Value::Ptr(address));
    } else {
        if !byref {
            if let Some(p) = rt.ts.prim_of_type(t) {
                return scalar(rt, arg, t, p);
            }
        }
        *arg = value_storage(rt, arg, t)?;
    }
    Ok(Value::Ptr(body(rt, arg)?))
}

/// A by-value struct result owns the references retained by RETV. A ref
/// return, a ref/out parameter, or RuntimeType.Box borrows the source.
pub(in crate::corelib::natives) fn box_data(rt: &mut CilCtx, mut t: TypeId, mut src: usize, take: bool) -> R<Value> {
    if src == 0 {
        return rt.null_ref();
    }
    let layout = rt.ts.ensure_layout(t);
    rt.lift(layout)?;
    if let Some((has, field, inner)) = rt.nullable_parts(t)? {
        // SAFETY: src points at a Nullable<T> of the checked layout.
        if unsafe { mem::read::<u8>(src + has) } == 0 {
            return Ok(Value::Null);
        }
        src += field;
        t = inner;
    }
    let boxed = rt.new_object(t)?;
    let dst = body(rt, &boxed)?;
    // SAFETY: both locations hold the same value type. Only a managed
    // by-value return may transfer ownership out of the return buffer.
    unsafe {
        if take {
            rt.take_struct_result(t, dst, src);
        } else {
            let d = rt.ts.ty(t);
            copy_value(dst, src, d.obj.size.get() as usize, d.mt.ref_offsets());
        }
    }
    Ok(boxed)
}

pub(in crate::corelib::natives) fn returned(rt: &mut CilCtx, v: Value, t: TypeId, byref: bool) -> R<Value> {
    if byref {
        let Some(p) = crate::valuetypes::address(&v).filter(|&p| p != 0) else { return rt.null_ref() };
        if rt.ts.ty(t).kind.is_pointer() {
            // SAFETY: p is the non-null location returned by a ref T* method.
            let raw = unsafe { mem::load(p, Store::Ptr) };
            return box_pointer(rt, t, &raw);
        }
        if !rt.ts.is_value_type(t) {
            // SAFETY: p is a managed reference slot of the declared return type.
            return Ok(unsafe { mem::load(p, Store::Ref) });
        }
        return box_data(rt, t, p, false);
    }
    if rt.ts.ty(t).kind.is_pointer() {
        return box_pointer(rt, t, &v);
    }
    if !rt.ts.is_value_type(t) {
        return Ok(v);
    }
    if rt.ts.prim_of_type(t).is_some() {
        return rt.box_value(t, &v);
    }
    let Value::Ptr(src) = v else { return rt.bad_program("expected a struct result") };
    box_data(rt, t, src, true)
}

enum CopyBack {
    ByRef(TypeId, usize),
    Converted(Value),
}

fn copy_back(rt: &mut CilCtx, args: &Value, holders: &[Value], refs: Vec<(usize, CopyBack)>) -> R<()> {
    let Some(o) = obj_of(args) else { return Ok(()) };
    for (i, update) in refs {
        let value = match update {
            CopyBack::Converted(v) => v,
            CopyBack::ByRef(elem, slot) => {
                let holder = &holders[slot];
                if !rt.ts.is_value_type(elem) {
                    let src = body(rt, holder)?;
                    // SAFETY: a byref reference uses a rooted one-element object[].
                    unsafe { mem::load(src, Store::Ref) }
                } else if rt.ts.is_nullable(elem) {
                    let src = body(rt, holder)?;
                    box_data(rt, elem, src, false)?
                } else {
                    holder.clone()
                }
            }
        };
        rt.check_array_store(o, &value)?;
        // SAFETY: i was taken from the checked parameter array.
        unsafe { store_ref_elem(o, i, &value) };
    }
    Ok(())
}

fn underlying(rt: &mut CilCtx, t: TypeId) -> R<(TypeId, bool)> {
    let byref = rt.ts.ty(t).kind == TypeKind::ByRef;
    let e = if byref {
        let Some(e) = rt.ts.ty(t).element else { return rt.bad_program("missing byref element type") };
        e
    } else {
        t
    };
    if rt.ts.ty(e).kind == TypeKind::ByRef || rt.ts.is_byref_like(e) {
        return Err(unsupported(rt));
    }
    Ok((e, byref))
}

/// A MethodId denotes an immutable signature including any generic
/// substitutions. Repeated Invoke calls need only check the actual values.
pub(in crate::corelib::natives) struct Plan {
    args: Vec<(TypeId, bool)>,
    result: Option<(TypeId, bool)>,
}

fn plan(rt: &mut CilCtx, m: MethodId) -> R<Rc<Plan>> {
    if let Some(plan) = rt.assemblies.invocation_plans.get(&m) {
        return Ok(plan.clone());
    }
    if generic::open(rt, m) {
        return Err(exception(rt, "System.InvalidOperationException", "Cannot invoke a method with unbound generic parameters."));
    }
    let (ptypes, ret) = signature(rt, m)?;
    let args = ptypes.into_iter().map(|t| underlying(rt, t)).collect::<R<Vec<_>>>()?;
    let result = if rt.ts.method(m).sig().returns_value() { Some(underlying(rt, ret)?) } else { None };
    let plan = Rc::new(Plan { args, result });
    rt.assemblies.invocation_plans.insert(m, plan.clone());
    Ok(plan)
}

pub(super) fn invoke_method(rt: &mut CilCtx, m: MethodId, receiver: &Value, args: &Value, binding: Binding) -> R<Value> {
    let plan = plan(rt, m)?;
    let mut argv = Vec::with_capacity(plan.args.len() + 1);
    let mut dispatch = None;
    let delegate = rt.ts.method(m).name == "Invoke" && rt.is_delegate_type(rt.ts.method(m).owner);
    if !rt.ts.method(m).is_static() {
        let Some(ty) = rt.type_of_value(receiver) else {
            return Err(exception(rt, "System.Reflection.TargetException", "Non-static method requires a target."));
        };
        let owner = rt.ts.method(m).owner;
        if !rt.ts.is_assignable(ty, owner) {
            return Err(exception(rt, "System.Reflection.TargetException", "Object does not match target type."));
        }
        if !delegate {
            if rt.ts.method(m).is_virtual() {
                dispatch = Some(ty);
            }
            argv.push(if dispatch.is_none() && rt.ts.is_value_type(owner) {
                Value::Ptr(body(rt, receiver)?)
            } else {
                receiver.clone()
            });
        }
    }

    let array = obj_of(args);
    if array.map_or(0, |o| o.len()) != plan.args.len() {
        return Err(exception(rt, "System.Reflection.TargetParameterCountException", "Parameter count mismatch."));
    }
    let mut holders = Vec::new();
    let mut refs = Vec::new();
    if let Some(o) = array {
        for (i, &(elem, byref)) in plan.args.iter().enumerate() {
            // SAFETY: args is an object[] of the checked length.
            let mut arg = unsafe { load_elem(o, Store::Ref, i) };
            let (value, replace) = binding.bind(rt, &mut arg, elem, byref)?;
            if byref {
                refs.push((i, CopyBack::ByRef(elem, holders.len())));
            } else if let Some(v) = replace {
                refs.push((i, CopyBack::Converted(v)));
            }
            if byref || matches!(value, Value::Ptr(_)) {
                holders.push(arg);
            }
            argv.push(value);
        }
    }
    // Validate the target and bind arguments before entering dispatch.
    // Failure to select a default implementation is an invocation failure
    // and obeys the same wrapping rule as a throw from the method itself.
    let wrap = binding.flags & DO_NOT_WRAP_EXCEPTIONS == 0;
    let target = if let Some(ty) = dispatch {
        let resolved = rt.resolve_virtual_call(ty, m);
        let (target, unbox) = invocation_result(rt, resolved, wrap)?;
        if unbox {
            argv[0] = Value::Ptr(body(rt, receiver)?);
        }
        target
    } else {
        m
    };
    // Calling the delegate object preserves multicast, closed static and
    // open instance dispatch, all with the delegate's Invoke signature.
    let f = if delegate { receiver.clone() } else { rt.method_value(target) };
    let call = rt.call_func(f, &argv);
    let r = invocation_result(rt, call, wrap)?;
    let result = match plan.result {
        Some((ret, byref)) => returned(rt, r, ret, byref)?,
        None => Value::Null,
    };
    copy_back(rt, args, &holders, refs)?;
    Ok(result)
}
