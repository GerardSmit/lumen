//! Custom attributes and `FieldInfo` over the type table: `RuntimeType.GetField(s)`, `RtFieldInfo`
//! objects for a `FieldId` and `GetCustomAttributes` / `IsDefined` for fields and methods.
//!
//! A custom attribute is rebuilt from its metadata blob (ECMA-335 II.23.3): the constructor
//! arguments (integers, floats, `string` and enums over them) are read by the constructor's
//! signature, then the constructor runs and the named fields and properties are assigned. One
//! `RtFieldInfo` exists per field; the runtime keeps its `FieldId` on the side, so the object's own
//! fields stay unused and its members are replaced by natives over the field descriptor.

use cildec::{TableId, Token};

use super::methodinfo::{set_named, type_display};
use super::reflection::receiver;
use crate::bind::CilCtx;
use crate::generics::GenericArgs;
use crate::metadata::{AsmId, SigType};
use crate::objects::chars_of;
use crate::types::{CallTarget, FieldId, MethodId, TypeId};
use crate::value::Value;

type R<T> = Result<T, Value>;

const IGNORE_CASE: i32 = 1;
const DECLARED_ONLY: i32 = 2;
const INSTANCE: i32 = 4;
const STATIC: i32 = 8;
const PUBLIC: i32 = 16;
const NON_PUBLIC: i32 = 32;

const ACCESS_MASK: u16 = 7;
const ACCESS_PUBLIC: u16 = 6;
const ACCESS_PRIVATE: u16 = 1;

const NAMED_FIELD: u8 = 0x53;

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.bytes.get(self.pos..self.pos.checked_add(n)?)?;
        self.pos += n;
        Some(s)
    }

    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|s| s[0])
    }

    fn u16(&mut self) -> Option<u16> {
        self.take(2).map(|s| u16::from_le_bytes([s[0], s[1]]))
    }

    fn u32(&mut self) -> Option<u32> {
        self.take(4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }

    fn u64(&mut self) -> Option<u64> {
        self.take(8).map(|s| u64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]))
    }

    fn packed_len(&mut self) -> Option<usize> {
        let b0 = self.u8()? as usize;
        if b0 & 0x80 == 0 {
            return Some(b0);
        }
        let b1 = self.u8()? as usize;
        if b0 & 0xC0 == 0x80 {
            return Some(((b0 & 0x3F) << 8) | b1);
        }
        let (b2, b3) = (self.u8()? as usize, self.u8()? as usize);
        Some(((b0 & 0x1F) << 24) | (b1 << 16) | (b2 << 8) | b3)
    }

    /// A `SerString`: `None` for a null string (the outer `Option` is the read failing).
    fn string(&mut self) -> Option<Option<String>> {
        if self.bytes.get(self.pos) == Some(&0xFF) {
            self.pos += 1;
            return Some(None);
        }
        let n = self.packed_len()?;
        self.take(n).map(|s| Some(String::from_utf8_lossy(s).into_owned()))
    }
}

/// The serialised element type tag of a constructor parameter, looking through enums.
fn element_tag(rt: &mut CilCtx, asm: AsmId, t: &SigType) -> Option<u8> {
    Some(match t {
        SigType::Bool => 0x02,
        SigType::Char => 0x03,
        SigType::I1 => 0x04,
        SigType::U1 => 0x05,
        SigType::I2 => 0x06,
        SigType::U2 => 0x07,
        SigType::I4 => 0x08,
        SigType::U4 => 0x09,
        SigType::I8 => 0x0a,
        SigType::U8 => 0x0b,
        SigType::R4 => 0x0c,
        SigType::R8 => 0x0d,
        SigType::String => 0x0e,
        SigType::ValueType(tok) => {
            let under = rt.ts.enum_underlying(asm, *tok)?;
            return element_tag(rt, asm, &under);
        }
        _ => return None,
    })
}

fn read_element(rt: &mut CilCtx, r: &mut Reader, tag: u8) -> R<Option<Value>> {
    Ok(Some(match tag {
        0x02 => match r.u8() {
            Some(b) => Value::bool(b != 0),
            None => return Ok(None),
        },
        0x03 | 0x07 => match r.u16() {
            Some(x) => Value::i4(i32::from(x)),
            None => return Ok(None),
        },
        0x04 => match r.u8() {
            Some(x) => Value::i4(i32::from(x as i8)),
            None => return Ok(None),
        },
        0x05 => match r.u8() {
            Some(x) => Value::i4(i32::from(x)),
            None => return Ok(None),
        },
        0x06 => match r.u16() {
            Some(x) => Value::i4(i32::from(x as i16)),
            None => return Ok(None),
        },
        0x08 | 0x09 => match r.u32() {
            Some(x) => Value::i4(x as i32),
            None => return Ok(None),
        },
        0x0a | 0x0b => match r.u64() {
            Some(x) => Value::I8(x as i64),
            None => return Ok(None),
        },
        0x0c => match r.u32() {
            Some(x) => Value::r4(f32::from_bits(x)),
            None => return Ok(None),
        },
        0x0d => match r.u64() {
            Some(x) => Value::R8(f64::from_bits(x)),
            None => return Ok(None),
        },
        0x0e => match r.string() {
            Some(Some(s)) => rt.new_string(&s)?,
            Some(None) => Value::Null,
            None => return Ok(None),
        },
        _ => return Ok(None),
    }))
}

fn construct(rt: &mut CilCtx, ctor: MethodId, blob: &[u8]) -> R<Value> {
    let (asm, owner, params) = {
        let md = rt.ts.method(ctor);
        (md.asm, md.owner, md.sig().params.clone())
    };
    let mut r = Reader { bytes: blob, pos: 0 };
    if r.u16() != Some(1) {
        return rt.bad_program("malformed custom attribute blob");
    }
    let obj = rt.new_object(owner)?;
    let mut args = vec![obj.clone()];
    for p in &params {
        let Some(tag) = element_tag(rt, asm, p) else { return rt.bad_program("a custom attribute argument of this type is not supported") };
        match read_element(rt, &mut r, tag)? {
            Some(v) => args.push(v),
            None => return rt.bad_program("malformed custom attribute blob"),
        }
    }
    let f = rt.method_value(ctor);
    rt.call_func(f, &args)?;
    let named = r.u16().unwrap_or(0);
    for _ in 0..named {
        let (Some(kind), Some(tag)) = (r.u8(), r.u8()) else { break };
        let Some(Some(name)) = r.string() else { break };
        let Some(v) = read_element(rt, &mut r, tag)? else { return rt.bad_program("a named custom attribute argument of this type is not supported") };
        if kind == NAMED_FIELD {
            set_named(rt, &obj, owner, &name, v)?;
        } else if let Some(setter) = rt.ts.method_named(owner, &format!("set_{name}"), 1) {
            let f = rt.method_value(setter);
            rt.call_func(f, &[obj.clone(), v])?;
        }
    }
    Ok(obj)
}

/// An `object[]` of the custom attributes attached to `parent` of assembly `asm`, only those
/// assignable to `wanted` when given.
pub(super) fn attributes_of(rt: &mut CilCtx, asm: AsmId, parent: Token, wanted: Option<TypeId>) -> R<Value> {
    let a = rt.ts.universe.get(asm).clone();
    let mut out = Vec::new();
    for (ctor_token, blob) in a.attribute_blobs(parent) {
        let ctor = match rt.ts.resolve_callee_in(asm, ctor_token, &GenericArgs::default()) {
            Ok(CallTarget::Method(m)) => m,
            _ => continue,
        };
        let owner = rt.ts.method(ctor).owner;
        if let Some(w) = wanted {
            if !rt.ts.is_assignable(owner, w) {
                continue;
            }
        }
        match construct(rt, ctor, &blob) {
            Ok(v) => out.push(v),
            Err(e) if wanted.is_some() => return Err(e),
            Err(_) => {}
        }
    }
    rt.new_object_array(&out)
}

pub(super) fn field_attributes(rt: &mut CilCtx, f: FieldId, wanted: Option<TypeId>) -> R<Value> {
    let (asm, rid) = {
        let fd = rt.ts.field(f);
        (fd.asm, fd.rid)
    };
    attributes_of(rt, asm, Token::new(TableId::Field, rid), wanted)
}

pub(super) fn method_attributes(rt: &mut CilCtx, m: MethodId, wanted: Option<TypeId>) -> R<Value> {
    let (asm, rid) = {
        let md = rt.ts.method(m);
        (md.asm, md.rid)
    };
    attributes_of(rt, asm, Token::new(TableId::MethodDef, rid), wanted)
}

/// The `RtFieldInfo` of field `f`.
pub(crate) fn field_info(rt: &mut CilCtx, f: FieldId) -> R<Value> {
    if let Some(v) = rt.objs.field_infos.get(&f.0) {
        return Ok(v.clone());
    }
    let ty = rt.ts.known_type("System.Reflection.RtFieldInfo");
    let ty = rt.lift(ty)?;
    let obj = rt.new_object(ty)?;
    rt.objs.field_info_ids.insert(obj.identity(), f);
    rt.objs.field_infos.insert(f.0, obj.clone());
    Ok(obj)
}

fn field_of(rt: &mut CilCtx, this: &Value) -> R<FieldId> {
    match rt.objs.field_info_ids.get(&this.identity()) {
        Some(&f) => Ok(f),
        None => rt.bad_program("not a runtime field"),
    }
}

fn field_matches(rt: &CilCtx, f: FieldId, flags: i32, declared: TypeId) -> bool {
    let fd = rt.ts.field(f);
    if flags & DECLARED_ONLY != 0 && fd.owner != declared {
        return false;
    }
    let public = fd.flags & ACCESS_MASK == ACCESS_PUBLIC;
    if (public && flags & PUBLIC == 0) || (!public && flags & NON_PUBLIC == 0) {
        return false;
    }
    (fd.is_static() && flags & STATIC != 0) || (!fd.is_static() && flags & INSTANCE != 0)
}

/// The fields `flags` selects on `t` and its base classes, most derived first; private fields of
/// base classes are not inherited and a field hides a base field of the same name.
fn selected_fields(rt: &mut CilCtx, t: TypeId, flags: i32) -> Vec<FieldId> {
    let mut out: Vec<FieldId> = Vec::new();
    let mut cur = Some(t);
    while let Some(c) = cur {
        for f in rt.ts.ty(c).fields.clone() {
            if !field_matches(rt, f, flags, t) {
                continue;
            }
            let fd = rt.ts.field(f);
            if c != t && fd.flags & ACCESS_MASK == ACCESS_PRIVATE {
                continue;
            }
            if !out.iter().any(|&o| rt.ts.field(o).name == fd.name) {
                out.push(f);
            }
        }
        if flags & DECLARED_ONLY != 0 {
            break;
        }
        cur = rt.ts.base_of(c);
    }
    out
}

fn field_type(rt: &mut CilCtx, f: FieldId) -> R<TypeId> {
    let (asm, ty) = {
        let fd = rt.ts.field(f);
        (fd.asm, fd.ty.clone())
    };
    let r = rt.ts.type_of_sig_in(asm, &ty, &GenericArgs::default());
    rt.lift(r)
}

#[lumen_bind::module(name = "attributes")]
pub mod attributes {
    use super::*;

    #[op(rename(cil = "override System.RuntimeType::GetField/2"))]
    pub fn get_field(rt: &mut CilCtx, this: Value, name: Value, flags: i32) -> Result<Value, Value> {
        let t = receiver(rt, &this)?;
        let Some(wanted) = chars_of(&name).map(String::from_utf16_lossy) else { return rt.null_ref() };
        for f in selected_fields(rt, t, flags) {
            let n = rt.ts.field(f).name.to_string();
            let same = if flags & IGNORE_CASE != 0 { n.eq_ignore_ascii_case(&wanted) } else { n == wanted };
            if same {
                return field_info(rt, f);
            }
        }
        Ok(Value::Null)
    }

    #[op(rename(cil = "override System.RuntimeType::GetFields/1"))]
    pub fn get_fields(rt: &mut CilCtx, this: Value, flags: i32) -> Result<Value, Value> {
        let t = receiver(rt, &this)?;
        let mut infos = Vec::new();
        for f in selected_fields(rt, t, flags) {
            infos.push(field_info(rt, f)?);
        }
        let et = rt.ts.known_type("System.Reflection.FieldInfo");
        let et = rt.lift(et)?;
        let arr = rt.new_array_of(et, infos.len() as i64)?;
        if let Some(o) = crate::objects::obj_of(&arr) {
            for (i, v) in infos.iter().enumerate() {
                // SAFETY: `i < len` and the elements are references.
                unsafe { crate::objects::store(o.body().add(i * 8), crate::types::Store::Ref, v) };
            }
        }
        Ok(arr)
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
        let f = field_of(rt, &this)?;
        let t = field_type(rt, f)?;
        rt.type_object(t)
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
        declaring_type(rt, this)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeFieldInfo::ToString()"))]
    pub fn to_string(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let f = field_of(rt, &this)?;
        let t = field_type(rt, f)?;
        let text = format!("{} {}", type_display(rt, t), rt.ts.field(f).name);
        rt.new_string(&text)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeFieldInfo::GetCustomAttributes/1"))]
    pub fn custom_attributes_all(rt: &mut CilCtx, this: Value, _inherit: i32) -> Result<Value, Value> {
        let f = field_of(rt, &this)?;
        field_attributes(rt, f, None)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeFieldInfo::GetCustomAttributes/2"))]
    pub fn custom_attributes_of(rt: &mut CilCtx, this: Value, attribute: Value, _inherit: i32) -> Result<Value, Value> {
        let f = field_of(rt, &this)?;
        let Some(w) = rt.type_of_type_object(&attribute) else { return rt.null_ref() };
        field_attributes(rt, f, Some(w))
    }

    #[op(rename(cil = "override System.Reflection.RuntimeFieldInfo::IsDefined/2"))]
    pub fn is_defined(rt: &mut CilCtx, this: Value, attribute: Value, _inherit: i32) -> Result<bool, Value> {
        let f = field_of(rt, &this)?;
        let Some(w) = rt.type_of_type_object(&attribute) else { return rt.null_ref() };
        let found = field_attributes(rt, f, Some(w))?;
        Ok(crate::objects::obj_of(&found).is_some_and(|o| !o.is_empty()))
    }
}

pub fn install(table: &mut crate::bind::Table) {
    crate::bind::install::<attributes::Module>(table);
}
