//! Delegate binding by MethodInfo. Open and closed bindings have different
//! argument lists even when the supplied first argument is null.
use super::*;

pub(super) fn invoke_slot(rt: &mut CilCtx, ty: TypeId) -> R<MethodId> {
    if rt.is_delegate_type(ty) && !open_type(rt, ty) {
        if let Some(m) = rt.ts.ty(ty).methods.iter().copied().find(|&m| rt.ts.method(m).name == "Invoke") {
            return Ok(m);
        }
    }
    Err(exception(rt, "System.ArgumentException", "A closed delegate type is required."))
}

fn accepts(rt: &mut CilCtx, from: TypeId, to: TypeId) -> bool {
    if from == to {
        return true;
    }
    // Reference variance does not insert a boxing conversion or let two
    // different managed pointer types alias the same writable value.
    rt.ts.is_ref_type(from) && rt.ts.is_ref_type(to) && rt.ts.is_assignable(from, to)
}

fn mismatch(rt: &mut CilCtx, required: bool) -> R<Value> {
    if required {
        Err(exception(rt, "System.ArgumentException", "Cannot bind the method to this delegate signature."))
    } else {
        Ok(Value::Null)
    }
}

pub(super) fn create(rt: &mut CilCtx, ty: &Value, first: Option<Value>, method: &Value, required: bool) -> R<Value> {
    let Some(dt) = rt.type_of_type_object(ty) else { return rt.null_ref() };
    let slot = invoke_slot(rt, dt)?;
    let m = method_of(rt, method)?;
    if generic::open(rt, m) || rt.ts.method(m).sig().vararg {
        return mismatch(rt, required);
    }
    let (args, ret) = signature(rt, slot)?;
    let (mut params, result) = signature(rt, m)?;
    if !accepts(rt, result, ret) {
        return mismatch(rt, required);
    }
    let instance = !rt.ts.method(m).is_static();
    let owner = rt.ts.method(m).owner;
    let arity = params.len() + usize::from(instance);
    let open = arity == args.len();
    let mut target = m;
    let receiver = match first {
        None if !open => return mismatch(rt, required),
        other => other.unwrap_or(Value::Null),
    };
    if open {
        if !receiver.is_null() {
            return mismatch(rt, required);
        }
        if instance {
            let this = if rt.ts.is_value_type(owner) {
                let t = rt.ts.derived_type(TypeKind::ByRef, owner);
                rt.lift(t)?
            } else {
                owner
            };
            params.insert(0, this);
        }
    } else {
        if arity != args.len() + 1 {
            return mismatch(rt, required);
        }
        let expected = if instance { owner } else { params.remove(0) };
        if (rt.ts.is_value_type(expected) && (!instance || receiver.is_null()))
            || rt.ts.ty(expected).kind.is_address()
        {
            return mismatch(rt, required);
        }
        if let Some(actual) = rt.type_of_value(&receiver) {
            if !rt.ts.is_assignable(actual, expected) {
                return mismatch(rt, required);
            }
            if instance && rt.ts.method(m).is_virtual() {
                target = rt.resolve_virtual_call(actual, m)?.0;
            }
        }
    }
    for (from, to) in args.into_iter().zip(params) {
        if !accepts(rt, from, to) {
            return mismatch(rt, required);
        }
    }
    crate::delegates::bind_delegate(rt, dt, receiver, crate::delegates::FnPtr::Method(target), open)
}
