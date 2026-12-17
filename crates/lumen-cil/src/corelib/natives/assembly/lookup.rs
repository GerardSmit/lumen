//! Let CoreLib parse assembly and type names and handle custom resolvers.
//! The loader supplies the final metadata lookup. Assembly.GetType searches
//! only the selected image and its explicit forwarders. Type.GetType can then
//! continue with the core library or the managed TypeResolve event.

use super::*;
use super::super::reflection::{self, same_name as same};
use crate::objects::{obj_of, text_of};
use crate::types::Store;
use std::collections::HashSet;

fn error(rt: &mut CilCtx, ty: &str, message: impl Into<String>) -> Value {
    rt.exc(RtExc::Other { type_name: ty.into(), message: message.into() })
}

fn find_type(rt: &mut CilCtx, mut id: AsmId, full: &str, ignore_case: bool, throw_missing: bool) -> R<Option<DefRef>> {
    let (ns, name) = full.rsplit_once('.').unwrap_or(("", full));
    let mut visited = HashSet::new();
    while visited.insert(id) {
        let asm = rt.ts.universe.get(id);
        if let Some(rid) = asm.find_type(ns, name) {
            return Ok(Some(DefRef { asm: id, rid }));
        }
        if ignore_case {
            for rid in 1..=asm.type_def_count() {
                if asm.enclosing(rid).is_none() && asm.type_name(rid).is_ok_and(|(n, t)| same(n, ns, true) && same(t, name, true)) {
                    return Ok(Some(DefRef { asm: id, rid }));
                }
            }
        }
        let Some(target) = asm.forwarder(ns, name).filter(|t| t.table() == Some(cildec::TableId::AssemblyRef)) else {
            return Ok(None);
        };
        let Some(next) = rt.ts.universe.assembly_ref(id, target.rid()) else {
            if throw_missing {
                return Err(error(rt, "System.IO.FileNotFoundException", format!("Cannot load the assembly forwarding '{full}'.")));
            }
            return Ok(None);
        };
        id = next;
    }
    Err(error(rt, "System.TypeLoadException", format!("Cyclic type forwarding for '{full}'.")))
}

fn nested_name(rt: &CilCtx, outer: DefRef, name: &str, ignore_case: bool) -> Option<DefRef> {
    let asm = rt.ts.universe.get(outer.asm);
    let mut rid = asm.nested_type(outer.rid, name);
    if rid.is_none() && ignore_case {
        rid = (1..=asm.type_def_count()).find(|&r| {
            asm.enclosing(r) == Some(outer.rid) && asm.type_name(r).is_ok_and(|(_, n)| same(n, name, true))
        });
    }
    rid.map(|rid| DefRef { rid, ..outer })
}

fn nested_types(rt: &mut CilCtx, t: TypeId, flags: i32, name: Option<&str>) -> R<Vec<TypeId>> {
    const IGNORE_CASE: i32 = 1;
    const PUBLIC: i32 = 16;
    const NON_PUBLIC: i32 = 32;
    let Some(def) = rt.ts.ty(t).def else { return Ok(Vec::new()) };
    let asm = rt.ts.universe.get(def.asm).clone();
    let mut result = Vec::new();
    for rid in 1..=asm.type_def_count() {
        if asm.enclosing(rid) != Some(def.rid) {
            continue;
        }
        let visibility = if asm.type_flags(rid) & 7 == 2 { PUBLIC } else { NON_PUBLIC };
        if flags & visibility == 0 {
            continue;
        }
        if let Some(wanted) = name {
            let (_, actual) = rt.lift(asm.type_name(rid))?;
            if !same(actual, wanted, flags & IGNORE_CASE != 0) {
                continue;
            }
        }
        let ty = rt.ts.type_from_def(DefRef { rid, ..def });
        result.push(rt.lift(ty)?);
    }
    Ok(result)
}

/// Ask the CoreLib objects for their parsed components. No unmanaged
/// AssemblyNameParts pointers or manually re-parsed display names are needed.
fn property(rt: &mut CilCtx, obj: &Value, ty: &'static str, getter: &str) -> R<Value> {
    let m = rt.corelib_method(ty, getter, 0)?;
    let f = rt.method_value(m);
    rt.call_func(f, std::slice::from_ref(obj))
}

fn name_part(rt: &mut CilCtx, obj: &Value, getter: &str) -> R<Value> {
    property(rt, obj, "System.Reflection.AssemblyName", getter)
}

fn byte_array(value: &Value) -> Option<&[u8]> {
    let o = obj_of(value)?;
    if o.method_table().component_size() != 1 {
        return None;
    }
    // SAFETY: the AssemblyName getter supplies a byte[] kept alive by value.
    Some(unsafe { mem::bytes(o.body() as usize, o.len()) })
}

fn matches_identity(rt: &mut CilCtx, id: AsmId, requested: &Value) -> R<bool> {
    let culture = text_of(&name_part(rt, requested, "get_CultureName")?);
    let version = name_part(rt, requested, "get_Version")?;
    let mut parts = [0; 4];
    let mut count = 0;
    if !version.is_null() {
        for getter in ["get_Major", "get_Minor", "get_Build", "get_Revision"] {
            let part = property(rt, &version, "System.Version", getter)?.as_i4().unwrap_or(-1);
            if part < 0 || part == i32::from(u16::MAX) {
                break;
            }
            let Ok(part) = u16::try_from(part) else { return Ok(false) };
            parts[count] = part;
            count += 1;
        }
    }
    let token = name_part(rt, requested, "get_RawPublicKeyToken")?;
    let key = if token.is_null() { name_part(rt, requested, "get_RawPublicKey")? } else { Value::Null };
    Ok(rt.ts.universe.get(id).matches_identity(culture.as_deref(), &parts[..count], byte_array(&token), byte_array(&key)))
}

#[lumen_bind::module(name = "assembly_lookup")]
pub mod lookup {
    use super::*;

    #[op(rename(cil = "override System.Reflection.RuntimeAssembly::InternalLoad/5"))]
    pub fn load(rt: &mut CilCtx, requested: Value, _mark: Addr, context: Value, requester: Value, throw_missing: i32) -> Result<Value, Value> {
        let Some(name) = text_of(&name_part(rt, &requested, "get_Name")?) else {
            return Err(error(rt, "System.ArgumentException", "An assembly name is required."));
        };
        if name.is_empty() || name.contains(['/', '\\', ':', '\0']) || matches!(name.as_str(), "." | "..") {
            return Err(error(rt, "System.IO.FileLoadException", "Invalid assembly name."));
        }
        let scope = context::load_scope(rt, &context, &requester)?;
        if scope != 0 {
            if let Some(id) = rt.ts.universe.loaded_in(scope, &name) {
                if matches_identity(rt, id, &requested)? {
                    return assembly_for(rt, id);
                }
                return Err(error(rt, "System.IO.FileLoadException", format!("Assembly identity does not match '{name}'.")));
            }
            let result = context::resolve(rt, scope, "ResolveUsingLoad", &requested)?;
            if !result.is_null() {
                return Ok(result);
            }
        }
        let loaded = rt.ts.universe.loaded_in(0, &name);
        if let Some(id) = loaded.or_else(|| rt.ts.universe.assembly_named(&name)) {
            // AssemblyRef resolution can treat missing framework facades as
            // CoreLib. An explicit load must still identify the named image.
            if same(&rt.ts.universe.get(id).name, &name, true) {
                if matches_identity(rt, id, &requested)? {
                    return assembly_for(rt, id);
                }
                return Err(error(rt, "System.IO.FileLoadException", format!("Assembly identity does not match '{name}'.")));
            }
        }
        let result = context::resolve(rt, scope, "ResolveUsingEvent", &requested)?;
        if !result.is_null() {
            return Ok(result);
        }
        if throw_missing != 0 {
            return Err(error(rt, "System.IO.FileNotFoundException", format!("Could not load assembly '{name}'.")));
        }
        Ok(Value::Null)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeAssembly::GetTypeCore/4"))]
    pub fn get_type(rt: &mut CilCtx, assembly: Value, name: Value, nested: Addr, throw_missing: i32, ignore_case: i32) -> Result<Value, Value> {
        let id = object_assembly(rt, &assembly)?;
        let Some(name) = text_of(&name) else { return rt.null_ref() };
        let Some(mut def) = find_type(rt, id, &name, ignore_case != 0, throw_missing != 0)? else { return Ok(Value::Null) };
        if nested.0 == 0 {
            return rt.null_ref();
        }
        // SAFETY: CoreLib passes a ReadOnlySpan<string> (byref, length).
        // Its owning frame keeps the backing managed references alive.
        let (p, len) = unsafe { (mem::read::<usize>(nested.0), mem::read::<i32>(nested.0 + 8)) };
        if len < 0 || (len > 0 && p == 0) {
            return rt.bad_program("invalid nested type name span");
        }
        for i in 0..len as usize {
            // SAFETY: i is inside the span of managed reference slots.
            let v = unsafe { mem::load(p + i * 8, Store::Ref) };
            let Some(name) = text_of(&v) else { return rt.null_ref() };
            let Some(child) = nested_name(rt, def, &name, ignore_case != 0) else { return Ok(Value::Null) };
            def = child;
        }
        let t = rt.ts.type_from_def(def);
        let t = rt.lift(t)?;
        rt.type_object(t)
    }

    #[op(rename(cil = "override System.RuntimeType::GetNestedTypes/1"))]
    pub fn nested(rt: &mut CilCtx, this: Value, flags: i32) -> Result<Value, Value> {
        let t = receiver(rt, &this)?;
        let types = nested_types(rt, t, flags, None)?;
        reflection::type_array(rt, &types, false)
    }

    #[op(rename(cil = "override System.RuntimeType::GetNestedType/2"))]
    pub fn nested_type(rt: &mut CilCtx, this: Value, name: Value, flags: i32) -> Result<Value, Value> {
        let t = receiver(rt, &this)?;
        let Some(name) = text_of(&name) else { return Err(error(rt, "System.ArgumentNullException", "A type name is required.")) };
        match nested_types(rt, t, flags, Some(&name))?.as_slice() {
            [] => Ok(Value::Null),
            [ty] => rt.type_object(*ty),
            _ => Err(error(rt, "System.Reflection.AmbiguousMatchException", "Multiple matching nested types.")),
        }
    }

    #[op(rename(cil = "override System.RuntimeType::get_AssemblyQualifiedName()"))]
    pub fn qualified_name(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let t = receiver(rt, &this)?;
        if !reflection::has_full_name(rt, t) {
            return Ok(Value::Null);
        }
        let name = crate::corelib::objects::clr_full_name(rt, t);
        let assembly = crate::corelib::objects::assembly_of(rt, t);
        rt.new_string(&format!("{name}, {assembly}"))
    }
}

pub(super) fn install(table: &mut crate::bind::Table) {
    crate::bind::install::<lookup::Module>(table);
}
