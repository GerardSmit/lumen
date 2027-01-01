use super::super::memory::Mem;
use super::typed_ops::{kind_arg, storage};
use super::*;
use lumen_common::buffer::ElemKind;

#[cfg_attr(not(feature = "aot-specialize"), inline(never))]
#[cfg_attr(feature = "aot-specialize", inline(always))]
pub(super) fn call(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    use Intrinsic as I;
    match id {
        I::MemNew => {
            let kind = match opt(args, 1) { Some(v) => kind_arg(ctx, v)?, None => ElemKind::U8 };
            let bytes = match usize::try_from(int_arg(ctx, args, 0)?) {
                Ok(n) => n,
                Err(_) => return ctx.raise(abi::BOUNDS),
            };
            let backing = storage(ctx, bytes, ElemKind::U8)?;
            ctx.memory_make(Mem { backing, offset: 0, kind, len: bytes / kind.size(), stored: None })
        }
        I::MemOf => {
            let backing = arg(args, 0);
            let kind = kind_arg(ctx, &arg(args, 2))?;
            if let Some(mut m) = ctx.memory_info(&backing) {
                m.offset = m.offset.saturating_add(ctx.to_int(&arg(args, 1))?);
                m.kind = kind;
                m.len = match opt_int(ctx, args, 4)? {
                    Some(n) => match usize::try_from(n) { Ok(n) => n, Err(_) => return ctx.raise(abi::BOUNDS) },
                    None => usize::MAX,
                };
                return ctx.memory_make(m);
            }
            let stored = match opt(args, 3) { Some(v) => Some(kind_arg(ctx, v)?), None => None };
            let is_buffer = ctx.with_frozen(&backing, <[u8]>::len).is_some();
            if is_buffer == stored.is_some() || (!is_buffer && backing.table_kind().is_none()) { return ctx.raise(TYPE); }
            let len = match opt_int(ctx, args, 4)? {
                Some(n) => match usize::try_from(n) { Ok(n) => n, Err(_) => return ctx.raise(abi::BOUNDS) },
                None => usize::MAX,
            };
            ctx.memory_make(Mem { backing, offset: ctx.to_int(&arg(args, 1))?, kind, len, stored })
        }
        I::MemFromAddress => {
            let address = arg(args, 0);
            let kind = match opt(args, 1) { Some(v) => Some(kind_arg(ctx, v)?), None => None };
            if let Some(mut m) = ctx.memory_info(&address) {
                if let Some(kind) = kind { m = recast(m, kind); }
                return ctx.memory_make(m);
            }
            let Some(stored) = (match opt(args, 2) { Some(v) => Some(kind_arg(ctx, v)?), None => None }) else { return ctx.raise(TYPE) };
            let pair = snapshot(ctx, &address)?;
            let (Some(table), Some(index)) = (pair.first(), pair.get(1).and_then(Value::as_index)) else { return ctx.raise(TYPE) };
            let offset = index.saturating_mul(stored.size() as i64);
            ctx.memory_make(Mem { backing: table.clone(), offset, kind: kind.unwrap_or(stored), len: usize::MAX, stored: Some(stored) })
        }
        I::MemLoad => {
            let kind = kind_arg(ctx, &arg(args, 1))?;
            let Some(m) = ctx.memory_of(&arg(args, 0)) else { return element_address(ctx, &arg(args, 0), None) };
            ctx.memory_load(&m, opt_int(ctx, args, 2)?.unwrap_or(0), kind)
        }
        I::MemStore => {
            let kind = kind_arg(ctx, &arg(args, 1))?;
            let Some(m) = ctx.memory_of(&arg(args, 0)) else {
                element_address(ctx, &arg(args, 0), Some(arg(args, 2)))?;
                return Ok(Value::NIL);
            };
            ctx.memory_store(&m, opt_int(ctx, args, 3)?.unwrap_or(0), kind, &arg(args, 2))?;
            Ok(Value::NIL)
        }
        I::MemCopy => {
            let (target, source) = (memory(ctx, &arg(args, 0))?, memory(ctx, &arg(args, 1))?);
            let bytes = count(ctx, int_arg(ctx, args, 2)?)?;
            let data = ctx.memory_read_bytes(&source, 0, bytes)?;
            ctx.memory_write_bytes(&target, 0, &data)?;
            Ok(Value::NIL)
        }
        I::MemFill => {
            let target = memory(ctx, &arg(args, 0))?;
            let byte = ctx.to_int(&arg(args, 1))? as u8;
            let bytes = count(ctx, int_arg(ctx, args, 2)?)?;
            let mut data = Vec::new();
            reserve(ctx, &mut data, bytes)?;
            data.resize(bytes, byte);
            ctx.memory_write_bytes(&target, 0, &data)?;
            Ok(Value::NIL)
        }
        I::MemCast => {
            let m = memory(ctx, &arg(args, 0))?;
            ctx.memory_make(recast(m, kind_arg(ctx, &arg(args, 1))?))
        }
        _ => ctx.raise(UNSUPPORTED),
    }
}

/// A load or store through an address that is a variable or an element of a list.
fn element_address(ctx: &Context, address: &Value, store: Option<Value>) -> Res<Value> {
    if address.table_kind().is_some() {
        let pair = snapshot(ctx, address)?;
        let (Some(table), Some(key)) = (pair.first(), pair.get(1)) else { return ctx.raise(TYPE) };
        return match store {
            Some(v) => ctx.set(table, key.clone(), v).map(|()| Value::NIL),
            None => ctx.get(table, key),
        };
    }
    match store {
        Some(v) => ctx.write_cell(address, v).map(|()| Value::NIL),
        None => ctx.read_cell(address),
    }
}

fn memory(ctx: &Context, v: &Value) -> Res<Mem> {
    match ctx.memory_of(v) {
        Some(m) => Ok(m),
        None => ctx.detail(TYPE, "not a pointer or buffer"),
    }
}

fn count(ctx: &Context, n: i64) -> Res<usize> {
    match usize::try_from(n) {
        Ok(n) => Ok(n),
        Err(_) => ctx.raise(abi::BOUNDS),
    }
}

fn recast(mut m: Mem, kind: ElemKind) -> Mem {
    if m.bounded() { m.len = m.len.saturating_mul(m.kind.size()) / kind.size(); }
    m.kind = kind;
    m
}
