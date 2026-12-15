//! `[Intrinsic]` methods whose CoreLib body is a placeholder the JIT replaces, and framework
//! methods Lumen overrides with a Rust native although they have IL (`override <key>` entries).
//!
//! The ISA classes (`Sse2`, `AdvSimd`, `PackedSimd`, ...) and `Vector*.IsHardwareAccelerated` fold
//! to `false`: everything gated behind them is dead code and CoreLib's software fallbacks run.

use crate::bind::{Addr, CilCtx};
use crate::heap::{payload, NativeEntry};
use crate::runtime::Runtime;
use crate::types::MethodTable;
use crate::value::Value;

fn fold_false(_: &mut Runtime, _: &[Value]) -> Result<Value, Value> {
    Ok(Value::bool(false))
}

const ISA_NAMESPACES: &[&str] = &["System.Runtime.Intrinsics.X86", "System.Runtime.Intrinsics.Arm", "System.Runtime.Intrinsics.Wasm"];

const VECTOR_TYPES: &[&str] = &[
    "System.Numerics.Vector",
    "System.Runtime.Intrinsics.Vector64",
    "System.Runtime.Intrinsics.Vector128",
    "System.Runtime.Intrinsics.Vector256",
    "System.Runtime.Intrinsics.Vector512",
];

/// Whether the static property getter `ty::name` is false wherever code runs here.
pub(crate) fn never(ty: &str, name: &str) -> bool {
    match name {
        "get_IsSupported" => ISA_NAMESPACES.iter().any(|ns| ty.strip_prefix(ns).is_some_and(|rest| rest.starts_with('.'))),
        "get_IsHardwareAccelerated" => VECTOR_TYPES.contains(&ty),
        "get_IsDynamicCodeCompiled" | "get_IsDynamicCodeSupported" => ty == "System.Runtime.CompilerServices.RuntimeFeature",
        _ => false,
    }
}

/// The native that replaces the IL method `ty::name` (`key` is its signature key), if any.
pub fn override_for(ty: &str, name: &str, key: &str) -> Option<NativeEntry> {
    if never(ty, name) || (ty, name) == ("System.Runtime.CompilerServices.RuntimeHelpers", "IsKnownConstant") {
        return Some(fold_false);
    }
    super::find(&format!("override {key}")).or_else(|| {
        let params = key.rsplit_once('(').map_or("", |(_, p)| p.trim_end_matches(')'));
        let arity = if params.is_empty() { 0 } else { params.matches(',').count() + 1 };
        super::find(&format!("override {ty}::{name}/{arity}"))
    })
}

/// The `MethodTable*` of a managed type of the loaded framework.
fn method_table_of(rt: &mut Runtime, namespace: &str, name: &str) -> Option<usize> {
    let asm = rt.ts.universe.assembly_named(super::super::framework::CORELIB)?;
    let def = rt.ts.universe.find_in(asm, namespace, name)?;
    let t = rt.ts.type_from_def(def).ok()?;
    Some(&*rt.ts.ty(t).mt as *const MethodTable as usize)
}

#[lumen_bind::module(name = "intrinsics")]
pub mod intrinsics {
    use super::*;

    #[op(rename(cil = "override System.Runtime.CompilerServices.RuntimeHelpers::GetMethodTable(object)"))]
    pub fn get_method_table(rt: &mut CilCtx, obj: Value) -> Addr {
        match &obj {
            Value::Obj(g) => {
                // SAFETY: `obj` keeps the object alive and nothing borrows it mutably.
                Addr(unsafe { payload(g).mt } as usize)
            }
            Value::Str(_) => Addr(method_table_of(rt, "System", "String").unwrap_or(0)),
            _ => Addr(0),
        }
    }

    #[op(rename(cil = "override System.Runtime.CompilerServices.RuntimeHelpers::ObjectHasComponentSize(object)"))]
    pub fn object_has_component_size(_rt: &mut CilCtx, obj: Value) -> bool {
        match &obj {
            Value::Str(_) => true,
            Value::Obj(g) => {
                // SAFETY: as above.
                let o = unsafe { payload(g) };
                o.is_managed() && o.method_table().flags & crate::types::method_table::flags::HAS_COMPONENT_SIZE != 0
            }
            _ => false,
        }
    }

    #[op(rename(cil = "override System.SR::GetUsingResourceKeysSwitchValue()"))]
    pub fn using_resource_keys() -> bool {
        false
    }

    #[op(rename(cil = "override System.SR::GetResourceString(string)"))]
    pub fn get_resource_string(rt: &mut CilCtx, key: Value) -> Result<Value, Value> {
        let Some(chars) = crate::objects::chars_of(&key) else { return rt.null_ref() };
        let name = String::from_utf16_lossy(chars);
        let asm = rt.ts.universe.assembly_named(crate::corelib::framework::CORELIB).map(|a| rt.ts.universe.get(a).clone());
        let text = asm.and_then(|a| crate::corelib::resources::corelib_strings(&a).get(&name).cloned());
        match text {
            Some(t) => rt.new_string(&t),
            None => Ok(key),
        }
    }
}

pub fn install(table: &mut crate::bind::Table) {
    crate::bind::install::<intrinsics::Module>(table);
}