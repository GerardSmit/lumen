//! Custom attributes and `FieldInfo` over the type table: `RuntimeType.GetField(s)`, `RtFieldInfo`
//! objects and custom attribute queries over the original metadata token.
//!
//! A custom attribute is rebuilt from its metadata blob (ECMA-335 II.23.3): the constructor
//! arguments, including closed generic arguments, are read by the constructor's
//! signature, then the constructor runs and the named fields and properties are assigned. One
//! `RtFieldInfo` exists per (field, reflected type) pair. Inherited lookups keep the declaration's
//! storage and attributes while reporting the type on which the field was requested.

mod data;
mod decode;
mod fields;
mod query;

use super::methodinfo::{generic, interface, set_named, type_display};
use super::reflection::{
    base_type, exception, member_name, receiver, same_name, visible, DECLARED_ONLY, FLATTEN_HIERARCHY, IGNORE_CASE, STATIC,
};
use crate::bind::CilCtx;
use crate::generics::GenericArgs;
use crate::objects::FieldView;
use crate::types::{FieldId, TypeId, TypeKind};
use crate::value::Value;

type R<T> = Result<T, Value>;

pub(super) fn field_info(rt: &mut CilCtx, f: FieldId, reflected: TypeId) -> R<Value> {
    let key = (f, reflected);
    if let Some(v) = rt.objs.field_infos.get(&key) {
        return Ok(v.clone());
    }
    let ty = rt.ts.known_type("System.Reflection.RtFieldInfo");
    let ty = rt.lift(ty)?;
    let obj = rt.new_object(ty)?;
    let declaring = rt.type_object(rt.ts.field(f).owner)?;
    let flags = rt.ts.field(f).flags;
    set_named(rt, &obj, ty, "m_declaringType", declaring)?;
    set_named(rt, &obj, ty, "m_fieldHandle", Value::NInt(f.0 as i64 + 1))?;
    set_named(rt, &obj, ty, "m_fieldAttributes", Value::i4(flags as i32))?;
    rt.objs.field_info_ids.insert(obj.identity(), FieldView { key, accessor: None });
    rt.objs.field_infos.insert(key, obj.clone());
    Ok(obj)
}

fn field_key(rt: &mut CilCtx, this: &Value) -> R<(FieldId, TypeId)> {
    Ok(field_view(rt, this)?.key)
}

fn field_view(rt: &mut CilCtx, this: &Value) -> R<FieldView> {
    match rt.objs.field_info_ids.get(&this.identity()) {
        Some(&view) => Ok(view),
        None => rt.bad_program("not a runtime field"),
    }
}

pub(super) fn field_of(rt: &mut CilCtx, this: &Value) -> R<FieldId> {
    Ok(field_key(rt, this)?.0)
}

/// Enumerate declarations most-derived first. Hiding affects GetField's
/// choice, never the set returned by GetFields.
fn selected_fields(rt: &mut CilCtx, t: TypeId, flags: i32) -> R<Vec<FieldId>> {
    let mut out = Vec::new();
    let mut add = |rt: &CilCtx, c: TypeId| {
        for &f in &rt.ts.ty(c).fields {
            let fd = rt.ts.field(f);
            if visible(flags, fd.flags, fd.is_static(), c != t) {
                out.push(f);
            }
        }
    };
    let mut current = Some(t);
    let mut start = t;
    let mut visited = std::collections::HashSet::new();
    while let Some(c) = current {
        if !visited.insert(c) {
            return rt.bad_program("cyclic field hierarchy");
        }
        if matches!(rt.ts.ty(c).kind, TypeKind::GenericParam { .. }) {
            current = base_type(rt, c)?;
            start = current.unwrap_or(c);
            continue;
        }
        add(rt, c);
        if flags & DECLARED_ONLY != 0 {
            break;
        }
        current = base_type(rt, c)?;
    }
    if flags & DECLARED_ONLY == 0 && flags & (STATIC | FLATTEN_HIERARCHY) == (STATIC | FLATTEN_HIERARCHY) {
        for i in interface::interfaces(rt, start)? {
            add(rt, i);
        }
    }
    Ok(out)
}

fn field_type(rt: &mut CilCtx, f: FieldId) -> R<TypeId> {
    let fd = rt.ts.field(f);
    let (asm, ty, owner) = (fd.asm, fd.ty.clone(), fd.owner);
    let class = generic::type_arguments(rt, owner)?;
    let r = rt.ts.type_of_sig_in(asm, &ty, &GenericArgs { class, method: Vec::new() });
    rt.lift(r)
}

#[lumen_bind::module(name = "attributes")]
pub mod attributes {
    use super::*;

    #[op(rename(cil = "override System.RuntimeType::GetField/2"))]
    pub fn get_field(rt: &mut CilCtx, this: Value, name: Value, flags: i32) -> Result<Value, Value> {
        let t = receiver(rt, &this)?;
        let wanted = member_name(rt, &name, "name")?;
        let mut found: Option<FieldId> = None;
        for f in selected_fields(rt, t, flags)? {
            let fd = rt.ts.field(f);
            if !same_name(&fd.name, &wanted, flags & IGNORE_CASE != 0) {
                continue;
            }
            if let Some(first) = found {
                let owner = rt.ts.field(first).owner;
                if owner == fd.owner || (rt.ts.ty(owner).kind == TypeKind::Interface && rt.ts.ty(fd.owner).kind == TypeKind::Interface) {
                    return Err(exception(rt, "System.Reflection.AmbiguousMatchException", "Multiple fields match this name."));
                }
                // A class declaration takes precedence over inherited fields.
                continue;
            }
            found = Some(f);
        }
        match found {
            Some(f) => field_info(rt, f, t),
            None => Ok(Value::Null),
        }
    }

    #[op(rename(cil = "override System.RuntimeType::GetFields/1"))]
    pub fn get_fields(rt: &mut CilCtx, this: Value, flags: i32) -> Result<Value, Value> {
        let t = receiver(rt, &this)?;
        let fields = selected_fields(rt, t, flags)?;
        rt.new_ref_array_with("System.Reflection.FieldInfo", &fields, |rt, &f| field_info(rt, f, t))
    }

    #[op(rename(cil = "override System.Reflection.RtFieldInfo::GetHashCode()"))]
    pub fn hash_code(rt: &mut CilCtx, this: Value) -> Result<i32, Value> {
        let (f, t) = field_key(rt, &this)?;
        Ok((f.0 ^ t.0.rotate_left(16)) as i32)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeFieldInfo::get_Module()"))]
    pub fn module(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let f = field_of(rt, &this)?;
        let assembly = rt.ts.field(f).asm;
        super::super::assembly::module_for(rt, assembly)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeFieldInfo::get_IsCollectible()"))]
    pub fn collectible(rt: &mut CilCtx, this: Value) -> Result<bool, Value> {
        let (_, ty) = field_key(rt, &this)?;
        Ok(super::super::assembly::collectible_type(rt, ty))
    }

    #[op(rename(cil = "override System.Reflection.RtFieldInfo::get_Name()"))]
    pub fn name(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let f = field_of(rt, &this)?;
        let n = rt.ts.field(f).name.to_string();
        rt.new_string(&n)
    }

    #[op(rename(cil = "override System.Reflection.RtFieldInfo::get_Attributes()"))]
    pub fn field_flags(rt: &mut CilCtx, this: Value) -> Result<i32, Value> {
        let f = field_of(rt, &this)?;
        Ok(i32::from(rt.ts.field(f).flags))
    }

    #[op(rename(cil = "override System.Reflection.RtFieldInfo::get_FieldType()"))]
    pub fn field_type_of(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let view = field_view(rt, &this)?;
        let t = match view.accessor {
            Some((t, _)) => t,
            None => field_type(rt, view.key.0)?,
        };
        rt.type_object(t)
    }

    #[op(rename(cil = "override System.Reflection.RtFieldInfo::GetValue/1"))]
    pub fn field_value(rt: &mut CilCtx, this: Value, target: Value) -> Result<Value, Value> {
        fields::access(rt, &this, fields::Target::Object(target), None)
    }

    #[op(rename(cil = "override System.Reflection.RtFieldInfo::GetRawConstantValue()"))]
    pub fn raw_constant(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let f = field_of(rt, &this)?;
        fields::constant(rt, f, true)
    }

    #[op(rename(cil = "override System.Reflection.RtFieldInfo::GetValueDirect/1"))]
    pub fn field_value_direct(rt: &mut CilCtx, this: Value, target: Value) -> Result<Value, Value> {
        fields::access(rt, &this, fields::Target::Direct(target), None)
    }

    #[op(rename(cil = "override System.Reflection.RtFieldInfo::SetValue/5"))]
    pub fn set_field_value(
        rt: &mut CilCtx, this: Value, target: Value, value: Value, flags: i32, binder: Value, culture: Value,
    ) -> Result<(), Value> {
        let binding = fields::Binding::new(flags, binder, culture);
        fields::access(rt, &this, fields::Target::Object(target), Some((value, binding))).map(drop)
    }

    #[op(rename(cil = "override System.Reflection.RtFieldInfo::SetValueDirect/2"))]
    pub fn set_field_value_direct(rt: &mut CilCtx, this: Value, target: Value, value: Value) -> Result<(), Value> {
        fields::access(rt, &this, fields::Target::Direct(target), Some((value, fields::Binding::DEFAULT))).map(drop)
    }

    #[op(rename(cil = "override System.Reflection.RtFieldInfo::get_MetadataToken()"))]
    pub fn metadata_token(rt: &mut CilCtx, this: Value) -> Result<i32, Value> {
        let f = field_of(rt, &this)?;
        Ok(0x0400_0000 | rt.ts.field(f).rid as i32)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeFieldInfo::get_DeclaringType()"))]
    pub fn declaring_type(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let f = field_of(rt, &this)?;
        let owner = rt.ts.field(f).owner;
        rt.type_object(owner)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeFieldInfo::get_ReflectedType()"))]
    pub fn reflected_type(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let (_, reflected) = field_key(rt, &this)?;
        rt.type_object(reflected)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeFieldInfo::ToString()"))]
    pub fn to_string(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let f = field_of(rt, &this)?;
        let t = field_type(rt, f)?;
        let text = format!("{} {}", type_display(rt, t), rt.ts.field(f).name);
        rt.new_string(&text)
    }
}

pub fn install(table: &mut crate::bind::Table) {
    crate::bind::install::<attributes::Module>(table);
    query::install(table);
}
