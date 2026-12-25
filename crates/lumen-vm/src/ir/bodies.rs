//! Puts the code of a function together from its own instructions and copies of the code of others.
use super::encode::regs_mut;
use super::{fit, Function, Inst, Op, Reg, Rules};

#[derive(Default)]
pub(super) struct Splice {
    pub code: Vec<Inst>,
    /// The branches to labels, which get their targets at the end.
    goals: Vec<(usize, usize)>,
    labels: Vec<usize>,
}

impl Splice {
    pub fn label(&mut self) -> usize { self.labels(1) }

    /// The first of `count` labels with consecutive numbers.
    pub fn labels(&mut self, count: usize) -> usize {
        let first = self.labels.len();
        self.labels.resize(first + count, usize::MAX);
        first
    }

    pub fn bind(&mut self, label: usize) { self.labels[label] = self.code.len(); }

    /// The place of a label that is bound.
    #[cfg(feature = "aot-dynamic-lowering")]
    pub fn place(&self, label: usize) -> usize { self.labels[label] }

    /// Add a branch to a label.
    pub fn branch(&mut self, inst: Inst, label: usize) {
        self.goals.push((self.code.len(), label));
        self.code.push(inst);
    }

    /// Add a copy of an instruction of another function. `reg` gives the registers here for those there, and `body`
    /// is the label of the first instruction there, those of the others follow.
    pub fn copy(&mut self, op: &Op, from: &Inst, rules: Option<Rules>, body: usize, reg: &dyn Fn(Reg) -> Reg) {
        let mut op = op.clone();
        regs_mut(&mut op, &mut |r| *r = reg(*r));
        let to = op.target_mut().map(std::mem::take);
        let inst = Inst { op, at: from.at, rules };
        match to { Some(to) => self.branch(inst, body + to), None => self.code.push(inst) }
    }

    /// Give `f` the code. `places` says where each of its old instructions and the end are, which its own branches
    /// still go by.
    pub fn finish(self, f: &mut Function, places: &[usize]) -> Option<()> {
        f.code = self.code;
        fit::moved(f, places);
        for (at, label) in self.goals {
            let to = self.labels[label];
            if to >= f.code.len() { return None; }
            *f.code[at].op.target_mut()? = to;
        }
        Some(())
    }
}
