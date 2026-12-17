//! GetInterfaceMap reports the slots used by constrained and virtual
//! calls. Missing, re-abstracted and ambiguous bodies have null targets.

use super::*;
use super::super::reflection::{arg_exception, dispatch_type};
use crate::corelib::objects::{clr_name, simple_name, type_namespace};

fn implemented(rt: &mut CilCtx, t: TypeId) -> R<Vec<TypeId>> {
    let t = dispatch_type(rt, t)?;
    let dispatch = rt.ts.ensure_dispatch(t);
    rt.lift(dispatch)?;
    Ok(rt.ts.ty(t).obj.all_interfaces.borrow().clone())
}

pub(in crate::corelib::natives) fn interfaces(rt: &mut CilCtx, t: TypeId) -> R<Vec<TypeId>> {
    if !matches!(rt.ts.ty(t).kind, TypeKind::GenericParam { .. }) {
        return implemented(rt, t);
    }
    let mut added = std::collections::HashSet::new();
    let mut result = Vec::new();
    for c in generic::constraint_chain(rt, t)? {
        let kind = rt.ts.ty(c).kind;
        if matches!(kind, TypeKind::GenericParam { .. }) {
            continue;
        }
        if kind == TypeKind::Interface && added.insert(c) {
            result.push(c);
        }
        result.extend(implemented(rt, c)?.into_iter().filter(|&i| added.insert(i)));
    }
    Ok(result)
}

pub(super) fn find(rt: &mut CilCtx, t: TypeId, name: &Value, ignore_case: bool) -> R<Value> {
    let wanted = member_name(rt, name, "fullname")?;
    let (ns, name) = wanted.rsplit_once('.').map_or((None, &*wanted), |(ns, name)| (Some(ns), name));
    let mut found = None;
    for i in interfaces(rt, t)? {
        let full = clr_name(rt, i, false);
        // IgnoreCase is applied to the simple name only.
        if !same_name(simple_name(&full), name, ignore_case) || ns.is_some() && type_namespace(&full) != ns {
            continue;
        }
        if found.replace(i).is_some() {
            return Err(exception(rt, "System.Reflection.AmbiguousMatchException", "Multiple interfaces match this name."));
        }
    }
    match found {
        Some(i) => rt.type_object(i),
        None => Ok(Value::Null),
    }
}

pub(super) fn mapping(rt: &mut CilCtx, this: &Value, iface: &Value) -> R<Value> {
    let t = receiver(rt, this)?;
    if matches!(rt.ts.ty(t).kind, TypeKind::GenericParam { .. }) {
        return Err(exception(rt, "System.InvalidOperationException", "Cannot map a generic parameter."));
    }
    if iface.is_null() {
        return Err(exception(rt, "System.ArgumentNullException", "Value cannot be null. (Parameter 'interfaceType')"));
    }
    let Some(i) = rt.type_of_type_object(iface) else {
        return Err(arg_exception(rt, "A runtime interface type is required."));
    };
    let receiver_type = dispatch_type(rt, t)?;
    if rt.ts.ty(t).kind == TypeKind::Interface || rt.ts.ty(i).kind != TypeKind::Interface
        || (rt.ts.ty(t).kind == TypeKind::SzArray && rt.ts.ty(i).generic_def.is_some())
        || !rt.ts.is_assignable(receiver_type, i)
    {
        return Err(arg_exception(rt, "No interface map is available for this type."));
    }

    let dispatch = rt.ts.ensure_dispatch(receiver_type);
    rt.lift(dispatch)?;
    let dispatch = rt.ts.ensure_dispatch(i);
    rt.lift(dispatch)?;
    let mut declarations = Vec::new();
    let mut targets = Vec::new();
    // CoreCLR enumerates the instance slots first, followed by virtual
    // static methods in metadata order. Ordinary helpers have no slot.
    let methods = rt.ts.ty(i).methods.clone();
    for is_static in [false, true] {
        for &m in &methods {
            let md = rt.ts.method(m);
            if !md.is_virtual() || md.is_static() != is_static {
                continue;
            }
            declarations.push(method_info(rt, m)?);
            let target = match rt.ts.resolve_implementation(receiver_type, m) {
                None => Value::Null,
                Some(target) => {
                    let mut target = generic::declaration(rt, target)?;
                    if receiver_type != t && rt.ts.method(target).owner == receiver_type {
                        target = rt.ts.il_method(target);
                    }
                    let owner = rt.ts.method(target).owner;
                    let reflected = if rt.ts.ty(owner).kind == TypeKind::Interface { owner } else { t };
                    reflected_method(rt, target, reflected)?
                }
            };
            targets.push(target);
        }
    }

    let declarations = rt.new_ref_array("System.Reflection.MethodInfo", &declarations)?;
    let targets = rt.new_ref_array("System.Reflection.MethodInfo", &targets)?;
    let im = rt.ts.known_type("System.Reflection.InterfaceMapping");
    let im = rt.lift(im)?;
    let fields = [
        ("TargetType", this),
        ("InterfaceType", iface),
        ("TargetMethods", &targets),
        ("InterfaceMethods", &declarations),
    ];
    // Use value offsets here. field_aux addresses a boxed object and
    // includes the method table word, which an unboxed return never has.
    let layout = rt.ts.ensure_layout(im);
    rt.lift(layout)?;
    let td = rt.ts.ty(im);
    let bytes = td.obj.size.get() as usize;
    let mut offsets = [0; 4];
    for ((name, _), slot) in fields.iter().zip(&mut offsets) {
        let field = td.fields.iter().map(|&f| rt.ts.field(f)).find(|fd| !fd.is_static() && &*fd.name == *name);
        let Some(field) = field else { return rt.bad_program("missing InterfaceMapping field") };
        let offset = field.offset as usize;
        if field.store != Store::Ref || offset + Store::Ref.size() > bytes || !td.mt.ref_offsets().contains(&field.offset) {
            return rt.bad_program("unexpected InterfaceMapping layout");
        }
        *slot = offset;
    }
    let dst = rt.vt.zeroed_result(bytes);
    for ((_, value), offset) in fields.into_iter().zip(offsets) {
        // SAFETY: the initialized return buffer owns one count per field.
        // The layout check above admits only in-bounds managed slots.
        unsafe { crate::corelib::mem::store(dst + offset, Store::Ref, value) };
    }
    Ok(Value::Ptr(dst))
}
