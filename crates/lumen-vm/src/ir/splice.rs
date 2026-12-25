//! Puts code in the place of operations: what the passes that spell operations out share.
use super::live::entered;
use super::{fit, Function, Inst, Op, Reg};
use std::collections::BTreeSet;

/// Instructions looked at for what a register holds.
const MOST_BEFORE: usize = 64;

/// Write every operation as those that `each` gives. The target of a branch among them is where it goes, from
/// the first of these: `each` returns the branches with such targets, by their place among these.
pub(super) fn replace_with(f: &mut Function, mut each: impl FnMut(usize, Op, &mut Vec<Op>) -> Vec<(usize, usize)>) {
    let mut places = Vec::with_capacity(f.code.len() + 1);
    let mut code: Vec<Inst> = Vec::with_capacity(f.code.len());
    let (mut ops, mut inner) = (vec![], vec![]);
    for (pc, Inst { op, at, rules }) in std::mem::take(&mut f.code).into_iter().enumerate() {
        let first = code.len();
        places.push(first);
        inner.extend(each(pc, op, &mut ops).into_iter().map(|(branch, to)| (first + branch, first + to)));
        code.extend(ops.drain(..).map(|op| Inst { op, at, rules }));
    }
    places.push(code.len());
    f.code = code;
    fit::moved(f, &places);
    for (branch, to) in inner { if let Some(target) = f.code[branch].op.target_mut() { *target = to; } }
}

pub(super) fn replace(f: &mut Function, mut each: impl FnMut(usize, Op, &mut Vec<Op>)) {
    replace_with(f, |pc, op, out| {
        each(pc, op, out);
        vec![]
    });
}

/// Code for [`replace_with`] with labels in it.
#[derive(Default)]
pub(super) struct Sequence {
    ops: Vec<Op>,
    labels: Vec<usize>,
    branches: Vec<(usize, usize)>,
}

impl Sequence {
    pub fn op(&mut self, op: Op) { self.ops.push(op); }
    pub fn label(&mut self) -> usize {
        self.labels.push(usize::MAX);
        self.labels.len() - 1
    }
    /// The label stands for the next operation, or for what follows the code.
    pub fn bind(&mut self, label: usize) { self.labels[label] = self.ops.len(); }
    /// `op`, a branch, goes to `label`.
    pub fn branch(&mut self, op: Op, label: usize) {
        self.branches.push((self.ops.len(), label));
        self.ops.push(op);
    }
    pub fn jump(&mut self, label: usize) { self.branch(Op::Jump { to: 0 }, label); }
    /// Hand the code over, with its branches and where each goes.
    pub fn finish(self, out: &mut Vec<Op>) -> Vec<(usize, usize)> {
        out.extend(self.ops);
        self.branches.into_iter().map(|(at, label)| (at, self.labels[label])).collect()
    }
}

/// What control can get to other than from the instruction before it.
pub(super) struct Straight { entered: BTreeSet<usize> }

impl Straight {
    pub fn of(f: &Function) -> Self { Self { entered: entered(f) } }

    /// The instruction that made the value that `r` holds before `pc`, and the register it wrote, followed
    /// through copies on the way there without a jump.
    pub fn origin(&self, f: &Function, pc: usize, mut r: Reg) -> Option<(usize, Reg)> {
        for at in (0..pc).rev().take(MOST_BEFORE) {
            if self.entered.contains(&(at + 1)) { return None; }
            let op = &f.code[at].op;
            if op.ends() { return None; }
            if let Op::Copy { dst, src } = *op {
                if dst == r { r = src; }
                continue;
            }
            let mut written = false;
            op.visit(&mut |w, writes| written |= writes && w == r);
            if written { return Some((at, r)); }
        }
        None
    }
}

/// Whether nothing between two instructions writes `r`.
pub(super) fn keeps(f: &Function, after: usize, before: usize, r: Reg) -> bool {
    let mut written = false;
    for i in &f.code[after + 1..before] { i.op.visit(&mut |w, writes| written |= writes && w == r); }
    !written
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{Builder, Const};

    #[test]
    fn code_with_labels_takes_the_place_of_an_operation() {
        let mut b = Builder::new("f", 1);
        let end = b.label();
        b.branch(0, true, end);
        b.set_global("a", 0);
        b.bind(end);
        b.ret([0]);
        let mut f = b.finish().unwrap();
        replace_with(&mut f, |_, op, out| {
            let mut s = Sequence::default();
            if !matches!(op, Op::SetGlobal { .. }) {
                s.op(op);
                return s.finish(out);
            }
            let (again, over) = (s.label(), s.label());
            s.bind(again);
            s.branch(Op::Branch { test: 0, when: true, to: 0 }, over);
            s.op(op);
            s.jump(again);
            s.bind(over);
            s.finish(out)
        });
        let targets: Vec<_> = f.code.iter().map(|i| i.op.target()).collect();
        assert_eq!(targets, [Some(4), Some(4), None, Some(1), None]);
    }

    #[test]
    fn a_value_is_followed_through_copies_but_not_through_a_jump() {
        for joins in [false, true] {
            let mut b = Builder::new("f", 1);
            let (x, y) = (b.reg(), b.reg());
            let on = b.label();
            b.branch(0, true, on);
            if !joins { b.bind(on); }
            b.constant(x, Const::Num(1.0));
            b.copy(y, x);
            if joins { b.bind(on); }
            b.constant(x, Const::Num(2.0));
            b.ret([y]);
            let f = b.finish().unwrap();
            let found = Straight::of(&f).origin(&f, 4, y);
            assert_eq!(found, (!joins).then_some((1, x)));
            assert!(!keeps(&f, 1, 4, x) && keeps(&f, 2, 4, y));
        }
    }
}
