//! Physical owners reaching a frame write. A slot may be dead as a
//! language value and still owe a release. Track that obligation even
//! across a join that forgot the value's type. The typed body's own
//! analysis can prove more on paths reached only through numeric guards.
use super::{big, ir, Const, Op, Rules};
use std::collections::BTreeSet;

#[derive(Default)]
pub(super) struct Owners {
    words: usize,
    slots: usize,
    before: Vec<u64>,
}

fn set(row: &mut [u64], r: usize, held: bool) {
    if let Some(word) = row.get_mut(r / 64) {
        let mask = 1 << (r % 64);
        if held { *word |= mask; } else { *word &= !mask; }
    }
}

fn held(row: &[u64], r: usize) -> bool {
    row.get(r / 64).is_none_or(|word| word >> (r % 64) & 1 != 0)
}

impl Owners {
    pub(super) fn of(
        m: &ir::Module, f: &ir::Function, types: &ir::infer::Types, ends: &ir::live::Ends,
        alternate: impl Iterator<Item = usize>,
    ) -> Self {
        let words = f.regs.div_ceil(64);
        let len = f.code.len();
        if words == 0 || len == 0 || len.saturating_mul(words) > ir::live::MAX_WORDS { return Self::default(); }
        let mut before = vec![0; len * words];
        let mut row = vec![0; words];
        let mut pending = BTreeSet::from([0]);
        let mut seen = vec![false; len];
        for r in 0..ir::live::inputs(f) { set(&mut before[..words], r, true); }
        // An exception can interrupt an instruction before its last
        // write. Record projections can bypass several intermediate ops.
        // Assume every word is owned on these non-ordinary entries.
        let handlers = f.code.iter().filter_map(|i| match i.op {
            Op::Enter { handler, .. } => Some(handler), _ => None,
        });
        for pc in handlers.chain(f.frame_handler.map(|h| h.at)).chain(alternate).filter(|&pc| pc < len) {
            before[pc * words..(pc + 1) * words].fill(u64::MAX);
            pending.insert(pc);
        }
        let mut fuel = len.saturating_mul(32);
        while let Some(pc) = pending.pop_first() {
            if fuel == 0 { return Self::default(); }
            fuel -= 1;
            seen[pc] = true;
            row.copy_from_slice(&before[pc * words..(pc + 1) * words]);
            let op = &f.code[pc].op;
            match op {
                Op::Copy { dst, src } => {
                    let owner = held(&row, *src);
                    set(&mut row, *dst, owner);
                    // The frame lowering moves last uses, and only
                    // uncounted numbers can take the register-only path.
                    if dst != src && ends.ends(pc, *src) { set(&mut row, *src, false); }
                }
                Op::Const { dst, value } => {
                    let plain = match value {
                        Const::Native(_) => true,
                        Const::Text(s) => s.len() <= super::abi::SHORT_BYTES && s.is_ascii(),
                        Const::Big { .. } => m.rules_at(f, pc).has(Rules::DISTINCT_BIGINTS) && big::literal(value).is_some(),
                        _ => !types.leaves_reference(pc, *dst),
                    };
                    set(&mut row, *dst, !plain);
                }
                Op::Release { src } => set(&mut row, *src, false),
                Op::Clear { first, count } => {
                    for r in *first..first + count { set(&mut row, r, false); }
                }
                Op::Binary { dst, .. } | Op::Increment { dst, .. } | Op::Compare { dst, .. } |
                Op::Negate { dst, .. } | Op::Truth { dst, .. } | Op::Intact { dst, .. } | Op::Invert { dst, .. } | Op::Library { dst, .. } => {
                    set(&mut row, *dst, types.leaves_reference(pc, *dst));
                }
                _ if op.open().1 => row.fill(u64::MAX),
                // In particular do not infer a transfer of the arguments
                // of a call. A cache miss can leave them all in place.
                _ => op.visit(&mut |r, writes| if writes { set(&mut row, r, true); }),
            }
            for to in ir::successors(pc, op).filter(|&to| to < len) {
                let mut changed = !seen[to];
                for (into, &from) in before[to * words..(to + 1) * words].iter_mut().zip(&row) {
                    changed |= from & !*into != 0;
                    *into |= from;
                }
                if changed { pending.insert(to); }
            }
        }
        for (pc, used) in seen.into_iter().enumerate() {
            if !used { before[pc * words..(pc + 1) * words].fill(u64::MAX); }
        }
        Self { words, slots: f.regs, before }
    }

    pub(super) fn vacant(&self, pc: usize, r: u32) -> bool {
        (r as usize) < self.slots && self.before.get(pc * self.words..(pc + 1) * self.words)
            .is_some_and(|row| !held(row, r as usize))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn analyze(b: ir::Builder, alternate: Option<usize>) -> Owners {
        let m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() };
        let f = &m.functions[0];
        Owners::of(&m, f, &ir::infer::module(&m)[0], &ir::live::Ends::of(f), alternate.into_iter())
    }

    #[test]
    fn last_uses_transfer_ownership_but_parameters_and_copies_remain_observable() {
        let mut b = ir::Builder::new("move", 1);
        let (a, c, d) = (b.reg(), b.reg(), b.reg());
        b.copy(a, 0);
        b.copy(c, a);
        b.copy(d, a);
        b.emit(Op::Clear { first: c, count: 2 });
        b.ret([0]);
        let o = analyze(b, None);
        assert!(o.vacant(0, 1));
        assert!(!o.vacant(1, 0));
        assert!(!o.vacant(2, 1) && !o.vacant(2, 2));
        assert!(o.vacant(3, 1));
        assert!(!o.vacant(3, 2) && !o.vacant(3, 3));
        assert!(o.vacant(4, 2) && o.vacant(4, 3));
        assert!(!o.vacant(4, 4), "scratch space has no ownership facts");
    }

    #[test]
    fn backedges_and_nonlocal_entries_do_not_inherit_the_first_path() {
        let build = || {
            let mut b = ir::Builder::new("join", 1);
            let x = b.reg();
            let exit = b.label();
            b.constant(x, Const::Num(2.0));
            let head = b.here();
            b.branch(0, false, exit);
            b.get_global(x, "source");
            b.jump(head);
            b.bind(exit);
            b.emit(Op::Release { src: x });
            b.ret([0]);
            b
        };
        let o = analyze(build(), None);
        assert!(o.vacant(0, 1));
        assert!(!o.vacant(1, 1) && !o.vacant(4, 1));
        assert!(o.vacant(5, 1));
        assert!(!analyze(build(), Some(5)).vacant(5, 1));
    }

    #[test]
    fn landing_pad_can_see_a_previous_owner_even_when_the_normal_exit_is_plain() {
        let mut b = ir::Builder::new("catch", 0);
        let (temp, value) = (b.reg(), b.reg());
        let handler = b.label();
        b.emit(Op::Enter { handler, value, cleanup: false });
        b.get_global(temp, "source");
        b.constant(temp, Const::Nil);
        b.emit(Op::Leave);
        b.ret([temp]);
        b.bind(handler);
        b.ret([value]);
        let o = analyze(b, None);
        assert!(o.vacant(4, 0));
        assert!(!o.vacant(5, 0) && !o.vacant(5, 1));
    }
}
