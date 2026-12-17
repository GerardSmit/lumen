//! Decode ECMA-335 II.23.3 once for both attribute activation and metadata.
//! The defining assembly of a serialized type name is the assembly containing
//! the attribute application, which need not contain the constructor.
use super::super::{methodinfo, reflection};
use super::{base_type, exception, field_info, field_type, query::known, CilCtx, FieldId, R, TypeId, TypeKind, Value};
use crate::corelib::mem;
use crate::metadata::{attribute::Reader, AsmId};
use crate::objects::{field_aux, obj_of, write_field};
use crate::types::{type_name, MethodId, Prim, Store};
use std::collections::HashSet;

pub(super) fn invalid(rt: &mut CilCtx) -> Value {
    exception(rt, "System.Reflection.CustomAttributeFormatException", "Invalid custom attribute blob or signature.")
}

pub(super) struct Argument {
    /// Actual serialized type, including the tag inside a boxed object.
    pub ty: TypeId,
    pub body: Body,
}

pub(super) enum Body {
    Scalar(Value),
    Array(Vec<Argument>),
}

enum Destination {
    Field(FieldId),
    Property(MethodId),
}

pub(super) struct Named {
    pub member: Value,
    pub argument: Argument,
    declared: TypeId,
    destination: Destination,
}

pub(super) struct Parsed {
    pub fixed: Vec<Argument>,
    pub named: Vec<Named>,
    types: Vec<TypeId>,
}

fn serialized(rt: &mut CilCtx, asm: AsmId, name: &str) -> R<TypeId> {
    type_name::serialized(&mut rt.ts, asm, name).map_err(|e| exception(rt, "System.TypeLoadException", e))
}

fn encoded_type(rt: &mut CilCtx, asm: AsmId, r: &mut Reader<'_>, depth: u8) -> R<TypeId> {
    use Prim::*;
    const PRIMITIVES: [Prim; 12] = [Bool, Char, I1, U1, I2, U2, I4, U4, I8, U8, R4, R8];
    match r.u8().ok_or_else(|| invalid(rt))? {
        tag @ 0x02..=0x0d => {
            let t = rt.ts.prim_type(PRIMITIVES[(tag - 2) as usize]);
            rt.lift(t)
        }
        0x0e => known(rt, "System.String"),
        0x1d if depth < 32 => {
            let elem = encoded_type(rt, asm, r, depth + 1)?;
            let t = rt.ts.array_type(elem, 0);
            rt.lift(t)
        }
        0x50 => known(rt, "System.Type"),
        0x51 => known(rt, "System.Object"),
        0x55 => {
            let name = r.string().flatten().ok_or_else(|| invalid(rt))?;
            let ty = serialized(rt, asm, name)?;
            if rt.ts.ty(ty).kind != TypeKind::Enum {
                return Err(invalid(rt));
            }
            Ok(ty)
        }
        _ => Err(invalid(rt)),
    }
}

fn primitive(r: &mut Reader<'_>, p: Prim) -> Option<Value> {
    Some(match p {
        Prim::Bool => Value::bool(r.u8()? != 0),
        Prim::Char | Prim::U2 => Value::i4(r.u16()? as i32),
        Prim::I1 => Value::i4(r.u8()? as i8 as i32),
        Prim::U1 => Value::i4(r.u8()? as i32),
        Prim::I2 => Value::i4(r.u16()? as i16 as i32),
        Prim::I4 | Prim::U4 => Value::i4(r.u32()? as i32),
        Prim::I8 | Prim::U8 => Value::I8(r.u64()? as i64),
        Prim::R4 => Value::r4(f32::from_bits(r.u32()?)),
        Prim::R8 => Value::R8(f64::from_bits(r.u64()?)),
        Prim::IntPtr | Prim::UIntPtr => return None,
    })
}

fn read(rt: &mut CilCtx, asm: AsmId, r: &mut Reader<'_>, ty: TypeId, depth: u8) -> R<Argument> {
    if depth > 32 {
        return Err(invalid(rt));
    }
    let body = if let Some(p) = rt.ts.prim_of_type(ty) {
        Body::Scalar(primitive(r, p).ok_or_else(|| invalid(rt))?)
    } else if rt.ts.ty(ty).kind == TypeKind::SzArray {
        let elem = rt.ts.ty(ty).element.ok_or_else(|| invalid(rt))?;
        let n = r.u32().ok_or_else(|| invalid(rt))?;
        if n == u32::MAX {
            Body::Scalar(Value::Null)
        } else {
            // Every element occupies at least one byte, even a null string.
            if n as usize > r.remaining() {
                return Err(invalid(rt));
            }
            let mut values = Vec::new();
            for _ in 0..n {
                values.push(read(rt, asm, r, elem, depth + 1)?);
            }
            Body::Array(values)
        }
    } else if ty == known(rt, "System.Object")? {
        let actual = encoded_type(rt, asm, r, depth)?;
        return read(rt, asm, r, actual, depth + 1);
    } else if ty == known(rt, "System.String")? {
        Body::Scalar(match r.string().ok_or_else(|| invalid(rt))? {
            Some(s) => rt.new_string(s)?,
            None => Value::Null,
        })
    } else if ty == known(rt, "System.Type")? {
        Body::Scalar(match r.string().ok_or_else(|| invalid(rt))? {
            Some(name) => {
                let t = serialized(rt, asm, name)?;
                rt.type_object(t)?
            }
            None => Value::Null,
        })
    } else {
        return Err(invalid(rt));
    };
    Ok(Argument { ty, body })
}

fn named_field(rt: &mut CilCtx, mut owner: TypeId, name: &str, ty: TypeId) -> R<FieldId> {
    let mut seen = HashSet::new();
    while seen.insert(owner) {
        for f in rt.ts.ty(owner).fields.clone() {
            let fd = rt.ts.field(f);
            if &*fd.name == name && fd.flags & 7 == 6 && !fd.is_static() && !fd.is_init_only()
                && !fd.is_literal() && field_type(rt, f)? == ty
            {
                return Ok(f);
            }
        }
        let Some(base) = base_type(rt, owner)? else { break };
        owner = base;
    }
    Err(invalid(rt))
}

pub(super) fn parse(rt: &mut CilCtx, asm: AsmId, ctor: MethodId, blob: &[u8]) -> R<Parsed> {
    let owner = rt.ts.method(ctor).owner;
    // sig_types substitutes the constructor's closed declaring type, so a
    // parameter !0 of an attribute on Generic<int> consumes four bytes.
    let (types, _) = rt.ts.sig_types(ctor, &[]).ok_or_else(|| invalid(rt))?;
    let mut r = Reader::new(blob).ok_or_else(|| invalid(rt))?;
    let mut fixed = Vec::with_capacity(types.len());
    for &ty in &types {
        fixed.push(read(rt, asm, &mut r, ty, 0)?);
    }
    let mut named = Vec::new();
    let mut names = HashSet::new();
    for _ in 0..r.u16().ok_or_else(|| invalid(rt))? {
        let field = r.member_kind().ok_or_else(|| invalid(rt))?;
        let declared = encoded_type(rt, asm, &mut r, 0)?;
        let name = r.string().flatten().ok_or_else(|| invalid(rt))?;
        if !names.insert((field, name)) {
            return Err(invalid(rt));
        }
        let (destination, member) = if field {
            let f = named_field(rt, owner, name, declared)?;
            (Destination::Field(f), field_info(rt, f, owner)?)
        } else {
            let (m, prop) = methodinfo::property::named_setter(rt, owner, name, declared)?.ok_or_else(|| invalid(rt))?;
            (Destination::Property(m), prop)
        };
        let argument = read(rt, asm, &mut r, declared, 0)?;
        named.push(Named { member, argument, declared, destination });
    }
    if !r.is_empty() {
        return Err(invalid(rt));
    }
    Ok(Parsed { fixed, named, types })
}

fn value(rt: &mut CilCtx, arg: &Argument, declared: TypeId) -> R<Value> {
    match &arg.body {
        Body::Scalar(v) if arg.ty != declared && rt.ts.prim_of_type(arg.ty).is_some() => rt.box_value(arg.ty, v),
        Body::Scalar(v) => Ok(v.clone()),
        Body::Array(items) => {
            let elem = rt.ts.ty(arg.ty).element.ok_or_else(|| invalid(rt))?;
            let st = rt.ts.store_of_type(elem);
            let st = rt.lift(st)?;
            let arr = rt.new_array_of(elem, items.len() as i64)?;
            let Some(o) = obj_of(&arr) else { return rt.null_ref() };
            if matches!(st, Store::Struct | Store::Ptr) || o.method_table().component_size() as usize != st.size() {
                return Err(invalid(rt));
            }
            for (i, item) in items.iter().enumerate() {
                let v = value(rt, item, elem)?;
                // SAFETY: the rooted array has exactly items.len() elements of
                // the checked stride. mem::store retains reference elements.
                unsafe { mem::store(o.body() as usize + i * st.size(), st, &v) };
            }
            Ok(arr)
        }
    }
}

pub(super) fn instantiate(rt: &mut CilCtx, asm: AsmId, ctor: MethodId, blob: &[u8]) -> R<Value> {
    let parsed = parse(rt, asm, ctor, blob)?;
    let owner = rt.ts.method(ctor).owner;
    reflection::check_activation(rt, owner, false, false)?;
    if !rt.ts.initialises_lazily(owner) {
        reflection::run_class_init(rt, owner)?;
    }
    let obj = rt.new_object(owner)?;
    let mut args = vec![obj.clone()];
    for (arg, &declared) in parsed.fixed.iter().zip(&parsed.types) {
        args.push(value(rt, arg, declared)?);
    }
    let f = rt.method_value(ctor);
    rt.call_func(f, &args)?;
    for arg in parsed.named {
        let v = value(rt, &arg.argument, arg.declared)?;
        match arg.destination {
            Destination::Field(f) => {
                let fd = rt.ts.field(f);
                let aux = field_aux(8 + fd.offset, fd.store, false).ok_or_else(|| invalid(rt))?;
                let Value::Obj(ref g) = obj else { return rt.null_ref() };
                write_field(g, aux, &v);
            }
            Destination::Property(m) => {
                let f = rt.method_value(m);
                rt.call_func(f, &[obj.clone(), v])?;
            }
        }
    }
    Ok(obj)
}
