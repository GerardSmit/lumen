//! Where a backend makes the constants that a loop needs in registers: once, before the loop.
use crate::cfg::Cfg;
use crate::ir::*;

/// How much more often than the place before it a loop has to run.
const TURNS: f64 = 4.0;

/// By block: the block at whose end to make the constants that it needs in registers. That is before the
/// outermost loop around it in which nothing is called, as few registers last through a call. None where that
/// gains nothing. `often` and `rare` are about each block.
pub(crate) fn places(f: &Function, cfg: &Cfg, often: &[f64], rare: &[bool]) -> Vec<Option<Block>> {
    let mut places = vec![None; f.blocks.len()];
    let calls = |b: &Block| f.blocks[b.index()].insts.iter().any(|&i| matches!(f.inst(i), InstData::Call { .. } | InstData::CallIndirect { .. }));
    // (Loops around others come after them.)
    for lp in cfg.natural_loops() {
        let Some(before) = cfg.idom[lp.header.index()] else { continue };
        let usual = || lp.blocks.iter().filter(|b| !rare[b.index()]);
        if often[lp.header.index()] < TURNS * often[before.index()] || usual().any(calls) {
            continue;
        }
        usual().for_each(|b| places[b.index()] = Some(before));
    }
    places
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FunctionBuilder;

    /// A loop inside of another one, where the outer one calls something if `calls`. Its blocks, and what `places` says.
    fn nested(calls: bool) -> ([Block; 4], Vec<Option<Block>>) {
        let mut f = Function::new("nested", Signature::new(vec![Type::I64], vec![]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let n = b.block_params(entry)[0];
        let (outer, inner, latch, done) = (b.create_block(), b.create_block(), b.create_block(), b.create_block());
        let (i, k) = (b.append_block_param(outer, Type::I64), b.append_block_param(inner, Type::I64));
        let (zero, one) = (b.iconst(Type::I64, 0), b.iconst(Type::I64, 1));
        b.jump(outer, &[zero]);
        b.switch_to_block(outer);
        b.jump(inner, &[zero]);
        b.switch_to_block(inner);
        let more = b.binary(BinaryOp::Iadd, k, one);
        let again = b.icmp(IntCC::Slt, more, n);
        b.brif(again, inner, &[more], latch, &[]);
        b.switch_to_block(latch);
        if calls {
            let callee = b.func.import_function(Signature::new(vec![], vec![]), 0);
            b.call_fn(callee, &[]);
        }
        let next = b.binary(BinaryOp::Iadd, i, one);
        let on = b.icmp(IntCC::Slt, next, n);
        b.brif(on, outer, &[next], done, &[]);
        b.switch_to_block(done);
        b.ret(&[]);
        drop(b);
        let cfg = Cfg::new(&f);
        let rare = vec![false; f.blocks.len()];
        let often = crate::cfg::frequencies(&f, &cfg, |_, _| false);
        ([entry, outer, inner, latch], places(&f, &cfg, &often, &rare))
    }

    #[test]
    fn constants_are_made_before_the_outermost_loop_that_calls_nothing() {
        let ([entry, outer, inner, latch], at) = nested(false);
        for b in [outer, inner, latch] { assert_eq!(at[b.index()], Some(entry)); }
        assert_eq!(at[entry.index()], None);
        let ([_, outer, inner, latch], at) = nested(true);
        assert_eq!(at[inner.index()], Some(outer));
        for b in [outer, latch] { assert_eq!(at[b.index()], None); }
    }
}
