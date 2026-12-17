//! Property accessors are metadata associations. A method named get_X
//! alone does not declare a property, and overloaded indexers can share a name.
use super::*;
use cildec::{marker, Rid, TableId, Token};

struct Property {
    rid: u32,
    flags: u16,
    owner: TypeId,
    name: &'static str,
    get: Option<MethodId>,
    set: Option<MethodId>,
}

fn declared(rt: &CilCtx, owner: TypeId, name: &str, flags: i32) -> Vec<Property> {
    let desc = rt.ts.ty(owner);
    let Some(def) = rt.ts.ty(desc.generic_def.unwrap_or(owner)).def else {
        return Vec::new();
    };
    let asm = rt.ts.universe.get(def.asm);
    let tables = asm.metadata().tables();
    let Ok(Some(map)) = tables.property_map_of(Rid::<marker::TypeDef>::new(def.rid)) else {
        return Vec::new();
    };
    let Ok(range) = tables.property_range(map) else { return Vec::new() };
    let mut result = Vec::new();
    for rid in range {
        let Ok(row) = tables.property(rid) else { continue };
        let actual = asm.str(row.name);
        if !same_name(actual, name, flags & IGNORE_CASE != 0) {
            continue;
        }
        let mut p = Property {
            rid,
            flags: row.flags,
            owner,
            name: actual,
            get: None,
            set: None,
        };
        let Ok(indices) = tables.semantics_for(Token::new(TableId::Property, rid)) else {
            continue;
        };
        for index in indices {
            let Ok(s) = tables.method_semantics(index) else { continue };
            let method = desc.methods.iter().copied().find(|&m| rt.ts.method(m).rid == s.method.get());
            match s.semantics {
                1 => p.set = method,
                2 => p.get = method,
                _ => {}
            }
        }
        result.push(p);
    }
    result
}

fn property_object(rt: &mut CilCtx, p: Property) -> R<Value> {
    let ty = rt.ts.known_type("System.Reflection.RuntimePropertyInfo");
    let ty = rt.lift(ty)?;
    let obj = rt.new_object(ty)?;
    let name = rt.new_string(p.name)?;
    let declaring = rt.type_object(p.owner)?;
    set_named(rt, &obj, ty, "m_name", name)?;
    set_named(rt, &obj, ty, "m_declaringType", declaring)?;
    set_named(rt, &obj, ty, "m_token", Value::i4(0x1700_0000 | p.rid as i32))?;
    set_named(rt, &obj, ty, "m_flags", Value::i4(p.flags as i32))?;
    for (field, method) in [("m_getterMethod", p.get), ("m_setterMethod", p.set)] {
        if let Some(m) = method {
            let info = method_info(rt, m)?;
            set_named(rt, &obj, ty, field, info)?;
        }
    }
    Ok(obj)
}

fn shape(rt: &mut CilCtx, get: Option<MethodId>, set: Option<MethodId>) -> R<(Vec<TypeId>, TypeId)> {
    if let Some(m) = get {
        return signature(rt, m);
    }
    if let Some(m) = set {
        let (mut types, _) = signature(rt, m)?;
        if let Some(ty) = types.pop() {
            return Ok((types, ty));
        }
    }
    rt.bad_program("property without an accessor")
}

pub(super) fn find(rt: &mut CilCtx, this: &Value, name: &Value, flags: i32, ret: &Value, types: &Value) -> R<Value> {
    let start = receiver(rt, this)?;
    let name = member_name(rt, name, "name")?;
    let indexes = if types.is_null() { None } else { Some(types_of_array(rt, types)?) };
    let expected = rt.type_of_type_object(ret);
    let mut current = Some(start);
    while let Some(t) = current {
        let mut found = None;
        for p in declared(rt, t, &name, flags) {
            let visible = [p.get, p.set].into_iter().flatten().any(|m| matches_flags(rt, m, flags, start));
            if !visible {
                continue;
            }
            if indexes.is_some() || expected.is_some() {
                let (args, value) = shape(rt, p.get, p.set)?;
                if indexes.as_ref().is_some_and(|want| *want != args) || expected.is_some_and(|ty| value != ty) {
                    continue;
                }
            }
            if found.is_some() {
                return Err(rt.exc(RtExc::Other {
                    type_name: "System.Reflection.AmbiguousMatchException".into(),
                    message: name,
                }));
            }
            found = Some(p);
        }
        if let Some(p) = found {
            return property_object(rt, p);
        }
        if flags & DECLARED_ONLY != 0 {
            break;
        }
        current = rt.ts.base_of(t);
    }
    Ok(Value::Null)
}

pub(in crate::corelib::natives) fn accessors(rt: &mut CilCtx, this: &Value) -> R<(Option<MethodId>, Option<MethodId>)> {
    let Some(ty) = rt.type_of_value(this) else { return rt.null_ref() };
    let Value::Obj(g) = this else { return rt.null_ref() };
    let mut accessor = |field| {
        let info = read_field(g, field_aux(rt, ty, field)?);
        if info.is_null() {
            Ok(None)
        } else {
            method_of(rt, &info).map(Some)
        }
    };
    let get = accessor("m_getterMethod")?;
    let set = accessor("m_setterMethod")?;
    Ok((get, set))
}

pub(super) fn signature_of(rt: &mut CilCtx, this: &Value) -> R<(Vec<TypeId>, TypeId)> {
    let (get, set) = accessors(rt, this)?;
    shape(rt, get, set)
}

/// Bind a named property in a custom attribute using the PropertyMap and
/// MethodSemantics rows, including a setter declared on a base attribute.
pub(in crate::corelib::natives) fn named_setter(
    rt: &mut CilCtx, mut owner: TypeId, name: &str, ty: TypeId,
) -> R<Option<(MethodId, Value)>> {
    let mut seen = std::collections::HashSet::new();
    while seen.insert(owner) {
        for p in declared(rt, owner, name, 0) {
            let Some(m) = p.set else { continue };
            if matches_flags(rt, m, INSTANCE | PUBLIC, owner) && signature(rt, m)?.0 == [ty] {
                return Ok(Some((m, property_object(rt, p)?)));
            }
        }
        let Some(base) = rt.ts.base_of(owner) else { return Ok(None) };
        owner = base;
    }
    rt.bad_program("cyclic attribute hierarchy")
}
