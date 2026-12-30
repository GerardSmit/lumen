//! The functions that native modules declare with a body, as functions of the IR.
//!
//! `lumen_bind` derives a [`Body`] from the Rust source of a native. Here it becomes a function that does what a call of
//! the native does, for every value a program can pass: it goes on by itself with arguments that have the types of the
//! parameters already, and leaves every other call to the native.
use super::{Args, Arith, Binding, Builder, Compare, Const, Function, Kinds, Label, Narrow, Op, Reg, Results, Rules};
use crate::aot_abi::dynamic as abi;
use lumen_common::native::body::{self, Body, Kind, Step, Value, Wants};
#[cfg(feature = "aot-dynamic-lowering")]
pub(crate) use placed::module;

#[cfg(feature = "aot-dynamic-lowering")]
mod placed;

/// The function that `body` describes. After the parameters of the native it has one for the native itself. With
/// `receiver`, calls pass one, which is nil here. `rules` are those of the language. When numbers
/// are `plain`, one is a double already where doubles hold the integers, as it is for the interpreter.
pub fn function(name: &str, body: &Body, binding: Binding<'_>, receiver: bool, plain: bool, rules: Rules) -> Result<Function, String> {
    let count = body.params.len();
    let mut b = Builder::new(name, count + 1);
    let mut w = Writer {
        native: count,
        count,
        division: rules.without(Rules::ZERO_DIVISION_THROWS).with(Rules::TRUE_DIVISION),
        doubles: binding.exact_doubles,
        plain: plain && binding.exact_doubles,
        receiver: receiver.then(|| b.reg()),
        base: b.regs(body.regs as usize),
        test: b.reg(),
        bound: b.reg(),
        decline: b.label(),
        b,
    };
    if let Some(r) = w.receiver { w.b.constant(r, Const::Nil); }
    for (at, kind) in body.params.iter().enumerate() { w.take(at, *kind); }
    let labels = w.b.labels(body.steps.len());
    for (at, step) in body.steps.iter().enumerate() {
        w.b.bind(labels + at);
        w.step(step, labels);
    }
    w.b.bind(w.decline);
    let out = w.test;
    w.b.emit(Op::Call { callee: w.native, receiver: w.receiver, args: Args::run(0, count), results: Results::one(out) });
    w.b.ret([out]);
    w.b.finish()
}

struct Writer {
    b: Builder,
    native: Reg,
    count: usize,
    /// The rules under which numbers divide as they do in Rust.
    division: Rules,
    /// Whole numbers are doubles.
    doubles: bool,
    plain: bool,
    receiver: Option<Reg>,
    /// The first register of the body.
    base: Reg,
    test: Reg,
    bound: Reg,
    decline: Label,
}

impl Writer {
    fn reg(&self, r: body::Reg) -> Reg { self.base + r as usize }

    /// Makes the number in `src` a double.
    fn double(&mut self, dst: Reg, src: Reg) {
        if self.plain { self.b.copy(dst, src) } else { self.b.convert(dst, src, abi::NUM, Narrow::Check) }
    }

    fn whole(&self, n: i64) -> Const { if self.doubles { Const::Num(n as f64) } else { Const::Int(n) } }

    /// Puts parameter `at` into its register, or declines.
    fn take(&mut self, at: usize, kind: Kind) {
        let dst = self.reg(at as u32);
        let kinds: &[u8] = match kind {
            Kind::F64 => &[abi::ON_NUMBER, abi::ON_INTEGER],
            Kind::I32 | Kind::U32 if self.doubles => &[abi::ON_NUMBER, abi::ON_INTEGER],
            Kind::I32 | Kind::U32 => &[abi::ON_INTEGER],
            Kind::Bool => &[abi::ON_BOOL],
            Kind::Callback => &[abi::ON_FUNCTION],
        };
        self.b.emit(Op::IsKind { dst: self.test, src: at, kinds: Kinds::of(kinds), negate: false });
        self.b.branch(self.test, false, self.decline);
        match kind {
            Kind::F64 => self.double(dst, at),
            Kind::Bool | Kind::Callback => self.b.copy(dst, at),
            Kind::I32 | Kind::U32 => {
                let (least, most) = if kind == Kind::I32 { (i64::from(i32::MIN), i64::from(i32::MAX)) } else { (0, i64::from(u32::MAX)) };
                for (op, limit) in [(Compare::Ge, least), (Compare::Le, most)] {
                    let limit = self.whole(limit);
                    self.b.constant(self.bound, limit);
                    self.b.compare(self.test, op, at, self.bound);
                    self.b.branch(self.test, false, self.decline);
                }
                if self.doubles { self.double(dst, at) } else { self.b.convert(dst, at, abi::INT, Narrow::Check) }
                if self.doubles {
                    self.b.binary(self.bound, Arith::IDiv, dst, Const::Num(1.0));
                    self.b.compare(self.test, Compare::Ge, self.bound, dst);
                    self.b.branch(self.test, false, self.decline);
                    // A negative zero is the whole number zero.
                    self.b.binary(dst, Arith::Add, dst, Const::Num(0.0));
                }
            }
        }
    }

    /// The result of a callback as a number.
    fn number(&mut self, r: Reg) {
        let (known, done) = (self.b.label(), self.b.label());
        self.b.emit(Op::IsKind { dst: self.test, src: r, kinds: Kinds::of(&[abi::ON_NUMBER, abi::ON_INTEGER]), negate: false });
        self.b.branch(self.test, true, known);
        self.b.library(r, abi::Intrinsic::ToDouble, [r]);
        self.b.jump(done);
        self.b.bind(known);
        self.double(r, r);
        self.b.bind(done);
    }

    fn step(&mut self, step: &Step, labels: Label) {
        match step {
            Step::Const { dst, value } => {
                let value = match *value { Value::Number(x) => Const::Num(x), Value::Whole(n) => self.whole(n), Value::Bool(x) => Const::Bool(x) };
                self.b.constant(self.reg(*dst), value);
            }
            Step::Copy { dst, src } => self.b.copy(self.reg(*dst), self.reg(*src)),
            Step::Float { dst, src } if self.doubles => self.b.copy(self.reg(*dst), self.reg(*src)),
            Step::Float { dst, src } => self.double(self.reg(*dst), self.reg(*src)),
            Step::Arith { dst, op, a, b } => {
                let op = match op { body::Arith::Add => Arith::Add, body::Arith::Sub => Arith::Sub, body::Arith::Mul => Arith::Mul, body::Arith::Div => Arith::Div };
                if op == Arith::Div { self.b.rules(Some(self.division)); }
                self.b.binary(self.reg(*dst), op, self.reg(*a), self.reg(*b));
                self.b.rules(None);
            }
            Step::Negate { dst, src } => self.b.emit(Op::Negate { dst: self.reg(*dst), src: self.reg(*src) }),
            Step::Compare { dst, op, a, b } => {
                let op = match op { body::Compare::Lt => Compare::Lt, body::Compare::Le => Compare::Le, body::Compare::Eq => Compare::Eq, body::Compare::Ne => Compare::Ne };
                self.b.compare(self.reg(*dst), op, self.reg(*a), self.reg(*b));
            }
            Step::Not { dst, src } => self.b.emit(Op::Truth { dst: self.reg(*dst), src: self.reg(*src), negate: true }),
            Step::Next { reg } => {
                let one = self.whole(1);
                self.b.binary(self.reg(*reg), Arith::Add, self.reg(*reg), one);
            }
            Step::Call { dst, wants, f, args } => {
                let args: Vec<Reg> = args.iter().map(|&a| self.reg(a)).collect();
                let results = if *wants == Wants::Nothing { Results::NONE } else { Results::one(self.reg(*dst)) };
                self.b.emit(Op::Call { callee: self.reg(*f), receiver: self.receiver, args: args.into(), results });
                match wants {
                    Wants::Nothing => {}
                    Wants::Number => self.number(self.reg(*dst)),
                    Wants::Truth => self.b.emit(Op::Truth { dst: self.reg(*dst), src: self.reg(*dst), negate: false }),
                }
            }
            Step::Jump { to } => self.b.jump(labels + to),
            Step::Branch { test, when, to } => self.b.branch(self.reg(*test), *when, labels + to),
            Step::Return { value: Some(r) } => self.b.ret([self.reg(*r)]),
            Step::Return { value: None } => {
                self.b.constant(self.test, Const::Nil);
                self.b.ret([self.test]);
            }
            Step::Decline => self.b.jump(self.decline),
        }
    }
}

#[cfg(all(test, feature = "aot-dynamic-lowering"))]
mod tests {
    use super::*;
    use crate::bytecode::jit::llvm::Compiler;
    use crate::ir::Module;

    const TEXT: &str = "f64,u32,bool,fn; f64 4 2.0; div 5 0 4; next 1; call-number 6 3 1; add 5 5 6; unless 2 7; return 5; decline";

    fn made(exact_doubles: bool, receiver: bool, rules: Rules) -> Function {
        let binding = Binding { host: "some", records: abi::OBJECT, camel: true, exact_doubles };
        function("steps", &Body::parse(TEXT).unwrap(), binding, receiver, false, rules).unwrap()
    }

    #[test]
    fn a_body_lowers_for_every_kind_of_numbers() {
        for exact_doubles in [false, true] {
            for receiver in [false, true] {
                let rules = if exact_doubles { Rules::DOUBLE_NUMBERS } else { Rules::ZERO_DIVISION_THROWS };
                let f = made(exact_doubles, receiver, rules);
                assert_eq!(f.params, 5);
                let calls: Vec<_> = f.code.iter().filter_map(|i| match &i.op { Op::Call { receiver, args, .. } => Some((receiver.is_some(), args.regs.len())), _ => None }).collect();
                // The callback, and the native itself.
                assert_eq!(calls, [(receiver, 1), (receiver, 4)]);
                let mut main = Builder::new("main", 0);
                let callee = main.regs(6);
                main.emit(Op::Closure { dst: callee, function: 1, captures: vec![] });
                for at in 1..6 { main.get_global(callee + at, "given"); }
                main.call(callee, callee, Args::run(callee + 1, 5));
                main.ret([callee]);
                let mut m = Module { functions: vec![main.finish().unwrap(), f], init: vec![0], rules, ..Module::default() };
                let mut c = Compiler::for_function(lumen_llvm::Optimization::None, "program", None).unwrap();
                c.add_program(m).unwrap();
                c.finish().unwrap().verify().unwrap();
            }
        }
    }

    #[test]
    fn whole_numbers_are_checked_as_the_language_has_them() {
        let floors = |f: &Function| f.code.iter().filter(|i| matches!(i.op, Op::Binary { op: Arith::IDiv, .. })).count();
        assert_eq!(floors(&made(true, false, Rules::DOUBLE_NUMBERS)), 1);
        assert_eq!(floors(&made(false, false, Rules(0))), 0);
    }

    #[test]
    fn numbers_divide_without_the_rules_of_the_language() {
        let rules = Rules::ZERO_DIVISION_THROWS;
        let f = made(false, false, rules);
        let of = |arith| f.code.iter().find(|i| matches!(i.op, Op::Binary { op, .. } if op == arith)).unwrap().rules;
        assert_eq!(of(Arith::Div), Some(Rules(0).with(Rules::TRUE_DIVISION)));
        assert_eq!(of(Arith::Add), None);
    }
}
