//! Places the code of a function so that control only goes back in loops.
//!
//! Whatever looks for loops takes a jump back for the end of one, and all code in between for what is in it. A pass
//! that writes new code behind the old one can end up with jumps back that are none. This orders the code by its
//! real loops: each of them is in one piece, with the code before it that leads to it.
use super::{fit::moved, successors, Function, Inst, Op};
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

struct Units {
    /// Where each starts, and the end.
    starts: Vec<usize>,
    /// Where control goes from each. The next one comes last when control falls into it.
    out: Vec<Vec<usize>>,
    /// Where what each does was in the source.
    keys: Vec<usize>,
}

/// Order the code of `f`. The instruction that each one is for tells in `sources` which loops have their test at the
/// end. Code in one of the ranges stays together.
pub(super) fn arrange(f: &mut Function, sources: &[usize], together: &[Range<usize>]) {
    // Control that falls into the handler of the whole function is told apart by where it is.
    if f.frame_handler.is_some() || !f.locals.is_empty() || !f.expects.is_empty() { return; }
    let units = Units::of(f, sources, together);
    let mut set = BTreeSet::new();
    let mut work = vec![0];
    while let Some(u) = work.pop() { if set.insert(u) { work.extend(&units.out[u]); } }
    let mut order = Vec::with_capacity(set.len());
    units.place(&set, &[0], &mut order);
    if order.iter().copied().eq(0..units.out.len()) { return; }
    let count = f.code.len();
    let code: Vec<Inst> = std::mem::take(&mut f.code);
    let mut places = vec![usize::MAX; count + 1];
    for (n, &u) in order.iter().enumerate() {
        let next = order.get(n + 1).map(|&u| units.starts[u]);
        let (start, end) = (units.starts[u], units.starts[u + 1]);
        let whole = together.iter().any(|t| t.contains(&start));
        for (pc, i) in code.iter().enumerate().take(end).skip(start) {
            places[pc] = f.code.len();
            if !(pc + 1 == end && !whole && matches!(i.op, Op::Jump { to } if Some(to) == next)) { f.code.push(i.clone()); }
        }
        let last = &code[end - 1];
        if !last.op.ends() && next != Some(end) { f.code.push(Inst { op: Op::Jump { to: end }, at: last.at, rules: last.rules }); }
    }
    moved(f, &places);
}

impl Units {
    fn of(f: &Function, sources: &[usize], together: &[Range<usize>]) -> Self {
        let mut starts = BTreeSet::from([0, f.code.len()]);
        for (pc, i) in f.code.iter().enumerate() {
            starts.extend(i.op.target());
            if let Op::Enter { handler, .. } = i.op { starts.insert(handler); }
            if i.op.ends() || i.op.target().is_some() { starts.insert(pc + 1); }
        }
        for t in together {
            starts.extend([t.start, t.end]);
            starts.retain(|pc| !(t.start + 1..t.end).contains(pc));
        }
        let starts: Vec<usize> = starts.into_iter().collect();
        let unit = |pc: usize| starts.partition_point(|&s| s <= pc) - 1;
        let out = starts.windows(2).enumerate().map(|(u, w)| {
            let mut out = vec![];
            for (pc, i) in f.code.iter().enumerate().take(w[1]).skip(w[0]) {
                if let Op::Enter { handler, .. } = i.op { out.push(unit(handler)); }
                out.extend(i.op.target().map(unit));
                out.extend(successors(pc, &i.op).filter(|&to| to == pc + 1 && to == w[1]).map(unit));
            }
            out.retain(|&to| to != u);
            out
        }).collect();
        let keys = starts[..starts.len() - 1].iter().map(|&pc| sources[pc]).collect();
        Self { starts, out, keys }
    }

    /// Place the units of `set`, which control enters at `roots`: loops in one piece, and everything else behind all
    /// that leads to it.
    fn place(&self, set: &BTreeSet<usize>, roots: &[usize], order: &mut Vec<usize>) {
        let parts = self.parts(set);
        let of: BTreeMap<usize, usize> = parts.iter().enumerate().flat_map(|(n, part)| part.iter().map(move |&u| (u, n))).collect();
        let (mut seen, mut done) = (vec![false; parts.len()], vec![]);
        // What is visited last comes first.
        for &root in roots {
            let Some(&n) = of.get(&root) else { continue };
            if std::mem::replace(&mut seen[n], true) { continue; }
            let out = |n: usize| -> Vec<usize> { parts[n].iter().flat_map(|&u| &self.out[u]).filter_map(|to| of.get(to).copied()).collect() };
            let mut work = vec![(n, out(n), 0)];
            while let Some((n, to, at)) = work.last_mut() {
                let Some(&next) = to.get(*at) else { done.push(*n); work.pop(); continue };
                *at += 1;
                if !std::mem::replace(&mut seen[next], true) { work.push((next, out(next), 0)); }
            }
        }
        for &n in done.iter().rev() {
            let part = &parts[n];
            if let [only] = part[..] { order.push(only); continue; }
            let mut heads: Vec<usize> = roots.iter().copied().filter(|r| part.contains(r)).collect();
            if heads.is_empty() {
                let inside: BTreeSet<usize> = part.iter().copied().collect();
                heads.extend(set.iter().filter(|u| !inside.contains(u)).flat_map(|&u| &self.out[u]).filter(|to| inside.contains(to)));
            }
            let head = heads.into_iter().min_by_key(|&u| (self.keys[u], u)).unwrap_or(part[0]);
            let rest: BTreeSet<usize> = part.iter().copied().filter(|&u| u != head).collect();
            let last = rest.iter().all(|&u| self.keys[u] < self.keys[head]);
            if !last { order.push(head); }
            self.place(&rest, &self.out[head], order);
            if last { order.push(head); }
        }
    }

    /// The largest parts of `set` in which each unit leads to all others.
    fn parts(&self, set: &BTreeSet<usize>) -> Vec<Vec<usize>> {
        let (mut index, mut low) = (BTreeMap::new(), BTreeMap::new());
        let (mut stack, mut open, mut parts) = (vec![], BTreeSet::new(), vec![]);
        for &root in set {
            if index.contains_key(&root) { continue; }
            let mut work = vec![(root, 0)];
            while let Some(&mut (u, ref mut at)) = work.last_mut() {
                if *at == 0 {
                    let n = index.len();
                    index.insert(u, n);
                    low.insert(u, n);
                    stack.push(u);
                    open.insert(u);
                }
                if let Some(&to) = self.out[u].get(*at) {
                    *at += 1;
                    if !set.contains(&to) { continue; }
                    if !index.contains_key(&to) { work.push((to, 0)); }
                    else if open.contains(&to) { low.insert(u, low[&u].min(index[&to])); }
                    continue;
                }
                work.pop();
                if let Some(&(before, _)) = work.last() { low.insert(before, low[&before].min(low[&u])); }
                if low[&u] != index[&u] { continue; }
                let from = stack.iter().rposition(|&x| x == u).unwrap();
                let part = stack.split_off(from);
                for x in &part { open.remove(x); }
                parts.push(part);
            }
        }
        parts
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{Builder, Const};

    /// Where control goes back, and to where.
    fn back(f: &Function) -> Vec<(usize, usize)> {
        f.code.iter().enumerate().filter_map(|(pc, i)| i.op.target().filter(|&to| to <= pc).map(|to| (pc, to))).collect()
    }

    fn numbers(f: &Function) -> Vec<f64> {
        f.code.iter().filter_map(|i| if let Op::Const { value: Const::Num(n), .. } = i.op { Some(n) } else { None }).collect()
    }

    fn arranged(b: Builder, sources: impl Fn(usize) -> usize, together: &[Range<usize>]) -> Function {
        let mut f = b.finish().unwrap();
        let sources: Vec<usize> = (0..f.code.len()).map(sources).collect();
        arrange(&mut f, &sources, together);
        f
    }

    #[test]
    fn code_behind_the_end_goes_where_control_gets_to_it() {
        let mut b = Builder::new("f", 1);
        let (x, aside, on) = (b.reg(), b.label(), b.label());
        let head = b.here();
        b.branch(0, true, aside);
        b.constant(x, Const::Num(1.0));
        b.bind(on);
        b.constant(x, Const::Num(2.0));
        b.branch(x, true, head);
        b.ret([x]);
        b.bind(aside);
        b.constant(x, Const::Num(3.0));
        b.jump(on);
        let f = arranged(b, |pc| pc, &[]);
        assert_eq!(back(&f).len(), 1, "{:?}", f.code);
        assert_eq!(numbers(&f), [1.0, 3.0, 2.0]);
        assert!(matches!(f.code.last().unwrap().op, Op::Return { .. }));
    }

    #[test]
    fn a_loop_with_its_test_at_the_end_keeps_it_there() {
        let mut b = Builder::new("f", 1);
        let (x, test, aside, on) = (b.reg(), b.label(), b.label(), b.label());
        b.jump(test);
        let body = b.here();
        b.branch(0, true, aside);
        b.bind(on);
        b.constant(x, Const::Num(1.0));
        b.bind(test);
        b.constant(x, Const::Num(2.0));
        b.branch(x, true, body);
        b.ret([x]);
        b.bind(aside);
        b.constant(x, Const::Num(3.0));
        b.jump(on);
        // What is behind the end belongs to the branch.
        let f = arranged(b, |pc| if pc > 5 { 1 } else { pc }, &[]);
        assert_eq!(back(&f).len(), 1, "{:?}", f.code);
        assert_eq!(numbers(&f), [3.0, 1.0, 2.0]);
    }

    #[test]
    fn a_range_stays_together_and_what_nothing_reaches_goes() {
        let mut b = Builder::new("f", 1);
        let (x, far, end) = (b.reg(), b.label(), b.label());
        b.jump(far);
        b.constant(x, Const::Num(9.0));
        b.jump(end);
        b.bind(far);
        b.branch(0, true, end);
        b.constant(x, Const::Num(1.0));
        b.bind(end);
        b.constant(x, Const::Num(2.0));
        b.ret([x]);
        let f = arranged(b, |pc| pc, &[3..6]);
        assert_eq!(numbers(&f), [1.0, 2.0], "{:?}", f.code);
        assert!(matches!(f.code[0].op, Op::Branch { to: 2, .. }), "{:?}", f.code);
    }
}
