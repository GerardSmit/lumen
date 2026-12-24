//! Address reasoning shared by load forwarding and loop versioning.
use super::{const_data, const_of, through_memory, Ends, Known};
use crate::ir::*;

/// Peel a bounded chain of constant pointer adjustments. An I32 address
/// is zero-extended *before* applying the memory displacement in the IR
/// interpreter. Folding through a wrapping I32 add would change that order.
pub(crate) fn base_offset(f: &Function, addr: Value) -> (Value, i64) {
    let mut v = f.resolve(addr);
    let mut off = 0i64;
    if f.value_type(v) == Type::I64 {
        for _ in 0..8 {
            let ValueDef::Result(i, 0) = f.values[v.index()].def else {
                break;
            };
            let InstData::Binary { op, args: [a, b] } = *f.inst(i) else {
                break;
            };
            let (base, delta) = match op {
                BinaryOp::Iadd => {
                    if let Some(k) = const_of(f, b) {
                        (a, k as i64)
                    } else if let Some(k) = const_of(f, a) {
                        (b, k as i64)
                    } else {
                        break;
                    }
                }
                BinaryOp::Isub => {
                    let Some(k) = const_of(f, b) else { break };
                    (a, (k as i64).wrapping_neg())
                }
                _ => break,
            };
            off = off.wrapping_add(delta);
            v = f.resolve(base);
        }
    }
    (v, off)
}

/// A tagged cell starts at an offset relative to the access's original
/// pointer. Folding a sub-cell adjustment into that offset could separate
/// the tag from its payload. Keep the original base in that case, also
/// when wrapping would change the residue for a non-power-of-two cell.
pub(crate) fn cell_address(
    addr: Value,
    offset: i64,
    (base, delta): (Value, i64),
    cell: i64,
) -> (Value, i64) {
    if delta != 0 && cell > 1 && (delta % cell != 0 || delta.checked_add(offset).is_none()) {
        (addr, offset)
    } else {
        (base, delta.wrapping_add(offset))
    }
}

pub(crate) fn address(f: &Function, addr: Value, offset: i32, cell: i64) -> (Value, i64) {
    let addr = f.resolve(addr);
    cell_address(addr, offset as i64, base_offset(f, addr), cell)
}

/// Same-base byte ranges, including a tagged store's entire cells. Compare
/// distances in both directions modulo pointer width to account for wrap.
pub(crate) fn disjoint(ty: Type, store: i64, bytes: u32, cell: i64, load: i64, width: u32) -> bool {
    let (start, size) = if cell == 1 {
        (store, bytes as i64)
    } else {
        let prefix = store.rem_euclid(cell);
        let size = (prefix + bytes as i64 + cell - 1) / cell * cell;
        (store.wrapping_sub(prefix), size)
    };
    let mask = crate::eval::norm(ty, u64::MAX);
    (load.wrapping_sub(start) as u64 & mask) >= size as u64
        && (start.wrapping_sub(load) as u64 & mask) >= width as u64
}

/// The value `load`, a load of `kind`, has where a store or load of `held`, which is wider or
/// another type of the same size, left `value` at its address: a value there is, or what `load`
/// becomes.
pub(super) fn narrowed(f: &mut Function, load: Inst, kind: MemKind, held: MemKind, value: Value) -> Option<Value> {
    if matches!((kind, held), (MemKind::I64, MemKind::F64) | (MemKind::F64, MemKind::I64)) {
        let value = f.resolve(value);
        f.insts[load.index()] = match const_of(f, value) {
            Some(bits) => const_data(kind.ty(), bits),
            None => InstData::Convert { op: ConvOp::Bitcast, to: kind.ty(), arg: value },
        };
        return Some(f.results(load)[0]);
    }
    if !matches!(held, MemKind::I32 | MemKind::I64) || matches!(kind, MemKind::F32 | MemKind::F64 | MemKind::V128) || kind.bytes() >= held.bytes() {
        return None;
    }
    let value = f.resolve(value);
    if let Some(bits) = const_of(f, value) {
        f.insts[load.index()] = const_data(kind.ty(), through_memory(kind, bits));
        return Some(f.results(load)[0]);
    }
    let ValueDef::Result(i, 0) = f.values[value.index()].def else { return None };
    let InstData::Convert { op: ConvOp::Uext, arg, .. } = *f.inst(i) else { return None };
    let arg = f.resolve(arg);
    // Whether the value it was widened from is what a load of `kind` makes.
    let ValueDef::Result(from, 0) = f.values[arg.index()].def else { return None };
    matches!(*f.inst(from), InstData::Load { kind: k, .. } if k == kind).then_some(arg)
}

/// Whether [`narrowed`] makes anything of a load of `kind`.
pub(super) fn may_narrow(kind: MemKind) -> bool {
    !matches!(kind, MemKind::F32 | MemKind::V128)
}

/// The kinds of access [`narrowed`] sees through.
pub(super) const WIDE: [MemKind; 3] = [MemKind::I64, MemKind::I32, MemKind::F64];

/// Merge an already available load on a small, acyclic join. Only called for
/// reads before the first possible clobber in this block. Create a parameter
/// on demand, so a join alone never adds register pressure.
pub(super) fn join_value(
    f: &mut Function,
    ends: &Ends,
    preds: &[Block],
    block: Block,
    load: &Known,
) -> Option<Value> {
    let mut args = [load.value; 4];
    for (&p, arg) in preds.iter().zip(&mut args) {
        let fact = ends
            .of(p)
            .iter()
            .find(|e| e.addr == load.addr && e.offset == load.offset && e.kind == load.kind)?;
        *arg = f.resolve(fact.value);
    }
    if args[..preds.len()].iter().all(|&v| v == args[0]) {
        return Some(args[0]);
    }
    let param = f.append_block_param(block, load.kind.ty());
    for (&p, arg) in preds.iter().zip(args) {
        let t = f.terminator(p).unwrap();
        f.insts[t.index()].for_each_successor_mut(|edge| {
            if edge.block == block {
                edge.args.push(arg);
            }
        });
    }
    Some(param)
}

/// A register spill can write the tag, then the payload, then replace
/// the tag. Look only through a short sequence of private stores and
/// pure instructions, stopping even at a non-trapping load. A trap or
/// call could observe the intermediate frame.
pub(super) fn overwritten(
    f: &Function,
    tail: &[Inst],
    kind: MemKind,
    addr: Value,
    offset: i32,
) -> bool {
    for &i in tail.iter().take(6) {
        match *f.inst(i) {
            InstData::Store {
                kind: k,
                addr: p,
                offset: o,
                ..
            } if f.mem_flags(i).writeback => {
                if (kind, addr, offset) == (k, p, o) {
                    return true;
                }
            }
            ref d if d.is_pure() => {}
            _ => break,
        }
    }
    false
}
