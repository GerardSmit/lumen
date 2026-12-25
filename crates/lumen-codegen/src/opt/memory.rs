//! Address reasoning shared by load forwarding and loop versioning.
use super::{const_data, const_of, through_memory, Known};
use crate::ir::*;

/// Peel a bounded chain of constant pointer adjustments. An I32 address
/// is zero-extended *before* applying the memory displacement in the IR
/// interpreter. Folding through a wrapping I32 add would change that order.
/// Where words have upper bits that no address has ([`Function::top`]), the offset is
/// that of the lower ones: it tells addresses apart, but does not make one ([`place`] does).
pub(crate) fn base_offset(f: &Function, addr: Value) -> (Value, i64) {
    peeled(f, addr, f.top)
}

fn peeled(f: &Function, addr: Value, top: Option<(u8, u64)>) -> (Value, i64) {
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
                BinaryOp::Band if top.is_some_and(|(by, _)| const_of(f, b) == Some((1 << by) - 1)) => (a, 0),
                _ => break,
            };
            off = off.wrapping_add(delta);
            v = f.resolve(base);
        }
        // Whether the bits above were taken off a word, by a mask or a sum, or `v` never had them.
        if let Some((by, _)) = top {
            let above = 64 - u32::from(by);
            off = off << above >> above;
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

/// [`address`] whose base and offset an access may be made with.
pub(crate) fn place(f: &Function, addr: Value, offset: i32, cell: i64) -> (Value, i64) {
    let addr = f.resolve(addr);
    cell_address(addr, offset as i64, peeled(f, addr, None), cell)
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

/// Whether a store with `flags` to `(addr, offset, kind)` leaves alone what `(addr, offset, kind, class)` of
/// `other` has, both as [`address`] gives them.
pub(super) fn spares(
    f: &Function, flags: &MemFlags, (addr, offset, kind): (Value, i64, MemKind), other: (Value, i64, MemKind, AliasClass),
) -> bool {
    let class = flags.class;
    flags.is_fresh() && other.0 != addr
        || class.is_known() && other.3.is_known() && !class.may_alias(other.3)
        || other.0 == addr && disjoint(f.value_type(addr), offset, kind.bytes(), f.cell(class), other.1, other.2.bytes())
}

/// The value `load`, a load of `kind`, has where a store or load of the kind `held`, which is wider or
/// another type of the same size, left `value`, `past` bytes before its address: a value there is, or
/// what `load` becomes. Behind the first byte only a constant is seen through.
pub(super) fn narrowed(f: &mut Function, load: Inst, kind: MemKind, (held, value): (MemKind, Value), past: u32) -> Option<Value> {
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
        f.insts[load.index()] = const_data(kind.ty(), through_memory(kind, bits >> (8 * past)));
        return Some(f.results(load)[0]);
    }
    if past != 0 {
        return None;
    }
    let ValueDef::Result(i, 0) = f.values[value.index()].def else { return None };
    let InstData::Convert { op: ConvOp::Uext, arg, .. } = *f.inst(i) else { return None };
    let arg = f.resolve(arg);
    // Whether the value it was widened from is what a load of `kind` makes.
    let ValueDef::Result(from, 0) = f.values[arg.index()].def else { return None };
    matches!(*f.inst(from), InstData::Load { kind: k, .. } if k == kind).then_some(arg)
}

/// Load what is only taken for a floating-point number as one, wherever that is not in rare code: that makes
/// its bits of it.
pub(super) fn load_numbers(f: &mut Function) -> bool {
    f.resolve_aliases();
    const NUMBER: u8 = 1;
    const BITS: u8 = 2;
    let mut taken = vec![0u8; f.values.len()];
    for &b in &f.layout {
        let data = &f.blocks[b.index()];
        for &i in &data.insts {
            match *f.inst(i) {
                InstData::Convert { op: ConvOp::Bitcast, to: Type::F64, arg } => taken[arg.index()] |= NUMBER,
                ref d if !data.cold => d.for_each_arg(|a| taken[a.index()] |= BITS),
                _ => {}
            }
        }
    }
    let mut changed = false;
    for at in 0..f.layout.len() {
        let b = f.layout[at];
        let mut k = 0;
        while k < f.blocks[b.index()].insts.len() {
            let i = f.blocks[b.index()].insts[k];
            k += 1;
            let InstData::Load { kind: MemKind::I64, addr, offset } = *f.inst(i) else { continue };
            let bits = f.results(i)[0];
            if f.blocks[b.index()].cold || taken[bits.index()] != NUMBER {
                continue;
            }
            let load = f.make_inst(InstData::Load { kind: MemKind::F64, addr, offset });
            f.copy_inst_meta(i, load);
            let number = f.results(load)[0];
            let back = f.make_inst(InstData::Convert { op: ConvOp::Bitcast, to: Type::I64, arg: number });
            f.blocks[b.index()].insts[k - 1] = load;
            f.blocks[b.index()].insts.insert(k, back);
            f.replace_uses(bits, f.results(back)[0]);
            k += 1;
            changed = true;
        }
    }
    if changed {
        f.resolve_aliases();
        // The bits of the number are the number.
        for at in 0..f.layout.len() {
            let b = f.layout[at];
            for k in 0..f.blocks[b.index()].insts.len() {
                let i = f.blocks[b.index()].insts[k];
                let InstData::Convert { op: ConvOp::Bitcast, to: Type::F64, arg } = *f.inst(i) else { continue };
                let ValueDef::Result(from, 0) = f.values[arg.index()].def else { continue };
                if let InstData::Convert { op: ConvOp::Bitcast, to: Type::I64, arg: number } = *f.inst(from) {
                    if f.value_type(number) == Type::F64 {
                        f.replace_uses(f.results(i)[0], number);
                    }
                }
            }
        }
        f.resolve_aliases();
    }
    changed
}

/// The kinds of access [`narrowed`] sees through.
pub(super) const WIDE: [MemKind; 3] = [MemKind::I64, MemKind::I32, MemKind::F64];

/// The most ways that [`join_value`] merges.
pub(super) const WAYS: usize = 8;

/// Merge an already available load on a small, acyclic join. Only called for
/// reads before the first possible clobber in this block. Create a parameter
/// on demand, so a join alone never adds register pressure. A rare way that only goes there
/// and does not have it reads it itself, like the block would have.
pub(super) fn join_value(
    f: &mut Function,
    ends: &[std::rc::Rc<Vec<Known>>],
    preds: &[Block],
    block: Block,
    inst: Inst,
    load: &Known,
) -> Option<Value> {
    let mut args = [None; WAYS];
    let mut usual = false;
    for (&p, arg) in preds.iter().zip(&mut args) {
        let fact = ends[p.index()]
            .iter()
            .find(|e| f.resolve(e.addr) == load.addr && e.offset == load.offset && e.kind == load.kind);
        *arg = fact.map(|e| f.resolve(e.value));
        let cold = f.blocks[p.index()].cold;
        usual |= arg.is_some() && !cold;
        if arg.is_none() && !(cold && matches!(f.inst(f.terminator(p)?), InstData::Jump { .. })) {
            return None;
        }
    }
    let args = &mut args[..preds.len()];
    if args[0].is_some() && args.iter().all(|&v| v == args[0]) {
        return args[0];
    }
    if args.contains(&None) {
        let offset = i32::try_from(load.offset).ok().filter(|_| usual)?;
        let InstData::Load { addr: own, offset: by, .. } = *f.inst(inst) else { return None };
        // What the address is compared by may be the word that it was taken out of.
        let word = f.top.filter(|_| place(f, own, by, f.cell(load.class)) != (load.addr, load.offset));
        for (&p, arg) in preds.iter().zip(args.iter_mut()).filter(|(_, arg)| arg.is_none()) {
            let mut put = |f: &mut Function, data: InstData| {
                let i = f.make_inst(data);
                let at = f.blocks[p.index()].insts.len() - 1;
                f.blocks[p.index()].insts.insert(at, i);
                i
            };
            let mut addr = load.addr;
            if let Some((bits, _)) = word {
                let mask = put(f, InstData::Iconst { ty: Type::I64, imm: (1 << bits) - 1 });
                let mask = f.results(mask)[0];
                let taken = put(f, InstData::Binary { op: BinaryOp::Band, args: [addr, mask] });
                addr = f.results(taken)[0];
            }
            let i = put(f, InstData::Load { kind: load.kind, addr, offset });
            f.copy_inst_meta(inst, i);
            *arg = Some(f.results(i)[0]);
        }
    }
    let param = f.append_block_param(block, load.kind.ty());
    for (&p, arg) in preds.iter().zip(args.iter().flatten().copied()) {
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
            } if f.mem_flags(i).is_writeback() => {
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
