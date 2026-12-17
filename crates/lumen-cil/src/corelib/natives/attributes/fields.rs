//! Reflection borrows the same storage as ldfld and ldsflda. The default
//! binder, pointer wrappers, nullable boxing and ref ownership are shared
//! with MethodInfo.Invoke.

use super::{field_type, field_view, CilCtx, FieldId, R, Value};
use super::super::methodinfo::{invocation_result, invoke};
pub(super) use invoke::Binding;
use super::super::reflection::{arg_exception, contains_generic_parameters, exception, run_class_init};
use crate::corelib::mem;
use crate::metadata::assembly::FieldConstant;
use crate::objects::obj_of;
use crate::types::{InitState, Prim, Store, TypeId, TypeKind};

pub(super) enum Target {
    Object(Value),
    Direct(Value),
}

pub(super) fn constant(rt: &mut CilCtx, f: FieldId, raw: bool) -> R<Value> {
    let fd = rt.ts.field(f);
    if !fd.is_literal() {
        return Err(exception(rt, "System.InvalidOperationException", "Field does not have a default value."));
    }
    let Some(c) = rt.ts.universe.get(fd.asm).constant_value(fd.rid) else {
        return Err(exception(rt, "System.NotSupportedException", "Unsupported field constant."));
    };
    let mut t = field_type(rt, f)?;
    let value = match c {
        FieldConstant::Null => return Ok(Value::Null),
        FieldConstant::Text(text) => return rt.new_string_u16(&text),
        FieldConstant::Single(v) => Value::r4(v),
        FieldConstant::Double(v) => Value::R8(v),
        FieldConstant::Integer(bits) => {
            let Some(p) = rt.ts.prim_of_type(t) else { return rt.bad_program("invalid integer constant type") };
            if raw && rt.ts.ty(t).kind == TypeKind::Enum {
                let r = rt.ts.prim_type(p);
                t = rt.lift(r)?;
            }
            if matches!(p, Prim::I8 | Prim::U8) { Value::I8(bits as i64) } else { Value::i4(bits as i32) }
        }
    };
    rt.box_value(t, &value)
}

fn readonly(rt: &mut CilCtx) -> Value {
    exception(rt, "System.FieldAccessException", "Cannot set a constant or initialized static readonly field.")
}

fn resolve(rt: &mut CilCtx, owner: TypeId, f: FieldId, ordinary: bool) -> R<(TypeId, Store)> {
    if contains_generic_parameters(rt, owner) {
        return Err(exception(rt, "System.InvalidOperationException", "Late bound access requires a closed type."));
    }
    if ordinary && rt.ts.is_nullable(owner) {
        return Err(exception(rt, "System.FieldAccessException", "Nullable values have no boxed field receiver."));
    }
    let t = field_type(rt, f)?;
    if rt.ts.ty(t).kind == TypeKind::ByRef || rt.ts.is_byref_like(t) {
        return Err(exception(rt, "System.NotSupportedException", "This field cannot be boxed."));
    }
    let layout = rt.ts.ensure_layout(owner);
    rt.lift(layout)?;
    let storage = rt.ts.store_of_type(t);
    Ok((t, rt.lift(storage)?))
}

pub(super) fn access(rt: &mut CilCtx, this: &Value, mut target: Target, mut input: Option<(Value, Binding)>) -> R<Value> {
    let view = field_view(rt, this)?;
    let f = view.key.0;
    let fd = rt.ts.field(f);
    if fd.is_literal() {
        return if input.is_some() { Err(readonly(rt)) } else { constant(rt, f, false) };
    }
    let (owner, is_static, init_only) = (fd.owner, fd.is_static(), fd.is_init_only());
    let ordinary = matches!(&target, Target::Object(_));
    let accessor = view.accessor.filter(|_| ordinary);
    let (t, storage) = match accessor {
        Some(plan) => plan,
        None => resolve(rt, owner, f, ordinary)?,
    };

    // A reference-type __makeref points at a reference slot, while a value
    // type points at the struct itself. Keep a strong reference to any
    // dereferenced receiver until the field operation is finished.
    let mut unboxed = None;
    if let Target::Direct(tr) = &target {
        let (data, handle) = rt.typed_reference(tr)?;
        let Some(actual) = rt.typed_reference_type(handle)?.filter(|_| data != 0) else {
            return Err(arg_exception(rt, "TypedReference is null."));
        };
        if !is_static {
            if rt.ts.is_value_type(actual) {
                if actual != owner {
                    return Err(arg_exception(rt, "TypedReference has the wrong declaring type."));
                }
                if input.as_ref().is_some_and(|(v, _)| v.is_null()) && rt.ts.is_value_type(t) && !rt.ts.is_nullable(t) {
                    return Err(exception(rt, "System.ArgumentNullException", "Value cannot be null. (Parameter 'value')"));
                }
                unboxed = Some(data);
            } else if rt.ts.ty(actual).kind.is_address() {
                return Err(arg_exception(rt, "A pointer is not a field receiver."));
            } else {
                // SAFETY: mkrefany provides a pinned managed reference slot.
                target = Target::Object(unsafe { mem::load(data, Store::Ref) });
            }
        }
    }
    let instance = if is_static {
        None
    } else {
        let base = match &target {
            Target::Direct(_) => unboxed.expect("a checked typed reference"),
            Target::Object(obj) => {
                if obj.is_null() {
                    return Err(exception(rt, "System.Reflection.TargetException", "Non-static field requires a target."));
                }
                let Some(actual) = rt.type_of_value(obj) else { return Err(arg_exception(rt, "Invalid target.")) };
                if actual != owner && (rt.ts.is_value_type(owner) || !rt.ts.is_assignable(actual, owner)) {
                    return Err(arg_exception(rt, "Object does not match the declaring type."));
                }
                obj_of(obj).expect("a managed receiver").body() as usize
            }
        };
        Some(base + rt.ts.field(f).offset as usize)
    };

    if accessor.is_some() && is_static && init_only && input.is_some() {
        return Err(readonly(rt));
    }
    // The binder may call managed code. Keep the receiver and any converted
    // value rooted, and acquire a static address only after the callbacks.
    let converted = match input.as_mut() {
        Some((arg, binding)) => Some(binding.bind(rt, arg, t, false)?.0),
        None => None,
    };
    if unboxed.is_none() && accessor.is_none() {
        let init = run_class_init(rt, owner);
        invocation_result(rt, init, true)?;
    }
    let address = if let Some(address) = instance {
        address
    } else {
        // A recursive access from inside the .cctor sees Running.
        // An access which itself triggers the .cctor sees Done.
        if converted.is_some() && init_only && rt.ts.ty(owner).init.get() != InitState::Running {
            return Err(readonly(rt));
        }
        rt.static_address(f)?
    };
    // CoreCLR's initialized IntPtr accessor copies data from a boxed
    // word. Function pointers are not value types, so a null input does
    // not produce a default box. The initial slow setter accepts null.
    if accessor.is_some()
        && matches!(rt.ts.ty(t).kind, TypeKind::FunctionPointer(_))
        && input.as_ref().is_some_and(|(arg, _)| arg.is_null())
    {
        return rt.null_ref();
    }
    let result = if let Some(value) = converted {
        store(rt, address, t, storage, value)?;
        Value::Null
    } else {
        invoke::returned(rt, Value::Ptr(address), t, true)?
    };
    if ordinary
        && accessor.is_none()
        && rt.ts.ty(owner).init.get() == InitState::Done
        && rt.ts.field(f).flags & 0x0100 == 0 // HasFieldRVA
        && !(is_static && rt.ts.field_has_attribute(f, "System.ThreadStaticAttribute"))
        && !super::super::assembly::collectible_type(rt, owner)
    {
        if let Some(view) = rt.objs.field_info_ids.get_mut(&this.identity()) {
            view.accessor = Some((t, storage));
        }
    }
    Ok(result)
}

fn store(rt: &mut CilCtx, address: usize, t: TypeId, storage: Store, value: Value) -> R<()> {
    if storage == Store::Struct {
        let Value::Ptr(src) = value else { return rt.bad_program("expected a struct field value") };
        let d = rt.ts.ty(t);
        // SAFETY: source and destination have the same closed layout. The
        // binder's holder remains rooted, including any Nullable<T> payload.
        unsafe { crate::valuetypes::copy_value(address, src, d.obj.size.get() as usize, d.mt.ref_offsets()) };
    } else {
        // SAFETY: the qualified receiver and field type were checked above.
        // Store::Ref retains the new object before releasing the old one.
        unsafe { mem::store(address, storage, &value) };
    }
    Ok(())
}
