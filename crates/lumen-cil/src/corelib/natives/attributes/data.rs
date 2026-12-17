//! Build the metadata-only view without invoking an attribute constructor
//! or setter. Use CoreLib's own argument structs and readonly collection API.
use super::super::{assembly, methodinfo};
use super::decode::{self, Argument, Body};
use super::{query::known, CilCtx, R, TypeId, Value};
use crate::metadata::AsmId;
use crate::objects::obj_of;
use crate::types::MethodId;

pub(super) fn read_only(rt: &mut CilCtx, elem: TypeId, array: Value) -> R<Value> {
    let def = rt.corelib_method("System.Array", "AsReadOnly", 1)?;
    let m = rt.ts.instantiate_method(def, &[elem]);
    let m = rt.lift(m)?;
    let f = rt.method_value(m);
    rt.call_func(f, &[array])
}

fn constructor(rt: &mut CilCtx, t: TypeId, params: [TypeId; 2]) -> R<Value> {
    for m in rt.ts.ty(t).methods.clone() {
        if rt.ts.method(m).is_ctor() && rt.ts.sig_types(m, &[]).is_some_and(|(p, _)| p == params) {
            return Ok(rt.method_value(m));
        }
    }
    rt.bad_program("missing CoreLib custom attribute argument constructor")
}

/// Callers keep the array rooted during the constructor that borrows this
/// element. Both the receiver and any value-type arguments are passed by
/// address according to the CIL interpreter's struct convention.
fn element(rt: &mut CilCtx, array: &Value, i: usize) -> R<Value> {
    let Some(o) = obj_of(array) else { return rt.null_ref() };
    Ok(Value::Ptr(o.body() as usize + i * o.method_table().component_size() as usize))
}

fn typed_array<'a>(
    rt: &mut CilCtx, typed: TypeId, args: impl ExactSizeIterator<Item = &'a Argument>,
) -> R<Value> {
    let array = rt.new_array_of(typed, args.len() as i64)?;
    if args.len() == 0 {
        return Ok(array);
    }
    let ty = known(rt, "System.Type")?;
    let object = known(rt, "System.Object")?;
    let ctor = constructor(rt, typed, [ty, object])?;
    for (i, arg) in args.enumerate() {
        let item = element(rt, &array, i)?;
        let argument_type = rt.type_object(arg.ty)?;
        let value = match &arg.body {
            Body::Scalar(v) => {
                if let Some(p) = rt.ts.prim_of_type(arg.ty) {
                    // Enum metadata exposes its underlying primitive as Value
                    // while ArgumentType remains the declared enum.
                    let t = rt.ts.prim_type(p);
                    let t = rt.lift(t)?;
                    rt.box_value(t, v)?
                } else {
                    v.clone()
                }
            }
            Body::Array(items) => {
                let array = typed_array(rt, typed, items.iter())?;
                read_only(rt, typed, array)?
            }
        };
        rt.call_func(ctor.clone(), &[item, argument_type, value])?;
    }
    Ok(array)
}

pub(super) fn attribute(rt: &mut CilCtx, asm: AsmId, ctor: MethodId, blob: &[u8]) -> R<Value> {
    let parsed = decode::parse(rt, asm, ctor, blob)?;
    let ty = known(rt, "System.Reflection.RuntimeCustomAttributeData")?;
    let typed = known(rt, "System.Reflection.CustomAttributeTypedArgument")?;
    let named = known(rt, "System.Reflection.CustomAttributeNamedArgument")?;
    let obj = rt.new_object(ty)?;
    let scope = assembly::module_for(rt, asm)?;
    let info = methodinfo::method_info(rt, ctor)?;
    methodinfo::set_named(rt, &obj, ty, "m_scope", scope)?;
    methodinfo::set_named(rt, &obj, ty, "m_ctor", info)?;

    let fixed = typed_array(rt, typed, parsed.fixed.iter())?;
    let fixed = read_only(rt, typed, fixed)?;
    methodinfo::set_named(rt, &obj, ty, "m_typedCtorArgs", fixed)?;

    let named_args = rt.new_array_of(named, parsed.named.len() as i64)?;
    if !parsed.named.is_empty() {
        let member = known(rt, "System.Reflection.MemberInfo")?;
        let f = constructor(rt, named, [member, typed])?;
        let args = typed_array(rt, typed, parsed.named.iter().map(|n| &n.argument))?;
        for (i, n) in parsed.named.into_iter().enumerate() {
            let item = element(rt, &named_args, i)?;
            let arg = element(rt, &args, i)?;
            rt.call_func(f.clone(), &[item, n.member, arg])?;
        }
    }
    let named_args = read_only(rt, named, named_args)?;
    methodinfo::set_named(rt, &obj, ty, "m_namedArgs", named_args)?;
    Ok(obj)
}
