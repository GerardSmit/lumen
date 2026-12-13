//! `ValueType.Equals` and `ValueType.GetHashCode` over the bytes of a boxed struct: CoreLib's
//! versions walk the fields through reflection, which Lumen has no need for when it knows the
//! layout. A struct without references and floats compares and hashes as raw bytes; otherwise
//! field by field, a reference field through the managed `Equals`/`GetHashCode`.

use crate::bind::CilCtx;
use crate::heap::value_of_word;
use crate::objects::obj_of;
use crate::runtime::Runtime;
use crate::types::{Store, TypeId};
use crate::value::Value;

type R<T> = Result<T, Value>;

struct Field {
    offset: usize,
    store: Store,
    ty: Option<TypeId>,
}

fn instance_fields(rt: &mut Runtime, t: TypeId) -> R<Vec<Field>> {
    let r = rt.ts.ensure_layout(t);
    rt.lift(r)?;
    let ids = rt.ts.ty(t).fields.clone();
    let mut out = Vec::new();
    for f in ids {
        let (offset, store, is_static, asm, sig) = {
            let fd = rt.ts.field(f);
            (fd.offset as usize, fd.store, fd.is_static(), fd.asm, fd.ty.clone())
        };
        if is_static {
            continue;
        }
        let ty = match store {
            Store::Struct => rt.ts.type_of_sig_in(asm, &sig, &crate::generics::GenericArgs::default()).ok(),
            _ => None,
        };
        out.push(Field { offset, store, ty });
    }
    Ok(out)
}

fn bit_comparable(rt: &mut Runtime, t: TypeId) -> R<bool> {
    for f in instance_fields(rt, t)? {
        match f.store {
            Store::Ref | Store::R4 | Store::R8 => return Ok(false),
            Store::Struct => {
                if let Some(ft) = f.ty {
                    if !bit_comparable(rt, ft)? {
                        return Ok(false);
                    }
                }
            }
            _ => {}
        }
    }
    let packed: usize = {
        let mut sum = 0;
        for f in instance_fields(rt, t)? {
            sum += match f.store {
                Store::Struct => f.ty.map_or(0, |ft| rt.ts.ty(ft).obj.size.get() as usize),
                s => s.size(),
            };
        }
        sum
    };
    Ok(packed == rt.ts.ty(t).obj.size.get() as usize)
}

fn word(addr: usize) -> usize {
    // SAFETY: the caller addresses a field of a live struct.
    unsafe { crate::corelib::mem::read::<usize>(addr) }
}

fn refs_equal(rt: &mut Runtime, a: usize, b: usize) -> R<bool> {
    if a == b {
        return Ok(true);
    }
    if a == 0 || b == 0 {
        return Ok(false);
    }
    // SAFETY: both words are counted references held by live structs.
    let (va, vb) = unsafe { (value_of_word(a), value_of_word(b)) };
    let m = rt.corelib_method("System.Object", "Equals", 1)?;
    Ok(matches!(rt.call_virtual(&va, m, &[vb])?, Value::I4(w) if w.0 != 0))
}

fn equal_at(rt: &mut Runtime, t: TypeId, a: usize, b: usize) -> R<bool> {
    for f in instance_fields(rt, t)? {
        let (pa, pb) = (a + f.offset, b + f.offset);
        let same = match f.store {
            Store::Ref => refs_equal(rt, word(pa), word(pb))?,
            Store::R4 => {
                // SAFETY: the field is four bytes of a live struct.
                let (x, y) = unsafe { (crate::corelib::mem::read::<f32>(pa), crate::corelib::mem::read::<f32>(pb)) };
                x == y || (x.is_nan() && y.is_nan())
            }
            Store::R8 => {
                // SAFETY: the field is eight bytes of a live struct.
                let (x, y) = unsafe { (crate::corelib::mem::read::<f64>(pa), crate::corelib::mem::read::<f64>(pb)) };
                x == y || (x.is_nan() && y.is_nan())
            }
            Store::Struct => match f.ty {
                Some(ft) => equal_at(rt, ft, pa, pb)?,
                None => true,
            },
            s => {
                // SAFETY: the field is `s.size()` bytes of a live struct.
                unsafe { crate::corelib::mem::bytes(pa, s.size()) == crate::corelib::mem::bytes(pb, s.size()) }
            }
        };
        if !same {
            return Ok(false);
        }
    }
    Ok(true)
}

fn hash_at(rt: &mut Runtime, t: TypeId, a: usize) -> R<i32> {
    if bit_comparable(rt, t)? {
        let size = rt.ts.ty(t).obj.size.get() as usize;
        // SAFETY: the struct is `size` bytes.
        let bytes = unsafe { crate::corelib::mem::bytes(a, size) };
        let mut h = 0u32;
        for c in bytes.chunks(4) {
            let mut w = [0u8; 4];
            w[..c.len()].copy_from_slice(c);
            h ^= u32::from_le_bytes(w);
        }
        return Ok(h as i32);
    }
    for f in instance_fields(rt, t)? {
        let p = a + f.offset;
        match f.store {
            Store::Ref => {
                let w = word(p);
                if w == 0 {
                    continue;
                }
                // SAFETY: the word is a counted reference held by a live struct.
                let v = unsafe { value_of_word(w) };
                let m = rt.corelib_method("System.Object", "GetHashCode", 0)?;
                return Ok(rt.call_virtual(&v, m, &[])?.as_integer().unwrap_or(0) as i32);
            }
            Store::Struct => {
                if let Some(ft) = f.ty {
                    return hash_at(rt, ft, p);
                }
            }
            Store::R4 => {
                // SAFETY: four bytes of a live struct.
                let x = unsafe { crate::corelib::mem::read::<f32>(p) };
                return Ok(if x == 0.0 { 0 } else { x.to_bits() as i32 });
            }
            Store::R8 => {
                // SAFETY: eight bytes of a live struct.
                let x = unsafe { crate::corelib::mem::read::<f64>(p) };
                let b = if x == 0.0 { 0 } else { x.to_bits() };
                return Ok((b as u32 ^ (b >> 32) as u32) as i32);
            }
            s => {
                // SAFETY: `s.size()` bytes of a live struct.
                let bytes = unsafe { crate::corelib::mem::bytes(p, s.size()) };
                let mut h = 0u32;
                for c in bytes.chunks(4) {
                    let mut w = [0u8; 4];
                    w[..c.len()].copy_from_slice(c);
                    h ^= u32::from_le_bytes(w);
                }
                return Ok(h as i32);
            }
        }
    }
    Ok(0)
}

fn boxed_struct(rt: &mut Runtime, v: &Value) -> R<(TypeId, usize)> {
    match (Runtime::obj_type(v), obj_of(v)) {
        (Some(t), Some(o)) => Ok((t, o.body() as usize)),
        _ => rt.bad_program("ValueType.Equals on something that is not a boxed struct"),
    }
}

#[lumen_bind::module(name = "valuetype")]
pub mod valuetype {
    use super::*;

    #[op(rename(cil = "override System.ValueType::Equals(object)"))]
    pub fn equals(rt: &mut CilCtx, this: Value, obj: Value) -> Result<bool, Value> {
        let (t, a) = boxed_struct(rt, &this)?;
        if obj.is_null() {
            return Ok(false);
        }
        let (u, b) = boxed_struct(rt, &obj)?;
        if t != u {
            return Ok(false);
        }
        equal_at(rt, t, a, b)
    }

    #[op(rename(cil = "override System.ValueType::GetHashCode()"))]
    pub fn get_hash_code(rt: &mut CilCtx, this: Value) -> Result<i32, Value> {
        let (t, a) = boxed_struct(rt, &this)?;
        hash_at(rt, t, a)
    }
}

pub fn install(table: &mut crate::bind::Table) {
    crate::bind::install::<valuetype::Module>(table);
}
