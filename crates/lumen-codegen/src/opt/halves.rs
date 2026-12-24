//! Sums taken for their low 32 bits alone are computed in an I32, where that spares making an I64 of what
//! they are of.

use super::const_of;
use crate::ir::*;

/// Operations looked through.
const DEPTH: u32 = 4;

pub(super) fn low_sums(f: &mut Function) -> bool {
    f.resolve_aliases();
    let mut uses = vec![0u32; f.values.len()];
    for &i in f.layout.iter().flat_map(|b| &f.blocks[b.index()].insts) {
        f.inst(i).for_each_arg(|a| uses[a.index()] += 1);
    }
    let mut own = vec![false; f.insts.len()];
    let mut changed = false;
    for b in f.layout.clone() {
        let insts = f.blocks[b.index()].insts.clone();
        insts.iter().for_each(|i| own[i.index()] = true);
        let mut out = Vec::with_capacity(insts.len());
        for &i in &insts {
            if let InstData::Convert { op: ConvOp::Wrap, to: Type::I32, arg } = *f.inst(i) {
                let sum = |f: &Function, v: Value| sum_of(f, &uses, &own, v);
                if sum(f, arg).is_some() && spared(f, &uses, &sum, arg, DEPTH) > 0 {
                    let low = compute(f, &sum, arg, DEPTH, &mut out);
                    f.replace_uses(f.results(i)[0], low);
                    changed = true;
                    continue;
                }
            }
            out.push(i);
        }
        f.blocks[b.index()].insts = out.into_iter().collect();
        insts.iter().for_each(|i| own[i.index()] = false);
    }
    if changed {
        f.resolve_aliases();
    }
    changed
}

/// The operation that makes `v` for one use alone, if its low bits are those of the operation on low bits.
/// `own`: what the block has.
fn sum_of(f: &Function, uses: &[u32], own: &[bool], v: Value) -> Option<(BinaryOp, [Value; 2])> {
    let ValueDef::Result(i, 0) = f.values[v.index()].def else { return None };
    match *f.inst(i) {
        InstData::Binary { op: op @ (BinaryOp::Iadd | BinaryOp::Isub | BinaryOp::Band | BinaryOp::Bor | BinaryOp::Bxor), args }
            if uses.get(v.index()) == Some(&1) && own.get(i.index()) == Some(&true) =>
        {
            Some((op, args))
        }
        _ => None,
    }
}

/// The I32 that `v` is made of.
fn half(f: &Function, v: Value) -> Option<Value> {
    match f.def_of(v) {
        Some(&InstData::Convert { op: ConvOp::Sext | ConvOp::Uext, arg, .. }) if f.value_type(arg) == Type::I32 => Some(arg),
        _ => None,
    }
}

/// How many conversions nothing needs any more when the low bits of `v` are computed.
fn spared(f: &Function, uses: &[u32], sum: &impl Fn(&Function, Value) -> Option<(BinaryOp, [Value; 2])>, v: Value, depth: u32) -> u32 {
    match sum(f, v).filter(|_| depth > 0) {
        Some((_, args)) => args.iter().map(|&a| spared(f, uses, sum, a, depth - 1)).sum(),
        None => u32::from(half(f, v).is_some() && uses.get(v.index()) == Some(&1)),
    }
}

/// The low bits of `v`, computed at the end of `out`.
fn compute(f: &mut Function, sum: &impl Fn(&Function, Value) -> Option<(BinaryOp, [Value; 2])>, v: Value, depth: u32, out: &mut Vec<Inst>) -> Value {
    let data = if let Some((op, args)) = sum(f, v).filter(|_| depth > 0) {
        InstData::Binary { op, args: args.map(|a| compute(f, sum, a, depth - 1, out)) }
    } else if let Some(x) = half(f, v) {
        return x;
    } else if let Some(n) = const_of(f, v) {
        InstData::Iconst { ty: Type::I32, imm: i64::from(n as i32) }
    } else {
        InstData::Convert { op: ConvOp::Wrap, to: Type::I32, arg: v }
    };
    let i = f.make_inst(data);
    out.push(i);
    f.results(i)[0]
}
