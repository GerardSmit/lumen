//! Whether a sum of integers and one other number is an integer, found from that number alone.
//!
//! `i + x` is tested by converting it to an integer and back, which waits for the sum and is done
//! for each one. When `x` is an integer of 32 bits the sum is one as well and can be computed as
//! one, and an `x` that a loop does not change is tested once. When it is not, rarely run code
//! tests the sum as before. The low bits of such a sum are found in the same way, also when there are
//! more such numbers in it, or products of them.
use super::integers::{leaf, whole_const, whole_test, Size, SMALL};
use crate::cfg::Cfg;
use crate::ir::*;
use lumen_common::fasthash::FastMap;

/// Operations of a sum looked through, one inside of the other.
const DEPTH: u32 = 3;
/// Tests replaced per function at most.
const MAX_TESTS: usize = 64;

/// What a sum may have in it.
struct Terms {
    /// The numbers that are not known to be integers, and how many there may be.
    others: Vec<Value>,
    limit: usize,
    /// How far from zero a part of it may be.
    most: Size,
    /// Whether it may be a negative zero where the integers give zero.
    unsigned_zero: bool,
}

/// The numbers in the sum `v` that are not known to be integers, into `to`; how far from zero the sum is at
/// most when those are integers of 32 bits. None when it may get too far or has too many of them.
fn terms(f: &Function, cfg: &Cfg, v: Value, depth: u32, to: &mut Terms) -> Option<Size> {
    let v = f.resolve(v);
    if let Some(n) = whole_const(f, v) {
        return Some(n.unsigned_abs().max(1));
    }
    if let ValueDef::Result(i, 0) = f.values[v.index()].def {
        if let Some((_, _, size)) = leaf(f, cfg, i) {
            return Some(size);
        }
        if depth > 0 {
            let before = to.others.len();
            let constant = |v: Value| whole_const(f, f.resolve(v)).is_some();
            let size = match *f.inst(i) {
                InstData::Binary { op: BinaryOp::Fadd | BinaryOp::Fsub, args: [a, b] } => {
                    terms(f, cfg, a, depth - 1, to).and_then(|x| Some(x + terms(f, cfg, b, depth - 1, to)?))
                }
                InstData::Binary { op: BinaryOp::Fmul, args: [a, b] } if to.unsigned_zero || constant(a) || constant(b) => {
                    terms(f, cfg, a, depth - 1, to).and_then(|x| x.checked_mul(terms(f, cfg, b, depth - 1, to)?))
                }
                _ => None,
            };
            if let Some(size) = size.filter(|&n| n <= to.most) {
                return Some(size);
            }
            to.others.truncate(before);
        }
    }
    if !to.others.contains(&v) {
        if to.others.len() == to.limit {
            return None;
        }
        to.others.push(v);
    }
    Some(1 << 31)
}

fn put(f: &mut Function, b: Block, data: InstData) -> Value {
    let i = f.make_inst(data);
    f.blocks[b.index()].insts.push(i);
    f.results(i)[0]
}

/// The sum at the requested width. Every intermediate was exact as a
/// double, so reducing each operation modulo 2^32 gives the same word.
fn compute(f: &mut Function, b: Block, v: Value, others: &[(Value, Value)], ty: Type) -> Value {
    let v = f.resolve(v);
    if let Some(&(_, whole)) = others.iter().find(|o| o.0 == v) {
        return whole;
    }
    if let Some(n) = whole_const(f, v) {
        return put(f, b, super::const_data(ty, n as u64));
    }
    let ValueDef::Result(i, 0) = f.values[v.index()].def else { unreachable!("a sum that was looked at") };
    // terms proved this conversion exact before any edges were split.
    if let InstData::Convert { op, arg, .. } = *f.inst(i) {
        if f.value_type(arg) == ty { return arg; }
        let op = if ty == Type::I32 { ConvOp::Wrap } else if op == ConvOp::FromUint { ConvOp::Uext } else { ConvOp::Sext };
        return put(f, b, InstData::Convert { op, to: ty, arg });
    }
    let InstData::Binary { op, args: [x, y] } = *f.inst(i) else { unreachable!("a sum that was looked at") };
    let args = [x, y].map(|v| compute(f, b, v, others, ty));
    let op = match op {
        BinaryOp::Fadd => BinaryOp::Iadd,
        BinaryOp::Fsub => BinaryOp::Isub,
        _ => BinaryOp::Imul,
    };
    put(f, b, InstData::Binary { op, args })
}

/// Give a join an integer definition when even its full-width readers
/// can use one. The sign of zero matters here, unlike for a low word.
pub(super) fn joined(f: &mut Function, cfg: &Cfg) -> bool {
    let mut values = FastMap::default();
    for &b in &cfg.rpo {
        let Some(t) = f.terminator(b) else { continue };
        for edge in f.inst(t).successors() {
            for &v in &edge.args {
                if f.value_type(v) != Type::F64 || values.contains_key(&v) { continue; }
                let ValueDef::Result(i, 0) = f.values[v.index()].def else { continue };
                match *f.inst(i) {
                    InstData::Binary { op: BinaryOp::Fadd | BinaryOp::Fsub, .. } => {}
                    InstData::Binary { op: BinaryOp::Fmul, args } if args.into_iter().any(|a| whole_const(f, a).is_some_and(|n| n > 0)) => {}
                    _ => continue,
                }
                // Look through just this operation. Its inputs must already
                // be exact conversions or literals, so neither can be -0.
                let mut all = Terms { others: Vec::new(), limit: 0, most: 1 << 53, unsigned_zero: false };
                if let Some(size) = terms(f, cfg, v, 1, &mut all) {
                    values.insert(v, if size < 1 << 31 { Type::I32 } else { Type::I64 });
                }
            }
        }
    }
    if values.is_empty() { return false; }
    for &b in &cfg.rpo {
        if !f.blocks[b.index()].insts.iter().any(|&i| matches!(f.results(i), [v] if values.contains_key(v))) { continue; }
        for i in std::mem::take(&mut f.blocks[b.index()].insts) {
            if let &[v] = f.results(i) {
                if let Some(&ty) = values.get(&v) {
                    let arg = compute(f, b, v, &[], ty);
                    f.insts[i.index()] = InstData::Convert { op: ConvOp::FromSint, to: Type::F64, arg };
                }
            }
            f.blocks[b.index()].insts.push(i);
        }
    }
    true
}

/// How many numbers in the sum `v` were converted from an integer.
fn converted(f: &Function, v: Value, others: &[Value], depth: u32) -> u32 {
    let v = f.resolve(v);
    match f.values[v.index()].def {
        ValueDef::Result(i, 0) if !others.contains(&v) => match *f.inst(i) {
            InstData::Binary { args: [a, b], .. } if depth > 0 => converted(f, a, others, depth - 1) + converted(f, b, others, depth - 1),
            InstData::Convert { .. } => 1,
            _ => 0,
        },
        _ => 0,
    }
}

/// Numbers that are tested for one sum taken for its low bits, at most.
const MAX_OTHERS: usize = 3;

/// `other` as an I32 at the end of `b`, and whether it is one.
fn narrowed(f: &mut Function, b: Block, other: Value) -> (Value, Value) {
    let small = put(f, b, InstData::Convert { op: ConvOp::ToSintAny, to: Type::I32, arg: other });
    let back = put(f, b, InstData::Convert { op: ConvOp::FromSint, to: Type::F64, arg: small });
    (small, put(f, b, InstData::FloatCmp { cc: FloatCC::Eq, args: [back, other] }))
}

/// A choice of encodings often ends in one double, e.g. a signed load,
/// an unsigned load or a float. Pass the word and its validity alongside
/// that double, testing only the paths that actually need a test.
fn from_edges(
    f: &mut Function, cfg: &Cfg, v: Value, depth: u8, known: &mut FastMap<Value, (Value, Value)>,
) -> Option<(Value, Value)> {
    if let Some(&answer) = known.get(&v) { return Some(answer); }
    let ValueDef::Param(b, k) = f.values[v.index()].def else { return None };
    let preds = &cfg.preds[b.index()];
    if depth == 0 || b == f.entry() || preds.len() > 16 { return None; }
    let mut edges = Vec::new();
    for &p in preds {
        if cfg.rpo_index[p.index()] >= cfg.rpo_index[b.index()] { return None; }
        let t = f.terminator(p)?;
        let InstData::Jump { dest } = f.inst(t) else { return None };
        edges.push((p, t, dest.args[k as usize]));
    }
    let mut any = false;
    for &(_, _, a) in &edges {
        any |= f.i32_roundtrip(a, ConvOp::ToInt32Modulo).is_some() || from_edges(f, cfg, a, depth - 1, known).is_some();
    }
    if !any { return None; }
    let pair = (f.append_block_param(b, Type::I32), f.append_block_param(b, Type::I32));
    for (p, t, a) in edges {
        f.blocks[p.index()].insts.pop();
        let (word, valid) = if let Some(&both) = known.get(&a) {
            both
        } else if let Some(x) = f.i32_roundtrip(a, ConvOp::ToInt32Modulo) {
            // The bound used by terms is that of a signed word.
            let ok = if f.exact_i32_source(a).is_some() {
                put(f, p, super::const_data(Type::I32, 1))
            } else {
                let zero = put(f, p, super::const_data(Type::I32, 0));
                put(f, p, InstData::IntCmp { cc: IntCC::Sge, args: [x, zero] })
            };
            (x, ok)
        } else {
            narrowed(f, p, a)
        };
        f.blocks[p.index()].insts.push(t);
        let args = &mut f.insts[t.index()].successor_mut(0).args;
        args.push(word);
        args.push(valid);
    }
    known.insert(v, pair);
    Some(pair)
}

/// Only this reader wants the low word. Keep the original value for any
/// other reader and for the miss if a term turns out to be fractional.
pub(super) fn low_bits(f: &mut Function, cfg_slot: &mut Option<Cfg>) -> bool {
    f.resolve_aliases();
    let cfg = cfg_slot.take().unwrap_or_else(|| Cfg::new(f));
    let mut again = vec![false; f.blocks.len()];
    let mut heads = vec![false; f.blocks.len()];
    for lp in cfg.natural_loops() {
        lp.blocks.iter().for_each(|b| again[b.index()] = true);
        heads[lp.header.index()] = true;
    }
    let mut found: Vec<(Block, Inst, Value, Vec<Value>)> = Vec::new();
    for &b in &cfg.rpo {
        // The last of a block first, so that what is before it stays there.
        for &i in f.blocks[b.index()].insts.iter().rev() {
            let InstData::Convert { op: ConvOp::ToInt32Modulo, to: Type::I32, arg } = *f.inst(i) else { continue };
            let sum = f.resolve(arg);
            let mut all = Terms { others: Vec::new(), limit: MAX_OTHERS, most: 1 << 53, unsigned_zero: true };
            if terms(f, &cfg, sum, DEPTH, &mut all).is_none() {
                continue;
            }
            if all.others.is_empty() {
                found.push((b, i, sum, all.others));
                continue;
            }
            if !again[b.index()] || f.blocks[b.index()].cold { continue; }
            // (Not one that a loop goes on with.)
            let made = |&o: &Value| o != sum && !matches!(f.values[o.index()].def, ValueDef::Param(b, _) if heads[b.index()]);
            if all.others.iter().all(made) && converted(f, sum, &all.others, DEPTH) >= all.others.len().min(2) as u32 {
                found.push((b, i, sum, all.others));
            }
        }
    }
    found.truncate(MAX_TESTS);
    if found.is_empty() {
        *cfg_slot = Some(cfg);
        return false;
    }
    let split = found.iter().any(|(_, _, _, others)| !others.is_empty());
    // Predecessors are still those of cfg until the first diamond is made.
    let mut known = FastMap::default();
    for &other in found.iter().flat_map(|(_, _, _, others)| others) {
        from_edges(f, &cfg, other, 2, &mut known);
    }
    for (block, low, sum, others) in found {
        let insts = &mut f.blocks[block.index()].insts;
        let at = insts.iter().position(|&i| i == low).expect("where it was found");
        let mut after = insts.split_off(at + 1);
        insts.pop();
        if others.is_empty() {
            let word = compute(f, block, sum, &[], Type::I32);
            f.blocks[block.index()].insts.append(&mut after);
            f.replace_uses(f.results(low)[0], word);
            continue;
        }
        let tested: Vec<_> = others.iter().map(|&o| known.get(&o).copied().unwrap_or_else(|| narrowed(f, block, o))).collect();
        let mut is_small = tested[0].1;
        for &(_, ok) in &tested[1..] {
            is_small = put(f, block, InstData::Binary { op: BinaryOp::Band, args: [is_small, ok] });
        }
        let [quick, rare, join] = [(); 3].map(|_| f.create_block());
        let n = f.append_block_param(join, Type::I32);
        let to = |block: Block, args: Vec<Value>| BlockCall { block, args: args.into() };
        put_end(f, block, InstData::Brif { cond: is_small, then: to(quick, vec![]), else_: to(rare, vec![]), odds: Odds::default() });

        let others: Vec<_> = others.into_iter().zip(tested.into_iter().map(|(small, _)| small)).collect();
        let v = compute(f, quick, sum, &others, Type::I32);
        put_end(f, quick, InstData::Jump { dest: to(join, vec![v]) });

        f.blocks[rare.index()].cold = true;
        let v = put(f, rare, InstData::Convert { op: ConvOp::ToInt32Modulo, to: Type::I32, arg: sum });
        put_end(f, rare, InstData::Jump { dest: to(join, vec![v]) });
        f.blocks[join.index()].insts.append(&mut after);
        f.replace_uses(f.results(low)[0], n);

        let at = f.layout.iter().position(|&b| b == block).map_or(f.layout.len(), |k| k + 1);
        f.layout.splice(at..at, [quick, join, rare]);
    }
    f.resolve_aliases();
    if !split { *cfg_slot = Some(cfg); }
    true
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
    let mut all = Terms { others: Vec::new(), limit: 1, most: SMALL, unsigned_zero: false };
    terms(f, cfg, sum, DEPTH, &mut all)?;
    let other = all.others.pop().filter(|&o| o != sum && !counts[o.index()])?;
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
        let (small, is_small) = narrowed(f, block, other);
        let [quick, rare, join] = [(); 3].map(|_| f.create_block());
        let n = f.append_block_param(join, Type::I64);
        let to = |block: Block, args: Vec<Value>| BlockCall { block, args: args.into() };
        put_end(f, block, InstData::Brif { cond: is_small, then: to(quick, vec![]), else_: to(rare, vec![]), odds: Odds::default() });

        let small = put(f, quick, InstData::Convert { op: ConvOp::Sext, to: Type::I64, arg: small });
        let v = compute(f, quick, sum, &[(other, small)], Type::I64);
        put_end(f, quick, InstData::Jump { dest: to(join, vec![v]) });

        f.blocks[rare.index()].cold = true;
        let v = put(f, rare, InstData::Convert { op: ConvOp::ToSintAny, to: Type::I64, arg: sum });
        let back = put(f, rare, InstData::Convert { op: ConvOp::FromSint, to: Type::F64, arg: v });
        let same = put(f, rare, InstData::FloatCmp { cc: FloatCC::Eq, args: [back, sum] });
        let mut ways = f.inst(end).successors().into_iter().cloned().collect::<Vec<_>>();
        let miss = ways.remove(1 - slot);
        let hit = ways.remove(0);
        put_end(f, rare, InstData::Brif { cond: same, then: to(join, vec![v]), else_: miss, odds: Odds::default() });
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
