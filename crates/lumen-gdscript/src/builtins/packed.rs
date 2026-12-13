//! Packed arrays (`PackedByteArray` ... `PackedVector4Array`): one method table for all kinds.

use lumen_vm::heap::Gc;

use crate::bind::PackedArg;
use crate::obj::{Obj, PackedData, PackedKind, PackedObj};
use crate::ops::{self, err, R};
use crate::runtime::{GdCtx, Runtime};
use crate::value::{vt, Value};

/// A packed array of `kind` from values (converted as Godot's constructors do).
pub fn from_values(rt: &mut Runtime, kind: PackedKind, items: &[Value]) -> R<PackedObj> {
    let mut p = PackedObj::empty(kind);
    for v in items {
        push(rt, &mut p, v.clone())?;
    }
    Ok(p)
}

fn to_i(v: &Value) -> R<i64> {
    match v {
        Value::Int(i) => Ok(*i),
        Value::Float(f) => Ok(*f as i64),
        Value::Bool(b) => Ok(*b as i64),
        _ => Err(err(format!("Cannot convert {} to int.", v.variant_name()))),
    }
}

fn to_f(v: &Value) -> R<f64> {
    v.as_f64().ok_or_else(|| err(format!("Cannot convert {} to float.", v.variant_name())))
}

fn push(rt: &mut Runtime, p: &mut PackedObj, v: Value) -> R<()> {
    match &mut p.data {
        PackedData::Byte(x) => x.push(to_i(&v)? as u8),
        PackedData::Int32(x) => x.push(to_i(&v)? as i32),
        PackedData::Int64(x) => x.push(to_i(&v)?),
        PackedData::Float32(x) => x.push(to_f(&v)? as f32),
        PackedData::Float64(x) => x.push(to_f(&v)?),
        PackedData::Str(x) => x.push(ops::stringify(rt, &v).into()),
        PackedData::Vals(k, x) => {
            let want = k.host_elem().and_then(vt::by_name).unwrap_or(vt::NIL);
            let v = if v.type_id() == want { v } else { ops::convert_to(rt, &v, want)? };
            x.push(v);
        }
    }
    Ok(())
}

/// `p[i] = v`.
pub fn set(rt: &mut Runtime, g: &Gc<Obj>, i: i64, v: Value) -> R<()> {
    let n = ops::with_packed(g, |p| p.len()) as i64;
    let j = if i < 0 { i + n } else { i };
    if j < 0 || j >= n {
        return Err(err(format!("Out of bounds set index '{i}' (on base: '{}')", ops::with_packed(g, |p| p.kind().name()))));
    }
    let mut tmp = PackedObj::empty(ops::with_packed(g, |p| p.kind()));
    push(rt, &mut tmp, v)?;
    let j = j as usize;
    ops::with_packed_mut(g, |p| match (&mut p.data, tmp.data) {
        (PackedData::Byte(x), PackedData::Byte(y)) => x[j] = y[0],
        (PackedData::Int32(x), PackedData::Int32(y)) => x[j] = y[0],
        (PackedData::Int64(x), PackedData::Int64(y)) => x[j] = y[0],
        (PackedData::Float32(x), PackedData::Float32(y)) => x[j] = y[0],
        (PackedData::Float64(x), PackedData::Float64(y)) => x[j] = y[0],
        (PackedData::Str(x), PackedData::Str(mut y)) => x[j] = y.remove(0),
        (PackedData::Vals(_, x), PackedData::Vals(_, mut y)) => x[j] = y.remove(0),
        _ => {}
    });
    Ok(())
}

fn values(g: &Gc<Obj>) -> Vec<Value> {
    ops::with_packed(g, |p| p.to_values())
}

fn rebuild(rt: &mut Runtime, g: &Gc<Obj>, items: &[Value]) -> R<()> {
    let k = ops::with_packed(g, |p| p.kind());
    let p = from_values(rt, k, items)?;
    ops::with_packed_mut(g, |x| *x = p);
    Ok(())
}

#[lumen_bind::module(name = "PackedArray")]
pub mod packed_methods {
    use super::*;

    #[op]
    pub fn size(p: PackedArg) -> i64 {
        ops::with_packed(&p.0, |x| x.len() as i64)
    }
    #[op]
    pub fn is_empty(p: PackedArg) -> bool {
        ops::with_packed(&p.0, |x| x.is_empty())
    }
    #[op]
    pub fn push_back(rt: &mut GdCtx, p: PackedArg, value: Value) -> R<bool> {
        let mut xs = values(&p.0);
        xs.push(value);
        rebuild(rt, &p.0, &xs)?;
        Ok(false)
    }
    #[op]
    pub fn append(rt: &mut GdCtx, p: PackedArg, value: Value) -> R<bool> {
        push_back(rt, p, value)
    }
    #[op]
    pub fn append_array(rt: &mut GdCtx, p: PackedArg, array: PackedArg) -> R<()> {
        let mut xs = values(&p.0);
        xs.extend(values(&array.0));
        rebuild(rt, &p.0, &xs)
    }
    #[op]
    pub fn get(p: PackedArg, index: i64) -> Value {
        ops::with_packed(&p.0, |x| x.get(index.max(0) as usize)).unwrap_or_default()
    }
    #[op]
    pub fn set(rt: &mut GdCtx, p: PackedArg, index: i64, value: Value) -> R<()> {
        super::set(rt, &p.0, index, value)
    }
    #[op]
    pub fn has(p: PackedArg, value: &Value) -> bool {
        values(&p.0).iter().any(|x| ops::variant_eq(x, value))
    }
    #[op]
    pub fn find(p: PackedArg, value: &Value, #[default(0)] from: i64) -> i64 {
        values(&p.0).iter().enumerate().skip(from.max(0) as usize).find(|(_, x)| ops::variant_eq(x, value)).map_or(-1, |(i, _)| i as i64)
    }
    #[op]
    pub fn count(p: PackedArg, value: &Value) -> i64 {
        values(&p.0).iter().filter(|x| ops::variant_eq(x, value)).count() as i64
    }
    #[op]
    pub fn clear(rt: &mut GdCtx, p: PackedArg) -> R<()> {
        rebuild(rt, &p.0, &[])
    }
    #[op]
    pub fn resize(rt: &mut GdCtx, p: PackedArg, new_size: i64) -> R<i64> {
        let mut xs = values(&p.0);
        let k = ops::with_packed(&p.0, |x| x.kind());
        let fill = match k {
            PackedKind::Float32 | PackedKind::Float64 => Value::Float(0.0),
            PackedKind::Str => Value::str(""),
            k if k.host_elem().is_some() => crate::types::default_value(&crate::types::TypeSpec::Builtin(vt::by_name(k.host_elem().unwrap()).unwrap_or(0))),
            _ => Value::Int(0),
        };
        xs.resize(new_size.max(0) as usize, fill);
        rebuild(rt, &p.0, &xs)?;
        Ok(0)
    }
    #[op]
    pub fn remove_at(rt: &mut GdCtx, p: PackedArg, index: i64) -> R<()> {
        let mut xs = values(&p.0);
        if index >= 0 && (index as usize) < xs.len() {
            xs.remove(index as usize);
        }
        rebuild(rt, &p.0, &xs)
    }
    #[op]
    pub fn insert(rt: &mut GdCtx, p: PackedArg, at_index: i64, value: Value) -> R<i64> {
        let mut xs = values(&p.0);
        let i = (at_index.max(0) as usize).min(xs.len());
        xs.insert(i, value);
        rebuild(rt, &p.0, &xs)?;
        Ok(0)
    }
    #[op]
    pub fn reverse(rt: &mut GdCtx, p: PackedArg) -> R<()> {
        let mut xs = values(&p.0);
        xs.reverse();
        rebuild(rt, &p.0, &xs)
    }
    #[op]
    pub fn sort(rt: &mut GdCtx, p: PackedArg) -> R<()> {
        let mut xs = values(&p.0);
        xs.sort_by(|a, b| match (a.as_f64(), b.as_f64()) {
            (Some(x), Some(y)) => x.partial_cmp(&y).unwrap_or(std::cmp::Ordering::Equal),
            _ => a.as_text().cmp(&b.as_text()),
        });
        rebuild(rt, &p.0, &xs)
    }
    #[op]
    pub fn duplicate(p: PackedArg) -> Value {
        let k = ops::with_packed(&p.0, |x| x.kind());
        let xs = values(&p.0);
        let mut np = PackedObj::empty(k);
        np.data = ops::with_packed(&p.0, |x| match &x.data {
            PackedData::Byte(v) => PackedData::Byte(v.clone()),
            PackedData::Int32(v) => PackedData::Int32(v.clone()),
            PackedData::Int64(v) => PackedData::Int64(v.clone()),
            PackedData::Float32(v) => PackedData::Float32(v.clone()),
            PackedData::Float64(v) => PackedData::Float64(v.clone()),
            PackedData::Str(v) => PackedData::Str(v.clone()),
            PackedData::Vals(k, _) => PackedData::Vals(*k, xs.clone()),
        });
        ops::new_packed(np)
    }
    #[op]
    pub fn slice(rt: &mut GdCtx, p: PackedArg, begin: i64, end: Option<i64>) -> R<Value> {
        let xs = values(&p.0);
        let n = xs.len() as i64;
        let c = |i: i64| (if i < 0 { i + n } else { i }).clamp(0, n) as usize;
        let (b, e) = (c(begin), c(end.unwrap_or(n)));
        let k = ops::with_packed(&p.0, |x| x.kind());
        Ok(ops::new_packed(from_values(rt, k, if b < e { &xs[b..e] } else { &[] })?))
    }
    #[op]
    pub fn to_byte_array(p: PackedArg) -> Value {
        let bytes: Vec<u8> = ops::with_packed(&p.0, |x| match &x.data {
            PackedData::Byte(v) => v.clone(),
            PackedData::Int32(v) => v.iter().flat_map(|i| i.to_le_bytes()).collect(),
            PackedData::Int64(v) => v.iter().flat_map(|i| i.to_le_bytes()).collect(),
            PackedData::Float32(v) => v.iter().flat_map(|i| i.to_le_bytes()).collect(),
            PackedData::Float64(v) => v.iter().flat_map(|i| i.to_le_bytes()).collect(),
            _ => Vec::new(),
        });
        ops::new_packed(PackedObj { data: PackedData::Byte(bytes) })
    }
    #[op]
    pub fn get_string_from_utf8(p: PackedArg) -> String {
        ops::with_packed(&p.0, |x| match &x.data {
            PackedData::Byte(v) => String::from_utf8_lossy(v).into_owned(),
            _ => String::new(),
        })
    }
    #[op]
    pub fn get_string_from_ascii(p: PackedArg) -> String {
        get_string_from_utf8(p)
    }
    #[op]
    pub fn hex_encode(p: PackedArg) -> String {
        ops::with_packed(&p.0, |x| match &x.data {
            PackedData::Byte(v) => v.iter().map(|b| format!("{b:02x}")).collect(),
            _ => String::new(),
        })
    }
    #[op]
    pub fn fill(rt: &mut GdCtx, p: PackedArg, value: Value) -> R<()> {
        let n = ops::with_packed(&p.0, |x| x.len());
        rebuild(rt, &p.0, &vec![value; n])
    }
}

