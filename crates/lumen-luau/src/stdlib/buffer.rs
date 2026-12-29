//! The `buffer` library (`lbuflib.cpp`) on `lumen_common::buffer` (fixed-size little-endian
//! stores, `MAX_BUFFER_SIZE` = 1 GiB).

use crate::bind::BufArg;
use crate::error::{LResult, LuauError};
use crate::obj::{new_buffer, Obj, ObjKind};
use crate::runtime::LuauCtx;
use crate::value::{Value, Vec3};
use crate::work;
use lumen_common::buffer::{load_f64, store_f64, store_int_wrapping, ByteOrder, ByteStore, ElemKind};
use lumen_vm::heap::Gc;
use lumen_vm::string::ByteStr;
use std::rc::Rc;

pub const MAX_BUFFER_SIZE: usize = 1 << 30;

fn too_big() -> LuauError {
    LuauError::core(format!(
        "memory allocation error: buffer too big (exceeds maximum of {MAX_BUFFER_SIZE} bytes)"
    ))
}

fn oob() -> LuauError {
    LuauError::rt("buffer access out of bounds")
}

fn store(b: &Gc<Obj>) -> Rc<ByteStore> {
    match &b.borrow().kind {
        ObjKind::Buffer(buf) => buf.store.clone(),
        _ => unreachable!(),
    }
}

/// `isoutofbounds`: the offset is reinterpreted as unsigned.
fn check(offset: i32, len: usize, size: u64) -> LResult<usize> {
    if offset as u32 as u64 + size > len as u64 {
        return Err(oob());
    }
    Ok(offset as u32 as usize)
}

fn read(b: &BufArg, offset: i32, kind: ElemKind, size: usize) -> LResult<f64> {
    let s = store(&b.0);
    let at = check(offset, s.len(), size as u64)?;
    let mut tmp = [0u8; 8];
    s.read_at(at, &mut tmp[..size]);
    Ok(load_f64(kind, &tmp[..size], ByteOrder::Little))
}

fn write_int(b: &BufArg, offset: i32, value: u32, kind: ElemKind, size: usize) -> LResult<()> {
    let s = store(&b.0);
    let at = check(offset, s.len(), size as u64)?;
    let mut tmp = [0u8; 8];
    store_int_wrapping(kind, value as i32 as i128, &mut tmp[..size], ByteOrder::Little);
    s.write_at(at, &tmp[..size]);
    Ok(())
}

fn write_float(b: &BufArg, offset: i32, value: f64, kind: ElemKind, size: usize) -> LResult<()> {
    let s = store(&b.0);
    let at = check(offset, s.len(), size as u64)?;
    let mut tmp = [0u8; 8];
    store_f64(kind, value, &mut tmp[..size], ByteOrder::Little);
    s.write_at(at, &tmp[..size]);
    Ok(())
}

fn bits_range(len: usize, bitoffset: f64, bitcount: i32) -> LResult<(usize, usize, u64)> {
    let bitoffset = bitoffset as i64;
    if bitoffset < 0 {
        return Err(oob());
    }
    if bitcount as u32 > 32 {
        return Err(LuauError::rt("bit count is out of range of [0; 32]"));
    }
    if (bitoffset + bitcount as i64) as u64 > len as u64 * 8 {
        return Err(oob());
    }
    let start = (bitoffset / 8) as usize;
    let end = ((bitoffset + bitcount as i64 + 7) / 8) as usize;
    Ok((start, end, (bitoffset & 7) as u64))
}

/// The first `n` components of a vector stored as little-endian `f32`s at `offset` (the rest 0).
fn read_vector(b: &BufArg, offset: i32, n: usize) -> LResult<Vec3> {
    let s = store(&b.0);
    let at = check(offset, s.len(), 4 * n as u64)?;
    let mut tmp = [0u8; 12];
    s.read_at(at, &mut tmp[..4 * n]);
    let c = |i: usize| f32::from_le_bytes([tmp[i * 4], tmp[i * 4 + 1], tmp[i * 4 + 2], tmp[i * 4 + 3]]);
    Ok(Vec3::new(c(0), c(1), c(2)))
}

fn write_vector(b: &BufArg, offset: i32, v: Vec3, n: usize) -> LResult<()> {
    let s = store(&b.0);
    let at = check(offset, s.len(), 4 * n as u64)?;
    let mut tmp = [0u8; 12];
    for (i, c) in v.to_array().iter().enumerate() {
        tmp[i * 4..i * 4 + 4].copy_from_slice(&c.to_le_bytes());
    }
    s.write_at(at, &tmp[..4 * n]);
    Ok(())
}

#[lumen_bind::module(name = "buffer")]
pub mod buffer {
    use super::*;

    #[op(coerce, leaf)]
    pub fn create(rt: &mut LuauCtx, size: i32) -> LResult<Value> {
        if size < 0 {
            return Err(LuauError::rt("invalid argument #1 to 'create' (size)"));
        }
        if size as usize > MAX_BUFFER_SIZE {
            return Err(too_big());
        }
        rt.make_room(size as usize)?;
        Ok(new_buffer(ByteStore::zeroed(size as usize)))
    }

    #[op(coerce)]
    pub fn fromstring(s: &[u8]) -> LResult<Value> {
        if s.len() > MAX_BUFFER_SIZE {
            return Err(too_big());
        }
        Ok(new_buffer(ByteStore::new(s.to_vec())))
    }

    #[op(coerce, leaf)]
    pub fn tostring(rt: &mut LuauCtx, b: BufArg) -> LResult<ByteStr> {
        let bytes = store(&b.0).to_vec();
        work::bytes(bytes.len());
        rt.text(&bytes)
    }

    #[op(coerce)]
    pub fn len(b: BufArg) -> f64 {
        store(&b.0).len() as f64
    }

    #[op(coerce)]
    pub fn readi8(b: BufArg, offset: i32) -> LResult<f64> {
        read(&b, offset, ElemKind::I8, 1)
    }
    #[op(coerce)]
    pub fn readu8(b: BufArg, offset: i32) -> LResult<f64> {
        read(&b, offset, ElemKind::U8, 1)
    }
    #[op(coerce)]
    pub fn readi16(b: BufArg, offset: i32) -> LResult<f64> {
        read(&b, offset, ElemKind::I16, 2)
    }
    #[op(coerce)]
    pub fn readu16(b: BufArg, offset: i32) -> LResult<f64> {
        read(&b, offset, ElemKind::U16, 2)
    }
    #[op(coerce)]
    pub fn readi32(b: BufArg, offset: i32) -> LResult<f64> {
        read(&b, offset, ElemKind::I32, 4)
    }
    #[op(coerce)]
    pub fn readu32(b: BufArg, offset: i32) -> LResult<f64> {
        read(&b, offset, ElemKind::U32, 4)
    }
    #[op(coerce)]
    pub fn readf32(b: BufArg, offset: i32) -> LResult<f64> {
        read(&b, offset, ElemKind::F32, 4)
    }
    #[op(coerce)]
    pub fn readf64(b: BufArg, offset: i32) -> LResult<f64> {
        read(&b, offset, ElemKind::F64, 8)
    }

    #[op(coerce)]
    pub fn writei8(b: BufArg, offset: i32, value: u32) -> LResult<()> {
        write_int(&b, offset, value, ElemKind::I8, 1)
    }
    #[op(coerce)]
    pub fn writeu8(b: BufArg, offset: i32, value: u32) -> LResult<()> {
        write_int(&b, offset, value, ElemKind::U8, 1)
    }
    #[op(coerce)]
    pub fn writei16(b: BufArg, offset: i32, value: u32) -> LResult<()> {
        write_int(&b, offset, value, ElemKind::I16, 2)
    }
    #[op(coerce)]
    pub fn writeu16(b: BufArg, offset: i32, value: u32) -> LResult<()> {
        write_int(&b, offset, value, ElemKind::U16, 2)
    }
    #[op(coerce)]
    pub fn writei32(b: BufArg, offset: i32, value: u32) -> LResult<()> {
        write_int(&b, offset, value, ElemKind::I32, 4)
    }
    #[op(coerce)]
    pub fn writeu32(b: BufArg, offset: i32, value: u32) -> LResult<()> {
        write_int(&b, offset, value, ElemKind::U32, 4)
    }
    #[op(coerce)]
    pub fn writef32(b: BufArg, offset: i32, value: f64) -> LResult<()> {
        write_float(&b, offset, value, ElemKind::F32, 4)
    }
    #[op(coerce)]
    pub fn writef64(b: BufArg, offset: i32, value: f64) -> LResult<()> {
        write_float(&b, offset, value, ElemKind::F64, 8)
    }

    #[op(coerce)]
    pub fn readvectorf32x2(b: BufArg, offset: i32) -> LResult<Vec3> {
        read_vector(&b, offset, 2)
    }

    #[op(coerce)]
    pub fn readvectorf32x3(b: BufArg, offset: i32) -> LResult<Vec3> {
        read_vector(&b, offset, 3)
    }

    #[op(coerce)]
    pub fn writevectorf32x2(b: BufArg, offset: i32, v: Vec3) -> LResult<()> {
        write_vector(&b, offset, v, 2)
    }

    #[op(coerce)]
    pub fn writevectorf32x3(b: BufArg, offset: i32, v: Vec3) -> LResult<()> {
        write_vector(&b, offset, v, 3)
    }

    #[op(coerce, leaf)]
    pub fn readstring(rt: &mut LuauCtx, b: BufArg, offset: i32, count: i32) -> LResult<ByteStr> {
        if count < 0 {
            return Err(LuauError::rt("invalid argument #3 to 'readstring' (size)"));
        }
        let s = store(&b.0);
        let at = check(offset, s.len(), count as u64)?;
        work::bytes(count as usize);
        let mut out = vec![0u8; count as usize];
        s.read_at(at, &mut out);
        rt.text(&out)
    }

    #[op(coerce)]
    pub fn writestring(b: BufArg, offset: i32, value: &[u8], count: Option<i32>) -> LResult<()> {
        let count = count.unwrap_or(value.len() as i32);
        if count < 0 {
            return Err(LuauError::rt("invalid argument #4 to 'writestring' (count)"));
        }
        if count as usize > value.len() {
            return Err(LuauError::rt("string length overflow"));
        }
        let s = store(&b.0);
        let at = check(offset, s.len(), count as u64)?;
        work::bytes(count as usize);
        s.write_at(at, &value[..count as usize]);
        Ok(())
    }

    #[op(coerce)]
    pub fn copy(target: BufArg, toffset: i32, source: BufArg, soffset: Option<i32>, count: Option<i32>) -> LResult<()> {
        let t = store(&target.0);
        let s = store(&source.0);
        let soffset = soffset.unwrap_or(0);
        let size = count.unwrap_or((s.len() as i32).wrapping_sub(soffset));
        if size < 0 {
            return Err(oob());
        }
        let sat = check(soffset, s.len(), size as u64)?;
        let tat = check(toffset, t.len(), size as u64)?;
        work::bytes(size as usize * 2);
        let mut tmp = vec![0u8; size as usize];
        s.read_at(sat, &mut tmp);
        t.write_at(tat, &tmp);
        Ok(())
    }

    #[op(coerce)]
    pub fn fill(b: BufArg, offset: i32, value: u32, count: Option<i32>) -> LResult<()> {
        let s = store(&b.0);
        let size = count.unwrap_or((s.len() as i32).wrapping_sub(offset));
        if size < 0 {
            return Err(oob());
        }
        let at = check(offset, s.len(), size as u64)?;
        work::bytes(size as usize * 2);
        s.write_at(at, &vec![value as u8; size as usize]);
        Ok(())
    }

    #[op(coerce)]
    pub fn readbits(b: BufArg, bitoffset: f64, bitcount: i32) -> LResult<u32> {
        let s = store(&b.0);
        let (start, end, sub) = bits_range(s.len(), bitoffset, bitcount)?;
        let mut tmp = [0u8; 8];
        s.read_at(start, &mut tmp[..end - start]);
        let data = u64::from_le_bytes(tmp);
        let mask = (1u64 << bitcount) - 1;
        Ok(((data >> sub) & mask) as u32)
    }

    #[op(coerce)]
    pub fn writebits(b: BufArg, bitoffset: f64, bitcount: i32, value: u32) -> LResult<()> {
        let s = store(&b.0);
        let (start, end, sub) = bits_range(s.len(), bitoffset, bitcount)?;
        let mut tmp = [0u8; 8];
        s.read_at(start, &mut tmp[..end - start]);
        let mut data = u64::from_le_bytes(tmp);
        let mask = ((1u64 << bitcount) - 1) << sub;
        data = (data & !mask) | ((value as u64) << sub & mask);
        s.write_at(start, &data.to_le_bytes()[..end - start]);
        Ok(())
    }
}
