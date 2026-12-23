//! Whether a sum of integers and one other number is an integer, found from that number alone.
//!
//! `i + x` is tested by converting it to an integer and back, which waits for the sum and is done
//! for each one. When `x` is an integer of 32 bits the sum is one as well and can be computed as
//! one, and an `x` that a loop does not change is tested once. When it is not, rarely run code
//! tests the sum as before.
use super::integers::{leaf, whole_const, whole_test, Size, SMALL};
use crate::cfg::Cfg;
use crate::ir::*;

/// Operations of a sum looked through, one inside of the other.
const DEPTH: u32 = 3;
/// Tests replaced per function at most.
const MAX_TESTS: usize = 64;

/// The number in the sum `v` that is not known to be an integer, into `other`; how far from zero
/// the sum is at most when that one is an integer of 32 bits. None when it may get too far or has
/// more of them.
fn terms(f: &Function, cfg: &Cfg, v: Value, depth: u32, other: &mut Option<Value>) -> Option<Size> {
    let v = f.resolve(v);
    if let Some(n) = whole_const(f, v) {
        return Some(n.unsigned_abs().max(1));
    }
    if let ValueDef::Result(i, 0) = f.values[v.index()].def {
        if let Some((_, _, size)) = leaf(f, cfg, i) {
            return Some(size);
        }
        if depth > 0 {
            let before = *other;
            let size = match *f.inst(i) {
                InstData::Binary { op: BinaryOp::Fadd | BinaryOp::Fsub, args: [a, b] } => terms(f, cfg, a, depth - 1, other)
                    .and_then(|x| Some(x + terms(f, cfg, b, depth - 1, other)?)),
                InstData::Binary { op: BinaryOp::Fmul, args: [a, b] } if whole_const(f, f.resolve(a)).is_some() || whole_const(f, f.resolve(b)).is_some() => {
                    terms(f, cfg, a, depth - 1, other).and_then(|x| x.checked_mul(terms(f, cfg, b, depth - 1, other)?))
                }
                _ => None,
            };
            if let Some(size) = size.filter(|&n| n <= SMALL) {
                return Some(size);
            }
            *other = before;
        }
    }
    if other.is_some_and(|o| o != v) {
        return None;
    }
    *other = Some(v);
    Some(1 << 31)
}

fn put(f: &mut Function, b: Block, data: InstData) -> Value {
    let i = f.make_inst(data);
    f.blocks[b.index()].insts.push(i);
    f.results(i)[0]
}

/// The sum `v` in I64, at the end of `b`, where `other` is the integer `whole`.
fn compute(f: &mut Function, cfg: &Cfg, b: Block, v: Value, other: Value, whole: Value) -> Value {
    let v = f.resolve(v);
    if v == other {
        return whole;
    }
    if let Some(n) = whole_const(f, v) {
        return put(f, b, InstData::Iconst { ty: Type::I64, imm: n });
    }
    let ValueDef::Result(i, 0) = f.values[v.index()].def else { unreachable!("a sum that was looked at") };
    if let Some((n, unsigned, _)) = leaf(f, cfg, i) {
        if f.value_type(n) == Type::I64 {
            return n;
        }
        let op = if unsigned { ConvOp::Uext } else { ConvOp::Sext };
        return put(f, b, InstData::Convert { op, to: Type::I64, arg: n });
    }
    let InstData::Binary { op, args: [x, y] } = *f.inst(i) else { unreachable!("a sum that was looked at") };
    let args = [compute(f, cfg, b, x, other, whole), compute(f, cfg, b, y, other, whole)];
    let op = match op {
        BinaryOp::Fadd => BinaryOp::Iadd,
        BinaryOp::Fsub => BinaryOp::Isub,
        _ => BinaryOp::Imul,
    };
    put(f, b, InstData::Binary { op, args })
}

/// A branch on whether a sum is an integer.
struct Test {
    block: Block,
    sum: Value,
    /// The sum as an integer, where it is one.
    whole: Value,
    other: Value,
    /// The successor slot for a sum that is one.
    slot: usize,
}

fn find(f: &Function, cfg: &Cfg, b: Block, counts: &[bool]) -> Option<Test> {
    if f.blocks[b.index()].cold {
        return None;
    }
    let InstData::Brif { cond, .. } = *f.inst(f.terminator(b)?) else { return None };
    let ValueDef::Result(c, 0) = f.values[f.resolve(cond).index()].def else { return None };
    let (sum, holds) = whole_test(f, c)?;
    let InstData::FloatCmp { args, .. } = *f.inst(c) else { return None };
    let source = |v: Value| match f.values[f.resolve(v).index()].def {
        ValueDef::Result(i, 0) => match *f.inst(i) {
            InstData::Convert { op: ConvOp::FromSint, arg, .. } => Some(f.resolve(arg)),
            _ => None,
        },
        _ => None,
    };
    let back = args.into_iter().find(|&v| f.resolve(v) != sum)?;
    let whole = source(back).filter(|&n| f.value_type(n) == Type::I64)?;
    let slot = if holds { 0 } else { 1 };
    let succs = f.inst(f.terminator(b)?).successors();
    let (yes, no) = (succs[slot].block, succs[1 - slot].block);
    if yes == no || cfg.preds[yes.index()].len() != 1 {
        return None;
    }
    let mut other = None;
    terms(f, cfg, sum, DEPTH, &mut other)?;
    let other = other.filter(|&o| o != sum && !counts[o.index()])?;
    Some(Test { block: b, sum, whole, other, slot })
}

/// Test the other number of sums instead of the sums in loops; whether there were any. Those of what a
/// loop counts are left alone unless `all` are asked for, as a counter is best found to be an integer in
/// front of the loop.
pub(super) fn test_terms(f: &mut Function, cfg_slot: &mut Option<Cfg>, all: bool) -> bool {
    f.resolve_aliases();
    let cfg = cfg_slot.take().unwrap_or_else(|| Cfg::new(f));
    let mut again = vec![false; f.blocks.len()];
    let mut counts = vec![false; f.values.len()];
    for lp in cfg.natural_loops() {
        lp.blocks.iter().for_each(|b| again[b.index()] = true);
        if !all {
            f.blocks[lp.header.index()].params.iter().for_each(|p| counts[p.index()] = true);
        }
    }
    let mut tests: Vec<Test> = cfg.rpo.iter().filter(|b| again[b.index()]).filter_map(|&b| find(f, &cfg, b, &counts)).collect();
    tests.truncate(MAX_TESTS);
    if tests.is_empty() {
        *cfg_slot = Some(cfg);
        return false;
    }
    // The blocks made, with the ones they belong to.
    let mut made: Vec<(Block, Block)> = Vec::new();
    for Test { block, sum, whole, other, slot } in tests {
        let end = f.blocks[block.index()].insts.pop().expect("a block ends in a branch");
        let small = put(f, block, InstData::Convert { op: ConvOp::ToSintAny, to: Type::I32, arg: other });
        let back = put(f, block, InstData::Convert { op: ConvOp::FromSint, to: Type::F64, arg: small });
        let is_small = put(f, block, InstData::FloatCmp { cc: FloatCC::Eq, args: [back, other] });
        let [quick, rare, join] = [(); 3].map(|_| f.create_block());
        let n = f.append_block_param(join, Type::I64);
        let to = |block: Block, args: Vec<Value>| BlockCall { block, args: args.into() };
        put_end(f, block, InstData::Brif { cond: is_small, then: to(quick, vec![]), else_: to(rare, vec![]) });

        let small = put(f, quick, InstData::Convert { op: ConvOp::Sext, to: Type::I64, arg: small });
        let v = compute(f, &cfg, quick, sum, other, small);
        put_end(f, quick, InstData::Jump { dest: to(join, vec![v]) });

        f.blocks[rare.index()].cold = true;
        let v = put(f, rare, InstData::Convert { op: ConvOp::ToSintAny, to: Type::I64, arg: sum });
        let back = put(f, rare, InstData::Convert { op: ConvOp::FromSint, to: Type::F64, arg: v });
        let same = put(f, rare, InstData::FloatCmp { cc: FloatCC::Eq, args: [back, sum] });
        let mut ways = f.inst(end).successors().into_iter().cloned().collect::<Vec<_>>();
        let miss = ways.remove(1 - slot);
        let hit = ways.remove(0);
        put_end(f, rare, InstData::Brif { cond: same, then: to(join, vec![v]), else_: miss });
        let first = hit.block;
        put_end(f, join, InstData::Jump { dest: hit });

        let at = f.layout.iter().position(|&b| b == block).map_or(f.layout.len(), |k| k + 1);
        f.layout.splice(at..at, [quick, join, rare]);
        let inside: Vec<Block> = made
            .iter()
            .filter(|(_, of)| cfg.dominates(first, *of))
            .map(|&(b, _)| b)
            .chain(cfg.rpo.iter().copied().filter(|&b| cfg.dominates(first, b)))
            .chain([join])
            .collect();
        for b in inside {
            for k in 0..f.blocks[b.index()].insts.len() {
                let i = f.blocks[b.index()].insts[k];
                if let InstData::Convert { op: ConvOp::ToInt32Modulo, to: Type::I32, arg } = *f.inst(i) {
                    if f.resolve(arg) == sum {
                        f.insts[i.index()] = InstData::Convert { op: ConvOp::Wrap, to: Type::I32, arg: n };
                        continue;
                    }
                }
                f.insts[i.index()].map_args(|a| if a == whole { n } else { a });
            }
        }
        made.extend([quick, rare, join].map(|b| (b, block)));
    }
    true
}

fn put_end(f: &mut Function, b: Block, data: InstData) {
    let i = f.make_inst(data);
    f.blocks[b.index()].insts.push(i);
}
