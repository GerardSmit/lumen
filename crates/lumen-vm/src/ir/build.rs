//! Writes a function one operation at a time.
use super::exits::Exits;
use super::{Args, Arith, Compare, Const, Expected, Function, Inst, Intrinsic, Narrow, Op, Operand, Position, Reg, Results, Rules, Type};

/// A place in the code, which may not be known yet.
///
/// While a function is written, every place in it is a label: branch targets, handlers and where a
/// variable is visible. [`Builder::finish`] replaces them with positions.
pub type Label = usize;

/// How a program names and builds what a native module declares (see [`Builder::bound_module`]).
#[derive(Clone, Copy, Debug)]
pub struct Binding<'a> {
    /// The `lumen_bind` host name whose `only`, `skip` and `rename` lists apply.
    pub host: &'a str,
    /// The kind of table a record comes back as. Value tables hold its fields as their elements,
    /// in declaration order.
    pub records: u32,
    /// Members and record fields are spelled in camelCase.
    pub camel: bool,
    /// Integer results are doubles, and one that a double may not hold exactly is an error.
    pub exact_doubles: bool,
}

pub struct Builder {
    function: Function,
    labels: Vec<Option<usize>>,
    at: Position,
    rules: Option<Rules>,
    next: Reg,
    /// Releases give out no register below this one.
    floor: Reg,
    /// What a jump out of the place being written passes.
    pub(super) exits: Exits,
}

impl Builder {
    /// A function whose parameters arrive in the registers `0..params`, all of them required.
    pub fn new(name: impl Into<String>, params: usize) -> Self {
        Self {
            function: Function { name: name.into(), params, required: params, regs: params, ..Function::default() },
            labels: vec![],
            at: Position::default(),
            rules: None,
            next: params,
            floor: 0,
            exits: Exits::default(),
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
    /// A register nothing else in the function uses: none was given out before, and releases do
    /// not give it out again.
    pub fn kept(&mut self) -> Reg {
        let r = self.function.regs.max(self.next);
        self.floor = r + 1;
        self.next = self.floor;
        self.function.regs = self.next;
        r
    }
    /// Reuse the registers made since [`Self::mark`], whose values are no longer needed.
    pub fn release(&mut self, mark: Reg) { self.next = mark.max(self.floor); }
    pub fn mark(&self) -> Reg { self.next }

    /// Where the next operations come from.
    pub fn at(&mut self, line: u32, column: u16) { self.at = Position { line, column }; }
    /// The rules of the next operations, or None for those of the function.
    pub fn rules(&mut self, rules: Option<Rules>) { self.rules = rules; }

    pub fn label(&mut self) -> Label { self.labels(1) }
    /// The first of `count` new consecutive labels.
    pub fn labels(&mut self, count: usize) -> Label {
        let first = self.labels.len();
        self.labels.resize(first + count, None);
        first
    }
    /// The label stands for the next operation.
    pub fn bind(&mut self, label: Label) { self.labels[label] = Some(self.function.code.len()); }
    /// A label for the first operation.
    pub fn start(&mut self) -> Label {
        let label = self.label();
        self.labels[label] = Some(0);
        label
    }
    /// A label for the next operation.
    pub fn here(&mut self) -> Label {
        let label = self.label();
        self.bind(label);
        label
    }

    pub fn emit(&mut self, op: Op) { self.function.code.push(Inst { op, at: self.at, rules: self.rules }); }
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
    /// `dst =` the native module `name` the embedder registered, built as `binding` says, or NIL
    /// when it has none (see [`Intrinsic::BoundModule`]).
    pub fn bound_module(&mut self, dst: Reg, name: &str, binding: Binding<'_>) {
        let named = self.reg();
        self.constant(named, Const::text(name));
        self.bound_module_of(dst, named, binding);
    }
    /// [`Self::bound_module`] for the name register `name` holds.
    pub fn bound_module_of(&mut self, dst: Reg, name: Reg, binding: Binding<'_>) {
        let at = self.regs(5);
        self.copy(at, name);
        self.constant(at + 1, Const::text(binding.host));
        self.constant(at + 2, Const::Int(i64::from(binding.records)));
        self.constant(at + 3, Const::Bool(binding.camel));
        self.constant(at + 4, Const::Bool(binding.exact_doubles));
        self.library(dst, Intrinsic::BoundModule, [at, at + 1, at + 2, at + 3, at + 4]);
    }
    pub fn library(&mut self, dst: Reg, id: Intrinsic, args: impl Into<Args>) { self.emit(Op::library(dst, id, args)); }
    pub fn get_global(&mut self, dst: Reg, name: impl Into<Const>) { self.emit(Op::GetGlobal { dst, name: name.into(), optional: false }); }
    pub fn set_global(&mut self, name: impl Into<Const>, src: Reg) { self.emit(Op::SetGlobal { name: name.into(), src }); }
    pub fn get_field(&mut self, dst: Reg, on: Reg, name: impl Into<Const>) { self.emit(Op::GetField { dst, on, name: name.into(), called: false }); }
    pub fn set_field(&mut self, on: Reg, name: impl Into<Const>, src: Reg) { self.emit(Op::SetField { on, name: name.into(), src }); }
    /// Raise a runtime error by its code.
    pub fn check_set(&mut self, src: Reg, name: &str) { self.emit(Op::CheckSet { src, name: Const::text(name) }); }
    pub fn fail(&mut self, code: u32) { self.emit(Op::Fail { code }); }
    /// Errors continue at `handler`, with the exception in `value`, until [`Self::leave`].
    pub fn enter(&mut self, handler: Label, value: Reg) { self.emit(Op::Enter { handler, value, cleanup: true }); }
    /// From here on, the value in `reg` has this type. `proven` promises it, otherwise it is checked.
    pub fn typed(&mut self, reg: Reg, ty: Type, proven: bool) { self.emit(Op::Typed { reg, ty, proven }); }
    /// The source says that `reg` holds a `ty` here, which nothing promises (see [`Function::expects`]).
    pub fn expect(&mut self, reg: Reg, ty: Type) {
        let at = self.here();
        self.function.expects.push(Expected { reg, ty, at });
    }
    /// Continue at `to` when the caller supplied this parameter.
    pub fn branch_given(&mut self, param: Reg, to: Label) { self.emit(Op::BranchGiven { param, to }); }
    pub fn leave(&mut self) { self.emit(Op::Leave); }
    pub fn jump(&mut self, to: Label) { self.emit(Op::Jump { to }); }
    pub fn branch(&mut self, test: Reg, when: bool, to: Label) { self.emit(Op::Branch { test, when, to }); }
    pub fn branch_nil(&mut self, test: Reg, when: bool, to: Label) { self.emit(Op::BranchNil { test, when, empty: false, to }); }
    pub fn ret(&mut self, values: impl Into<Args>) { self.emit(Op::Return { values: values.into() }); }

    /// Whether control reaches the next operation from the one before it.
    pub fn falls(&self) -> bool { self.function.code.last().is_none_or(|i| !i.op.ends()) }

    /// Whether control can arrive after the last operation: by falling, or by a jump to the end.
    pub fn reaches_end(&self) -> bool { self.falls() || self.labels.contains(&Some(self.function.code.len())) }

    /// The function. Where its code can end without a return, it returns nothing.
    pub fn finish(mut self) -> Result<Function, String> {
        if let Some(why) = self.exits.problem() { return Err(format!("{}: {why}", self.function.name)); }
        if self.reaches_end() { self.ret(Args::none()); }
        let regs = &mut self.function.regs;
        for i in &self.function.code { i.op.visit(&mut |r, _| *regs = (*regs).max(r + 1)); }
        let name = &self.function.name;
        let place = |label: Label| self.labels.get(label).copied().flatten().ok_or_else(|| format!("{name}: label {label} has no place"));
        for i in &mut self.function.code {
            if let Some(to) = i.op.target_mut() { *to = place(*to)?; }
        }
        if let Some(h) = &mut self.function.frame_handler { h.at = place(h.at)?; }
        for l in &mut self.function.locals { (l.from, l.to) = (place(l.from)?, place(l.to)?); }
        for e in &mut self.function.expects { e.at = place(e.at)?; }
        Ok(self.function)
    }
}
