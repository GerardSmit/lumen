//! Places in objects of two kinds, each of which has them elsewhere: `base + (cond ? a : b)`. Several pairs
//! that are the same distance apart, either way, take one product of the condition and that distance, and are
//! at a constant offset from the same address.

use super::{const_of, is_truth};
use crate::ir::*;
use lumen_common::fasthash::FastMap;

struct Pair {
    sum: Inst,
    base: Value,
    apart: i64,
    least: i64,
}

pub(super) fn share(f: &mut Function) -> bool {
    f.resolve_aliases();
    let mut chosen: FastMap<Value, (Value, i64, i64)> = FastMap::default();
    for &i in f.layout.iter().flat_map(|b| &f.blocks[b.index()].insts) {
        let InstData::Select { cond, if_true, if_false } = *f.inst(i) else { continue };
        let r = f.results(i)[0];
        if f.value_type(r) != Type::I64 || f.value_type(cond) != Type::I32 || !is_truth(f, cond, 4) {
            continue;
        }
        let (Some(yes), Some(no)) = (const_of(f, if_true), const_of(f, if_false)) else { continue };
        let apart = (yes as i64).wrapping_sub(no as i64);
        if i32::try_from(apart).is_ok() && i32::try_from(no as i64).is_ok() {
            chosen.insert(r, (cond, apart, no as i64));
        }
    }
    let mut found: Vec<((Value, i64), Vec<Pair>)> = Vec::new();
    for &b in f.layout.iter().filter(|b| !f.blocks[b.index()].cold) {
        for &i in &f.blocks[b.index()].insts {
            let InstData::Binary { op: BinaryOp::Iadd, args: [x, y] } = *f.inst(i) else { continue };
            let Some((base, &(cond, apart, least))) = [(x, y), (y, x)].into_iter().find_map(|(base, by)| Some((base, chosen.get(&by)?))) else {
                continue;
            };
            let pair = Pair { sum: i, base, apart, least };
            let apart = apart.wrapping_abs();
            match found.iter_mut().find(|g| g.0 == (cond, apart)) {
                Some(g) => g.1.push(pair),
                None => found.push(((cond, apart), vec![pair])),
            }
        }
    }
    found.retain(|g| g.1.len() > 1);
    let changed = !found.is_empty();
    for ((cond, apart), pairs) in found {
        let ahead = pairs.iter().filter(|p| p.apart > 0).count();
        let apart = if 2 * ahead > pairs.len() { apart } else { apart.wrapping_neg() };
        let wide = f.make_inst(InstData::Convert { op: ConvOp::Uext, to: Type::I64, arg: cond });
        let by = f.make_inst(InstData::Iconst { ty: Type::I64, imm: apart });
        let past = f.make_inst(InstData::Binary { op: BinaryOp::Imul, args: [f.results(wide)[0], f.results(by)[0]] });
        let (b, at) = match f.values[cond.index()].def {
            ValueDef::Param(b, _) => (b, 0),
            ValueDef::Result(i, _) => place_of(f, i).map(|(b, k)| (b, k + 1)).expect("the condition is computed somewhere"),
            _ => unreachable!("aliases are resolved"),
        };
        f.blocks[b.index()].insts.splice(at..at, [wide, by, past]);
        let past = f.results(past)[0];
        for Pair { sum, base, apart: own, least } in pairs {
            let op = if own == apart { BinaryOp::Iadd } else { BinaryOp::Isub };
            let there = f.make_inst(InstData::Binary { op, args: [base, past] });
            let least = f.make_inst(InstData::Iconst { ty: Type::I64, imm: least });
            f.insts[sum.index()] = InstData::Binary { op: BinaryOp::Iadd, args: [f.results(there)[0], f.results(least)[0]] };
            let (b, at) = place_of(f, sum).expect("it was found in a block");
            f.blocks[b.index()].insts.splice(at..at, [there, least]);
        }
    }
    changed
}

fn place_of(f: &Function, i: Inst) -> Option<(Block, usize)> {
    f.layout.iter().find_map(|&b| Some((b, f.blocks[b.index()].insts.iter().position(|&x| x == i)?)))
}
