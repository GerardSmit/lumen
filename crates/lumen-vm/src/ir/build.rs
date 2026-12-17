//! Writes a function one operation at a time.
use super::{Args, Arith, Compare, Const, Function, Inst, Intrinsic, Narrow, Op, Operand, Position, Reg, Results};

/// A place in the code, which may not be known yet.
///
/// While a function is written, every place in it is a label: branch targets, handlers and where a
/// variable is visible. [`Builder::finish`] replaces them with positions.
pub type Label = usize;

pub struct Builder {
    function: Function,
    labels: Vec<Option<usize>>,
    at: Position,
    next: Reg,
}

impl Builder {
    /// A function whose parameters arrive in the registers `0..params`, all of them required.
    pub fn new(name: impl Into<String>, params: usize) -> Self {
        Self {
            function: Function { name: name.into(), params, required: params, regs: params, ..Function::default() },
            labels: vec![],
            at: Position::default(),
            next: params,
        }
    }

    /// Everything about the function but its code.
    pub fn function(&mut self) -> &mut Function { &mut self.function }

    /// A new register.
    pub fn reg(&mut self) -> Reg { self.regs(1) }
    /// The first of `count` new consecutive registers.
    pub fn regs(&mut self, count: usize) -> Reg {
        let first = self.next;
        self.next += count;
        self.function.regs = self.function.regs.max(self.next);
        first
    }
    /// Reuse the registers made since [`Self::mark`], whose values are no longer needed.
    pub fn release(&mut self, mark: Reg) { self.next = mark; }
    pub fn mark(&self) -> Reg { self.next }

    /// Where the next operations come from.
    pub fn at(&mut self, line: u32, column: u16) { self.at = Position { line, column }; }

    pub fn label(&mut self) -> Label { self.labels(1) }
    /// The first of `count` new consecutive labels.
    pub fn labels(&mut self, count: usize) -> Label {
        let first = self.labels.len();
        self.labels.resize(first + count, None);
        first
    }
    /// The label stands for the next operation.
    pub fn bind(&mut self, label: Label) { self.labels[label] = Some(self.function.code.len()); }
    /// A label for the next operation.
    pub fn here(&mut self) -> Label {
        let label = self.label();
        self.bind(label);
        label
    }

    pub fn emit(&mut self, op: Op) { self.function.code.push(Inst { op, at: self.at }); }
    pub fn extend(&mut self, ops: impl IntoIterator<Item = Op>) { ops.into_iter().for_each(|op| self.emit(op)); }

    pub fn constant(&mut self, dst: Reg, value: impl Into<Const>) { self.emit(Op::Const { dst, value: value.into() }); }
    pub fn copy(&mut self, dst: Reg, src: Reg) { if dst != src { self.emit(Op::Copy { dst, src }); } }
    pub fn binary(&mut self, dst: Reg, op: Arith, lhs: Reg, rhs: impl Into<Operand>) {
        self.emit(Op::Binary { dst, op, lhs, rhs: rhs.into(), in_place: false });
    }
    pub fn compare(&mut self, dst: Reg, op: Compare, lhs: Reg, rhs: Reg) { self.emit(Op::Compare { dst, op, lhs, rhs }); }
    pub fn convert(&mut self, dst: Reg, src: Reg, to: u32, narrow: Narrow) { self.emit(Op::Convert { dst, src, to, narrow }); }
    pub fn call(&mut self, dst: Reg, callee: Reg, args: impl Into<Args>) {
        self.emit(Op::Call { callee, receiver: None, args: args.into(), results: Results::one(dst) });
    }
    pub fn library(&mut self, dst: Reg, id: Intrinsic, args: impl Into<Args>) { self.emit(Op::library(dst, id, args)); }
    pub fn get_global(&mut self, dst: Reg, name: impl Into<Const>) { self.emit(Op::GetGlobal { dst, name: name.into(), optional: false }); }
    pub fn set_global(&mut self, name: impl Into<Const>, src: Reg) { self.emit(Op::SetGlobal { name: name.into(), src }); }
    pub fn get_field(&mut self, dst: Reg, on: Reg, name: impl Into<Const>) { self.emit(Op::GetField { dst, on, name: name.into(), called: false }); }
    pub fn set_field(&mut self, on: Reg, name: impl Into<Const>, src: Reg) { self.emit(Op::SetField { on, name: name.into(), src }); }
    /// Raise a runtime error by its code.
    pub fn fail(&mut self, code: u32) { self.emit(Op::Fail { code }); }
    /// Errors continue at `handler`, with the exception in `value`, until [`Self::leave`].
    pub fn enter(&mut self, handler: Label, value: Reg) { self.emit(Op::Enter { handler, value, cleanup: true }); }
    pub fn leave(&mut self) { self.emit(Op::Leave); }
    pub fn jump(&mut self, to: Label) { self.emit(Op::Jump { to }); }
    pub fn branch(&mut self, test: Reg, when: bool, to: Label) { self.emit(Op::Branch { test, when, to }); }
    pub fn branch_nil(&mut self, test: Reg, when: bool, to: Label) { self.emit(Op::BranchNil { test, when, empty: false, to }); }
    pub fn ret(&mut self, values: impl Into<Args>) { self.emit(Op::Return { values: values.into() }); }

    /// Whether control reaches the next operation from the one before it.
    pub fn falls(&self) -> bool { self.function.code.last().is_none_or(|i| !i.op.ends()) }

    /// The function. Where its code can end without a return, it returns nothing.
    pub fn finish(mut self) -> Result<Function, String> {
        let end = self.function.code.len();
        if self.falls() || self.labels.contains(&Some(end)) { self.ret(Args::none()); }
        let regs = &mut self.function.regs;
        for i in &self.function.code { i.op.visit(&mut |r, _| *regs = (*regs).max(r + 1)); }
        let name = &self.function.name;
        let place = |label: Label| self.labels.get(label).copied().flatten().ok_or_else(|| format!("{name}: label {label} has no place"));
        for i in &mut self.function.code {
            if let Some(to) = i.op.target_mut() { *to = place(*to)?; }
        }
        if let Some(h) = &mut self.function.frame_handler { h.at = place(h.at)?; }
        for l in &mut self.function.locals { (l.from, l.to) = (place(l.from)?, place(l.to)?); }
        Ok(self.function)
    }
}
