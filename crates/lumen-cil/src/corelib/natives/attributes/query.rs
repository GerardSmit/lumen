//! Resolve declarations and filter their attribute types before running any
//! user code. The same selection serves IsDefined, instantiation and the
//! metadata-only CustomAttributeData API.
use super::{data, decode, exception, field_of, generic, CilCtx, R, TypeId, TypeKind, Value};
use super::super::{assembly, methodinfo, reflection};
use crate::generics::GenericArgs;
use crate::metadata::{AsmId, attribute::Reader};
use crate::objects::{obj_of, read_field, store_ref_elem};
use crate::types::{MethodId, TokenHandle};
use cildec::{TableId, Token};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy)]
enum Provider {
    Type(TypeId),
    Method(MethodId),
    One(AsmId, Token),
}

impl Provider {
    fn token(self, rt: &CilCtx) -> Option<(AsmId, Token)> {
        match self {
            Self::One(a, t) => Some((a, t)),
            Self::Type(t) => match rt.ts.ty(t).def {
                Some(d) => Some((d.asm, Token::new(TableId::TypeDef, d.rid))),
                None => generic::parameter_token(rt, t),
            },
            Self::Method(m) => {
                let md = rt.ts.method(m);
                Some((md.asm, Token::new(TableId::MethodDef, md.rid)))
            }
        }
    }

    fn parent(self, rt: &mut CilCtx) -> R<Option<Self>> {
        match self {
            Self::Type(t) if !matches!(rt.ts.ty(t).kind, TypeKind::GenericParam { .. }) => {
                let Some(base) = reflection::base_type(rt, t)? else { return Ok(None) };
                Ok((base != known(rt, "System.Object")?).then_some(Self::Type(base)))
            }
            Self::Method(m) => Ok(methodinfo::parent_definition(rt, m)?.map(Self::Method)),
            _ => Ok(None),
        }
    }
}

fn provider(rt: &mut CilCtx, this: &Value) -> R<Option<Provider>> {
    if let Some(t) = rt.type_of_type_object(this) {
        return Ok(Some(Provider::Type(t)));
    }
    let Some(ty) = rt.type_of_value(this) else { return rt.null_ref() };
    let Value::Obj(obj) = this else { return rt.null_ref() };
    let field = |rt: &mut CilCtx, name| methodinfo::field_aux(rt, ty, name).map(|aux| read_field(obj, aux));
    let name = rt.ts.ty(ty).name.clone();
    Ok(Some(match name.as_ref() {
        "System.Reflection.RuntimeAssembly" => Provider::One(assembly::object_assembly(rt, this)?, Token::new(TableId::Assembly, 1)),
        "System.Reflection.RuntimeModule" => Provider::One(assembly::module_assembly(rt, this)?, Token::new(TableId::Module, 1)),
        "System.Reflection.RuntimeMethodInfo" | "System.Reflection.RuntimeConstructorInfo" => Provider::Method(methodinfo::method_of(rt, this)?),
        "System.Reflection.RtFieldInfo" => {
            let f = field_of(rt, this)?;
            let fd = rt.ts.field(f);
            Provider::One(fd.asm, Token::new(TableId::Field, fd.rid))
        }
        "System.Reflection.RuntimePropertyInfo" => {
            let declaring = field(rt, "m_declaringType")?;
            let t = reflection::receiver(rt, &declaring)?;
            let Some(d) = rt.ts.ty(t).def else { return rt.bad_program("missing declaring type for property") };
            let token = field(rt, "m_token")?.as_i4().unwrap_or(0) as u32;
            Provider::One(d.asm, Token::new(TableId::Property, token & 0x00ff_ffff))
        }
        "System.Reflection.ParameterInfo" | "System.Reflection.RuntimeParameterInfo" => {
            let member = field(rt, "MemberImpl")?;
            let position = field(rt, "PositionImpl")?.as_i4().unwrap_or(-2);
            let Some(owner) = rt.type_of_value(&member) else { return Ok(None) };
            let m = if &*rt.ts.ty(owner).name == "System.Reflection.RuntimePropertyInfo" {
                let (get, set) = methodinfo::property::accessors(rt, &member)?;
                let Some(m) = get.or(set) else { return Ok(None) };
                m
            } else {
                methodinfo::method_of(rt, &member)?
            };
            let md = rt.ts.method(m);
            let rows = rt.ts.universe.get(md.asm).param_rows(md.rid);
            let Some((_, _, rid)) = rows.into_iter().find(|&(n, _, _)| i32::from(n) - 1 == position) else { return Ok(None) };
            Provider::One(md.asm, Token::new(TableId::Param, rid))
        }
        _ => return rt.bad_program("unrecognized custom attribute provider"),
    }))
}

struct Usage {
    multiple: bool,
    inherited: bool,
}

fn read_usage(blob: &[u8]) -> Option<Usage> {
    let mut r = Reader::new(blob)?;
    r.u32()?; // AttributeTargets
    let mut usage = Usage { multiple: false, inherited: true };
    for _ in 0..r.u16()? {
        let member = r.named()?;
        if member.tag != 2 || member.field {
            return None;
        }
        match member.name {
            "AllowMultiple" => usage.multiple = r.u8()? != 0,
            "Inherited" => usage.inherited = r.u8()? != 0,
            _ => return None,
        }
    }
    r.is_empty().then_some(usage)
}

fn usage(rt: &mut CilCtx, t: TypeId) -> R<Usage> {
    let required = known(rt, "System.AttributeUsageAttribute")?;
    let Some(d) = rt.ts.ty(t).def else { return Err(decode::invalid(rt)) };
    let asm = rt.ts.universe.get(d.asm).clone();
    let mut value = None;
    for (ctor, blob) in asm.attribute_blobs(Token::new(TableId::TypeDef, d.rid)) {
        let Some(token) = asm.attribute_type(ctor) else { continue };
        if rt.ts.type_of_token(d.asm, token).ok() != Some(required) {
            continue;
        }
        if value.is_some() {
            return Err(decode::invalid(rt));
        }
        value = Some(read_usage(&blob).ok_or_else(|| decode::invalid(rt))?);
    }
    Ok(value.unwrap_or(Usage { multiple: false, inherited: true }))
}

/// Open generic filters match a construction of the requested definition
/// anywhere along the base chain. Closed filters use normal assignability.
fn matches_filter(rt: &mut CilCtx, mut t: TypeId, filter: TypeId) -> bool {
    if !reflection::is_generic_definition(rt, filter) {
        return rt.ts.is_assignable(t, filter);
    }
    let mut seen = HashSet::new();
    while seen.insert(t) {
        if rt.ts.ty(t).generic_def == Some(filter) {
            return true;
        }
        let Some(base) = rt.ts.base_of(t) else { break };
        t = base;
    }
    false
}

struct Record {
    asm: AsmId,
    ctor: MethodId,
    blob: Vec<u8>,
}

fn records(rt: &mut CilCtx, this: &Value, filter: Option<TypeId>, inherit: bool, first: bool) -> R<Vec<Record>> {
    let mut current = provider(rt, this)?;
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut derived = HashSet::<TypeId>::new();
    let mut usage_cache = HashMap::<TypeId, Usage>::new();
    let attr = known(rt, "System.Attribute")?;
    while let Some(p) = current {
        let Some((asm, parent)) = p.token(rt) else { break };
        if !seen.insert((asm, parent)) {
            return rt.bad_program("cyclic attribute inheritance");
        }
        let module = rt.ts.universe.get(asm).clone();
        let inherited = seen.len() > 1;
        let mut local = Vec::new();
        for (constructor, blob) in module.attribute_blobs(parent) {
            let Some(token) = module.attribute_type(constructor) else { return Err(decode::invalid(rt)) };
            let resolved = rt.ts.type_of_token(asm, token);
            let ty = resolved.map_err(|e| exception(rt, "System.TypeLoadException", e))?;
            if !rt.ts.is_assignable(ty, attr) || filter.is_some_and(|f| !matches_filter(rt, ty, f)) {
                continue;
            }
            if inherited {
                let flags = match usage_cache.entry(ty) {
                    std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                    std::collections::hash_map::Entry::Vacant(e) => e.insert(usage(rt, ty)?),
                };
                if !flags.inherited || (!flags.multiple && derived.contains(&ty)) {
                    continue;
                }
            }
            let handle = rt.ts.resolve_handle(asm, constructor, &GenericArgs::default());
            let Ok(TokenHandle::Method(ctor)) = handle else { return Err(decode::invalid(rt)) };
            let md = rt.ts.method(ctor);
            if md.owner != ty || !md.is_ctor() || md.is_static() || md.check_sig().is_err()
                || md.sig().returns_value() || md.sig().vararg || reflection::contains_generic_parameters(rt, ty)
            {
                return Err(decode::invalid(rt));
            }
            local.push(ty);
            out.push(Record { asm, ctor, blob });
            if first {
                return Ok(out);
            }
        }
        // Only a more derived declaration shadows an inherited attribute.
        // AttributeUsage doesn't eliminate duplicates on one metadata token.
        derived.extend(local);
        current = if inherit { p.parent(rt)? } else { None };
    }
    Ok(out)
}

pub(super) fn known(rt: &mut CilCtx, name: &'static str) -> R<TypeId> {
    let r = rt.ts.known_type(name);
    rt.lift(r)
}

fn filter(rt: &mut CilCtx, value: &Value) -> R<TypeId> {
    if value.is_null() {
        return Err(exception(rt, "System.ArgumentNullException", "Value cannot be null. (Parameter 'attributeType')"));
    }
    rt.type_of_type_object(value).ok_or_else(|| reflection::arg_exception(rt, "Expected a runtime type."))
}

fn instances(rt: &mut CilCtx, this: &Value, filter: Option<TypeId>, inherit: bool) -> R<Value> {
    let entries = records(rt, this, filter, inherit, false)?;
    let elem = match filter {
        Some(ty) if reflection::contains_generic_parameters(rt, ty) => {
            let attr = known(rt, "System.Attribute")?;
            let descriptor = reflection::dispatch_type(rt, ty)?;
            if rt.ts.is_assignable(descriptor, attr) { attr } else { known(rt, "System.Object")? }
        }
        Some(ty) if rt.ts.is_ref_type(ty) => ty,
        _ => known(rt, "System.Object")?,
    };
    let arr = rt.new_array_of(elem, entries.len() as i64)?;
    let Some(storage) = obj_of(&arr) else { return rt.null_ref() };
    for (index, record) in entries.into_iter().enumerate() {
        let item = decode::instantiate(rt, record.asm, record.ctor, &record.blob)?;
        // SAFETY: the matching filter selects a reference element type.
        // arr roots earlier elements while later constructors run.
        unsafe { store_ref_elem(storage, index, &item) };
    }
    Ok(arr)
}

#[lumen_bind::module(name = "attribute_queries")]
pub mod attribute_queries {
    use super::*;

    #[op(rename(cil = "override System.RuntimeType::GetCustomAttributes/1"))]
    pub fn all(rt: &mut CilCtx, this: Value, inherit: i32) -> Result<Value, Value> {
        instances(rt, &this, None, inherit != 0)
    }

    #[op(rename(cil = "override System.RuntimeType::GetCustomAttributes/2"))]
    pub fn matching(rt: &mut CilCtx, this: Value, ty: Value, inherit: i32) -> Result<Value, Value> {
        let f = filter(rt, &ty)?;
        instances(rt, &this, Some(f), inherit != 0)
    }

    #[op(rename(cil = "override System.RuntimeType::IsDefined/2"))]
    pub fn defined(rt: &mut CilCtx, this: Value, ty: Value, inherit: i32) -> Result<bool, Value> {
        let f = filter(rt, &ty)?;
        Ok(!records(rt, &this, Some(f), inherit != 0, true)?.is_empty())
    }

    #[op(rename(cil = "override System.RuntimeType::GetCustomAttributesData()"))]
    pub fn metadata(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let entries = records(rt, &this, None, false, false)?;
        let array = rt.new_ref_array_with("System.Reflection.CustomAttributeData", &entries, |rt, record| {
            data::attribute(rt, record.asm, record.ctor, &record.blob)
        })?;
        let t = known(rt, "System.Reflection.CustomAttributeData")?;
        data::read_only(rt, t, array)
    }
}

pub(super) fn install(table: &mut crate::bind::Table) {
    crate::bind::install::<attribute_queries::Module>(table);
    // All these implementations expose the same ICustomAttributeProvider
    // entry points. Reuse the native wrappers as well as the decoder.
    macro_rules! aliases {
        ($ty:literal, $($method:literal),+) => {
            $(
                let entry = table[concat!("override System.RuntimeType::", $method)];
                table.insert(concat!("override System.Reflection.", $ty, "::", $method), entry);
            )+
        };
    }
    macro_rules! provider {
        ($ty:literal) => {
            aliases!($ty, "GetCustomAttributes/1", "GetCustomAttributes/2", "IsDefined/2", "GetCustomAttributesData()");
        };
    }
    provider!("RuntimeAssembly");
    provider!("RuntimeModule");
    provider!("RuntimePropertyInfo");
    provider!("RuntimeMethodInfo");
    provider!("RuntimeConstructorInfo");
    provider!("RuntimeFieldInfo");
    provider!("ParameterInfo");
    provider!("RuntimeParameterInfo");
}
