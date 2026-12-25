//! Version counted loops. Prove the entire accessed range
//! before the first store, then give LLVM an ordinary integer induction loop.
//! Keep memory operations in source order. A wider step requires identical
//! or disjoint ranges for every pair involving a write.
use super::super::{abi, Act, ArithOp, CmpOp, Const, Kind, Lower, Node, Rhs, Typed};
use super::super::super::unnamed_range;
use crate::bytecode::jit::llvm::dynamic::{native, twin};
use crate::bytecode::jit::emit;
use crate::aot_abi::dynamic::Intrinsic;
use crate::ir::Op;
use lumen_codegen::{BinaryOp, Block, ConvOp, IntCC, MemKind, Type, Value};
#[cfg(feature = "llvm-loop-simd")]
use lumen_codegen::{Lane, VectorOp};
use std::collections::{BTreeMap, BTreeSet};

mod iteration;
mod ordered;
use ordered::{Choice, Scalar};

#[derive(Clone, Copy, PartialEq)]
enum Arg {
    Input(u32),
    Literal(f64),
    Result(usize),
}

#[derive(Clone, Copy, PartialEq)]
enum Bound {
    Numeric(Arg),
    Length { on: u32, pc: usize },
}

#[derive(Clone, Copy, PartialEq)]
enum Term {
    Scalar(Arg),
    Offset(Arg),
    Integer(i64, Kind),
    Advance(Kind),
    Length(u32, usize),
    Library(usize),
    Native(usize),
    Compare(CmpOp, Arg, Arg),
    Test(u32, Bound, bool),
    Empty,
}

#[derive(Clone, Copy)]
enum Action {
    Math(BinaryOp, Arg, Arg),
    Memory { on: u32, base: Arg, store: Option<Arg> },
    Scalar(Scalar),
}

#[derive(Default)]
struct Plan {
    regs: BTreeMap<u32, Term>,
    invariant: BTreeSet<usize>,
    actions: Vec<Action>,
    counter: Option<u32>,
    bound: Option<Bound>,
    inclusive: bool,
    /// Ordered updates may read preceding outputs. The guard checks all
    /// library loads, including ones on an untaken conditional path.
    ordered: bool,
    stride: Option<Arg>,
    globals: BTreeSet<usize>,
    members: BTreeMap<usize, usize>,
    /// The library functions that need no such load, by the instruction that runs them.
    direct: BTreeMap<usize, Intrinsic>,
    /// An induction-only store (possibly strided).
    fill: Option<(u32, Arg, Arg)>,
    /// A loop-carried number and the last action that defines it.
    fold: Option<(u32, usize)>,
    line: Option<usize>,
}

impl Plan {
    fn get(&self, r: u32) -> Term { self.regs.get(&r).copied().unwrap_or(Term::Scalar(Arg::Input(r))) }

    fn scalar(&self, term: Term) -> Option<Arg> {
        let Term::Scalar(a) = term else { return None };
        if matches!(a, Arg::Input(r) if self.counter == Some(r)) { None } else { Some(a) }
    }

    fn fixed(&self, a: Arg) -> bool {
        match a { Arg::Result(i) => self.invariant.contains(&i), _ => true }
    }

    fn record(&mut self, action: Action) -> Term {
        let i = self.actions.len();
        if matches!(action, Action::Scalar(_)) { self.ordered = true; }
        if let Action::Math(_, a, b) = action {
            if self.fixed(a) && self.fixed(b) { self.invariant.insert(i); }
        }
        self.actions.push(action);
        Term::Scalar(Arg::Result(i))
    }

    fn test(&self, x: u32, y: u32, op: CmpOp) -> Option<Term> {
        let Term::Scalar(Arg::Input(i)) = self.get(x) else { return None };
        let limit = match self.get(y) {
            Term::Integer(n, _) => Bound::Numeric(Arg::Literal(f64::from(u32::try_from(n).ok()?))),
            Term::Length(on, pc) => Bound::Length { on, pc },
            t => Bound::Numeric(self.scalar(t)?),
        };
        if self.counter.is_some() || !self.actions.is_empty() || limit == Bound::Numeric(Arg::Input(i)) { return None; }
        Some(Term::Test(i, limit, op == CmpOp::Le))
    }

    fn math(&mut self, op: ArithOp, x: u32, y: Term) -> Option<Term> {
        let i = self.counter?;
        let x = self.get(x);
        let index = |arg| matches!(arg, Term::Scalar(Arg::Input(r)) if r == i);
        if op == ArithOp::Sub && index(x) {
            let Term::Scalar(Arg::Literal(delta)) = y else { return None };
            self.ordered = true;
            return Some(Term::Offset(Arg::Literal(-delta)));
        }
        if op == ArithOp::Add && (index(x) || index(y)) {
            let other = if index(x) { y } else { x };
            if let Term::Integer(1, k) = other { return Some(Term::Advance(k)); }
            let base = self.scalar(other)?;
            return self.fixed(base).then_some(Term::Offset(base));
        }
        if op == ArithOp::Div { self.ordered = true; }
        if !matches!(op, ArithOp::Add | ArithOp::Sub | ArithOp::Mul | ArithOp::Div) { return None; }
        let (x, y) = (self.scalar(x)?, self.scalar(y)?);
        Some(self.record(Action::Math(emit::float_op(op)?, x, y)))
    }

    #[cfg(test)]
    fn find(t: &Typed, node: Node, end: usize) -> Option<Self> {
        Self::find_in(&crate::ir::Function::default(), t, node, end)
    }

    fn find_in(f: &crate::ir::Function, t: &Typed, node: Node, end: usize) -> Option<Self> {
        if !matches!(t.acts.get(&end)?.as_slice(), [Act::Goto(head)] if *head == node.1) { return None; }
        let mut p = Self::default();
        let mut store_seen = false;
        let mut exit = None;
        let mut branch = None;
        let mut length = None;
        for pc in node.1..=end {
            let policy = t.policy_at(pc);
            if policy.rules != t.policy_at(node.1).rules
                || policy.rules.index() == crate::aot_abi::ONE_BASED { return None; }
            let [act] = t.acts.get(&pc)?.as_slice() else { return None };
            if Choice::advance(&mut branch, &mut p, t, pc)? { continue; }
            let (dst, term) = match *act {
                Act::Line => { p.line = Some(pc); continue; }
                Act::Nop => continue,
                Act::Set(r, Const::Num(x)) => (r, Term::Scalar(Arg::Literal(x))),
                Act::Set(r, Const::Int(x)) => (r, Term::Integer(x, Kind::Int)),
                Act::Set(r, Const::Int32(x)) => (r, Term::Integer(i64::from(x), Kind::Int32)),
                Act::Set(r, Const::Nil) => (r, Term::Empty),
                Act::Clear { first, count } => {
                    if !unnamed_range(f, first, first + count) { return None; }
                    for r in first..first + count { p.regs.insert(r, Term::Empty); }
                    continue;
                }
                Act::Copy(r, s) => (r, p.get(s)),
                Act::Lookup { dst, on, receiver: None, .. } if p.counter.is_none() && length.is_none() => {
                    let Term::Scalar(Arg::Input(on)) = p.get(on) else { return None };
                    length = Some(Bound::Length { on, pc });
                    (dst, Term::Length(on, pc))
                }
                Act::Cmp(op @ (CmpOp::Lt | CmpOp::Le), r, x, y) if p.counter.is_none() && matches!(t.acts.get(&(pc + 1))?.as_slice(),
                    [Act::If { test, .. }] if *test == r) => (r, p.test(x, y, op)?),
                Act::IfCmp { op: CmpOp::Lt | CmpOp::Le, x, when: false, to, .. } |
                Act::If { test: x, when: false, to } if to > end => {
                    let test = match *act {
                        Act::IfCmp { op, y, .. } => p.test(x, y, op)?,
                        _ => p.get(x),
                    };
                    let Term::Test(i, limit, inclusive) = test else { return None };
                    if p.counter.replace(i).is_some() || p.regs.contains_key(&i) { return None; }
                    if length.is_some_and(|expected| expected != limit) { return None; }
                    p.bound = Some(limit);
                    p.inclusive = inclusive;
                    exit = Some(to);
                    continue;
                }
                Act::Cmp(op, r, x, y) if p.counter.is_some() && matches!(t.acts.get(&(pc + 1))?.as_slice(),
                    [Act::If { test, .. }] if *test == r) => (r, p.condition(op, x, y)?),
                Act::IfCmp { to, when, .. } | Act::If { to, when, .. } => {
                    if p.counter.is_none() || branch.is_some() || store_seen { return None; }
                    let test = match *act {
                        Act::IfCmp { op, x, y, .. } => p.condition(op, x, y)?,
                        Act::If { test, .. } => p.get(test),
                        _ => return None,
                    };
                    branch = Some(Choice::new(t, &p, test, when, pc, to, end)?);
                    continue;
                }
                Act::Global(dst, _) if p.counter.is_some() => {
                    p.globals.insert(pc);
                    (dst, Term::Library(pc))
                }
                Act::Lookup { dst, on, receiver: None, .. } => {
                    let Term::Library(origin) = p.get(on) else { return None };
                    p.members.insert(pc, origin);
                    (dst, Term::Native(pc))
                }
                Act::Call { at, ref args, want: 2, .. } => {
                    let Term::Native(field) = p.get(at) else { return None };
                    let [x, tail @ ..] = args.as_slice() else { return None };
                    let x = p.scalar(p.get(*x))?;
                    let y = match tail { [] => None, [y] => Some(p.scalar(p.get(*y))?), _ => return None };
                    (at, p.record(Action::Scalar(Scalar::Call { field, x, y })))
                }
                Act::Library { dst, id, ref args } if p.counter.is_some() => {
                    let (x, y) = match args[..] { [x] => (x, None), [x, y] => (x, Some(y)), _ => return None };
                    let x = p.scalar(p.get(x))?;
                    let y = match y { Some(y) => Some(p.scalar(p.get(y))?), None => None };
                    p.direct.insert(pc, id);
                    (dst, p.record(Action::Scalar(Scalar::Call { field: pc, x, y })))
                }
                Act::Step(r, x, by) => {
                    let amount = match *t.states[&node].get(&p.counter?)? {
                        k @ (Kind::Int | Kind::Int32) => Term::Integer(i64::from(by), k),
                        _ => Term::Scalar(Arg::Literal(f64::from(by))),
                    };
                    (r, p.math(ArithOp::Add, x, amount)?)
                }
                Act::Arith(op, r, x, ref y) => {
                    let y = match *y {
                        Rhs::Reg(s) => p.get(s),
                        Rhs::Const(Const::Num(y)) => Term::Scalar(Arg::Literal(y)),
                        Rhs::Const(Const::Int(y)) => Term::Integer(y, Kind::Int),
                        Rhs::Const(Const::Int32(y)) => Term::Integer(i64::from(y), Kind::Int32),
                        _ => return None,
                    };
                    (r, p.math(op.number()?, x, y)?)
                }
                Act::Index { on, key, value, store } => {
                    let i = p.counter?;
                    let Arg::Input(on) = p.scalar(p.get(on))? else { return None };
                    if t.states[&node].get(&on).is_some_and(|k| k.ty().is_some()) { return None; }
                    let base = match p.get(key) {
                        Term::Scalar(Arg::Input(r)) if r == i => Arg::Literal(0.0),
                        Term::Offset(base) if t.states[&node].get(&i) == Some(&Kind::Num) => base,
                        Term::Scalar(key) if !store => {
                            let result = p.record(Action::Scalar(Scalar::Read { on, key }));
                            p.regs.insert(value, result);
                            continue;
                        }
                        _ => return None,
                    };
                    let source = if store {
                        let Term::Scalar(a) = p.get(value) else { return None };
                        Some(a)
                    } else { None };
                    let result = p.record(Action::Memory { on, base, store: source });
                    if store {
                        if branch.is_some() { return None; }
                        store_seen = true;
                        continue;
                    }
                    (value, result)
                }
                Act::Goto(head) if head == node.1 && pc == end => continue,
                _ => return None,
            };
            // A typed loop skips physical NIL definitions, including copies.
            // Check each arm before a later definition can hide the reset.
            if matches!(term, Term::Empty) && !unnamed_range(f, dst, dst + 1) { return None; }
            p.regs.insert(dst, term);
        }
        if branch.is_some() { return None; }
        let i = p.counter?;
        let width = *t.states[&node].get(&i)?;
        if let Bound::Numeric(Arg::Input(r)) = p.bound? {
            if t.states[&node].get(&r).is_some_and(|&k| k.ty().is_some() && k != width) { return None; }
        }
        if let Bound::Length { on, .. } = p.bound? {
            if width != Kind::Num || t.states[&node].get(&on).is_some_and(|k| k.ty().is_some()) { return None; }
        }
        let stride = match (width, p.get(i)) {
            (Kind::Num, Term::Offset(step)) => step,
            (Kind::Int | Kind::Int32, Term::Advance(k)) if k == width => Arg::Literal(1.0),
            _ => return None,
        };
        if p.ordered {
            p.validate_ordered(t, node, exit?, stride)?;
            return Some(p);
        }
        if !p.globals.is_empty() { return None; }
        if let [Action::Memory { on, base: Arg::Literal(0.0), store: Some(value) }] = p.actions.as_slice() {
            p.fill = Some((*on, *value, stride));
        } else if stride != Arg::Literal(1.0) || p.actions.iter().any(|op|
            matches!(op, Action::Memory { store: Some(Arg::Input(r)), .. } if *r == i)) { return None; }
        // A read-only reduction preserves the language's operation order.
        // No other definition may survive on the backedge or at the exit.
        let after = t.live.get(&exit?)?;
        for (&r, &term) in &p.regs {
            if r == i || !(t.live[&node.1].contains(&r) || after.contains(&r)) { continue; }
            if store_seen || p.fold.is_some() || t.states[&node].get(&r) != Some(&Kind::Num) { return None; }
            let Term::Scalar(Arg::Result(last)) = term else { return None };
            if last + 1 != p.actions.len() || p.invariant.contains(&last) { return None; }
            let Action::Math(_, a, b) = p.actions[last] else { return None };
            if a != Arg::Input(r) && b != Arg::Input(r) { return None; }
            if p.actions[..last].iter().any(|&op| match op {
                Action::Memory { base, .. } => base == Arg::Input(r),
                Action::Math(_, x, y) => x == Arg::Input(r) || y == Arg::Input(r),
                Action::Scalar(_) => unreachable!(),
            }) || p.bound == Some(Bound::Numeric(Arg::Input(r))) { return None; }
            p.fold = Some((r, last));
        }
        if !store_seen && p.fold.is_none() { return None; }
        // The induction variable and bound can be integers. Arithmetic on
        // elements must still be entirely in doubles. A stale NUM word in
        // the frame is not proof of the current unboxed register's type.
        let other_width = |a| matches!(a, Arg::Input(r) if t.states[&node].get(&r)
            .is_some_and(|&k| k.ty().is_some() && k != Kind::Num));
        if other_width(stride) || p.actions.iter().any(|&action| match action {
            Action::Math(_, a, b) => other_width(a) || other_width(b),
            Action::Memory { base, store, .. } => other_width(base) || store.is_some_and(other_width),
            Action::Scalar(_) => unreachable!(),
        }) { return None; }
        Some(p)
    }
}

impl Lower<'_, '_, '_> {
    pub(in super::super) fn contiguous(&mut self, t: &Typed, node: Node) -> Result<(), String> {
        let Some(end) = self.loops.iter().filter_map(|&(head, end)| (head == node.1).then_some(end)).max() else { return Ok(()) };
        if matches!(self.f.code[node.1].op, Op::Next { .. }) { return self.iteration(t, node, end); }
        if self.f.code[node.1..=end].iter().any(|i| matches!(i.op, Op::Enter { .. } | Op::Leave)) { return Ok(()); }
        let Some(p) = Plan::find_in(self.f, t, node, end) else { return Ok(()) };
        if let Some(Bound::Length { pc, .. }) = p.bound {
            if !t.policy_at(pc).rules.has(abi::Rules::DOUBLE_NUMBERS)
                || !twin::view_length(self.build.ir, self.f, pc) { return Ok(()); }
        }
        let Some(library) = ordered::Library::of(self.build.ir, self.f, &p) else { return Ok(()) };
        let scalar = self.b.create_block();
        let i = p.counter.unwrap();
        let width = t.states[&node][&i];
        let ty = width.ty().ok_or("invalid induction variable")?;
        let init = self.numbers(scalar)?.get(i, ty);
        let start = super::index_word(&mut self.b, (init, width), scalar);
        let mut values = BTreeMap::new();
        let stop = match p.bound.unwrap() {
            Bound::Length { on, pc } => {
                let site = self.build.field_site(self.unit, pc);
                self.view_length(on, site, scalar)
            }
            Bound::Numeric(Arg::Input(r)) => {
                let k = t.states[&node].get(&r).copied();
                let value = match k {
                    Some(k) if k == width => self.numbers(scalar)?.get(r, ty),
                    _ => {
                        let hit = self.has_tag(r, width.tag().unwrap());
                        self.check(hit, scalar);
                        self.number(r, width)
                    }
                };
                super::index_word(&mut self.b, (value, width), scalar)
            }
            Bound::Numeric(arg) => {
                let bound = self.argument(t, node, arg, &values, scalar)?;
                self.b.index_from_f64(bound, Type::I64, scalar)
            }
        };
        let max = self.b.iconst(Type::I64, if width == Kind::Int32 { 1 << 31 } else { 1 << 32 });
        let one = self.b.iconst(Type::I64, 1);
        self.b.guard_in_bounds(stop, max, scalar);
        let stop = if p.inclusive {
            let end = self.b.binary(BinaryOp::Iadd, stop, one);
            self.b.guard_in_bounds(end, max, scalar);
            end
        } else { stop };
        self.b.guard_in_bounds(start, stop, scalar);
        let last = self.b.binary(BinaryOp::Isub, stop, one);
        // This path bypasses the scalar definitions, including any previous
        // owner's release. Also check dead slots on entry from the general body.
        let mut clear = Vec::new();
        let mut check = Vec::new();
        for &r in p.regs.keys() {
            if t.clean.at(node.1, r as usize) { continue; }
            if p.ordered && !t.live[&node.1].contains(&r) && self.ends.free_at(node.1, r as usize) { clear.push(r); }
            else { check.push(r); }
        }
        if !clear.is_empty() { self.release_entering(&clear)?; }
        let counted = self.any_counted(check.into_iter());
        let zero = self.int(0);
        let clean = self.b.icmp(IntCC::Eq, counted, zero);
        self.check(clean, scalar);
        if p.ordered { return self.ordered_range(t, node, &p, library, start, stop, scalar); }
        if p.fill.is_some() {
            let end = self.fill_range(t, node, &p, start, stop, scalar)?;
            return self.finish_range(&p, width, end, scalar);
        }
        let mut bases = BTreeMap::new();
        let mut scans = BTreeMap::new();
        let mut inputs = BTreeMap::new();
        for (n, &op) in p.actions.iter().enumerate() {
            let mut prepare = |l: &mut Self, arg| -> Result<(), String> {
                if let Arg::Input(r) = arg {
                    let v = l.argument(t, node, arg, &values, scalar)?;
                    inputs.insert(r, v);
                }
                Ok(())
            };
            match op {
                Action::Scalar(_) => unreachable!(),
                Action::Math(op, a, b) if p.invariant.contains(&n) => {
                    let a = self.argument(t, node, a, &values, scalar)?;
                    let b = self.argument(t, node, b, &values, scalar)?;
                    values.insert(n, self.b.binary(op, a, b));
                }
                Action::Math(_, a, b) => { prepare(self, a)?; prepare(self, b)?; }
                Action::Memory { on, base, store } => {
                    if let Some(arg) = store { prepare(self, arg)?; }
                    let offset = self.argument(t, node, base, &values, scalar)?;
                    let offset = self.b.index_from_f64(offset, Type::I64, scalar);
                    self.b.guard_in_bounds(offset, max, scalar);
                    let high = self.b.binary(BinaryOp::Iadd, offset, last);
                    let high = self.element_position(high, t.policy_at(node.1).rules.index(), scalar);
                    let view = self.packed_parameter(on, scalar);
                    if p.fold.is_some() && t.policy_at(node.1).rules.has(abi::Rules::DOUBLE_NUMBERS) {
                        let (data, count, kind) = self.scan_span(view, scalar);
                        self.b.guard_in_bounds(high, count, scalar);
                        scans.insert(n, (data, kind, offset));
                        continue;
                    }
                    let (data, room, kind) = self.packed_span(view, high, scalar);
                    let double = self.int(abi::ELEM_F64);
                    let fits = self.b.icmp(IntCC::Eq, kind, double);
                    self.check(fits, scalar);
                    let shift = self.b.iconst(Type::I64, 3);
                    let available = self.b.binary(BinaryOp::Ushr, room, shift);
                    let count = super::checked_count(&mut self.b, view, available, scalar);
                    self.b.guard_in_bounds(high, count, scalar);
                    bases.insert(n, self.b.scaled_addr(data, offset, 8));
                }
            }
        }
        let (step, limit, memory) = (one, stop, MemKind::F64);
        #[cfg(feature = "llvm-loop-simd")]
        let (step, limit, memory) = if p.fold.is_none() && self.build.module.loop_vectors() && bases.len() <= 8 {
            // Avoid quadratic guards for loops with many independent streams.
            self.b.guard_in_bounds(start, last, scalar);
            let count = self.b.binary(BinaryOp::Isub, stop, start);
            let shift = self.b.iconst(Type::I64, 3);
            let span = self.b.binary(BinaryOp::Ishl, count, shift);
            for (&n, &x) in &bases {
                for (&m, &y) in bases.range(..n) {
                    if [n, m].iter().all(|&k| matches!(p.actions[k], Action::Memory { store: None, .. })) { continue; }
                    let same = self.b.icmp(IntCC::Eq, x, y);
                    let xy = self.b.binary(BinaryOp::Isub, x, y);
                    let yx = self.b.binary(BinaryOp::Isub, y, x);
                    let left = self.b.icmp(IntCC::Uge, xy, span);
                    let right = self.b.icmp(IntCC::Uge, yx, span);
                    let apart = self.b.binary(BinaryOp::Band, left, right);
                    let safe = self.b.binary(BinaryOp::Bor, same, apart);
                    self.check(safe, scalar);
                }
            }
            for v in inputs.values_mut().chain(values.values_mut()) { *v = self.b.vsplat(Lane::F64, *v); }
            let tail = self.b.binary(BinaryOp::Band, count, one);
            let end = self.b.binary(BinaryOp::Isub, stop, tail);
            (self.b.iconst(Type::I64, 2), end, MemKind::V128)
        } else { (step, limit, memory) };
        let mut group = |l: &mut Self, index: Value, displacement: i32, acc: Option<Value>| -> Result<Option<Value>, String> {
            for (n, &op) in p.actions.iter().enumerate() {
                if p.invariant.contains(&n) { continue; }
                let arg = |l: &mut Self, a| match a {
                    Arg::Input(r) if p.fold.is_some_and(|(reg, _)| r == reg) => acc.unwrap(),
                    Arg::Input(r) => inputs[&r],
                    Arg::Literal(v) => {
                        let value = l.b.f64const(v);
                        #[cfg(feature = "llvm-loop-simd")]
                        if memory == MemKind::V128 { return l.b.vsplat(Lane::F64, value); }
                        value
                    }
                    Arg::Result(k) => values[&k],
                };
                let value = match op {
                Action::Scalar(_) => unreachable!(),
                    Action::Math(op, a, b) => {
                        let (x, y) = (arg(l, a), arg(l, b));
                        #[cfg(feature = "llvm-loop-simd")]
                        if memory == MemKind::V128 {
                            let op = match op {
                                BinaryOp::Fadd => VectorOp::F64x2Add,
                                BinaryOp::Fsub => VectorOp::F64x2Sub,
                                BinaryOp::Fmul => VectorOp::F64x2Mul,
                                _ => return Err("unsupported packed arithmetic".into()),
                            };
                            values.insert(n, l.b.vector_binary(op, x, y));
                            continue;
                        }
                        l.b.binary(op, x, y)
                    }
                    Action::Memory { store, .. } => {
                        if let Some(&(base, kind, offset)) = scans.get(&n) {
                            let at = l.b.binary(BinaryOp::Iadd, offset, index);
                            values.insert(n, l.scan_number(base, kind, at, scalar));
                            continue;
                        }
                    // Vector induction already counts bytes. Keeping the
                    // latch and all four addresses in the same units avoids
                    // a second induction variable in the machine loop.
                    let at = if memory == MemKind::V128 {
                        l.b.binary(BinaryOp::Iadd, bases[&n], index)
                    } else { l.b.scaled_addr(bases[&n], index, 8) };
                        if let Some(src) = store {
                            let v = arg(l, src);
                            l.b.store(memory, at, v, displacement);
                            continue;
                        }
                        l.b.load(memory, at, displacement)
                    }
                };
                values.insert(n, value);
            }
            Ok(p.fold.map(|(_, last)| values[&last]))
        };
        let (body, done) = (self.b.create_block(), self.b.create_block());
        let index = self.b.append_block_param(body, Type::I64);
        if let Some((reg, _)) = p.fold {
            let acc = self.b.append_block_param(body, Type::F64);
            self.b.jump(body, &[start, inputs[&reg]]);
            self.b.switch_to_block(body);
            let value = group(self, index, 0, Some(acc))?.unwrap();
            let next = self.b.binary(BinaryOp::Iadd, index, step);
            let more = self.b.icmp(IntCC::Ult, next, limit);
            self.b.brif(more, body, &[next, value], done, &[]);
            self.b.switch_to_block(done);
            self.numbers(scalar)?.set(reg, value, Type::F64);
            return self.finish_range(&p, width, limit, scalar);
        }
        // Bounds are below 2^32 elements. Keep the language-visible
        // index for the scalar remainder, and use bytes within SIMD.
        let final_index = limit;
        #[cfg(feature = "llvm-loop-simd")]
        let (start, limit, step) = if memory == MemKind::V128 {
            let shift = self.b.iconst(Type::I64, 3);
            (self.b.binary(BinaryOp::Ishl, start, shift), self.b.binary(BinaryOp::Ishl, limit, shift),
                self.b.iconst(Type::I64, 16))
        } else { (start, limit, step) };
        // Keep the address induction independent of the element graph.
        // Four vector groups share one update and branch. Limit code growth
        // for longer expressions and preserve the ordinary two-lane tail.
        #[cfg(feature = "llvm-loop-simd")]
        let start = if memory == MemKind::V128 && p.actions.len() <= 12 {
            let count = self.b.binary(BinaryOp::Isub, limit, start);
            let mask = self.b.iconst(Type::I64, 63);
            let rest = self.b.binary(BinaryOp::Band, count, mask);
            let boundary = self.b.binary(BinaryOp::Isub, limit, rest);
            let (wide, tail) = (self.b.create_block(), self.b.create_block());
            let i = self.b.append_block_param(wide, Type::I64);
            let full = self.b.icmp(IntCC::Ult, start, boundary);
            self.b.brif(full, wide, &[start], tail, &[]);
            self.b.switch_to_block(wide);
            for offset in [0, 16, 32, 48] { group(self, i, offset, None)?; }
            let bytes = self.b.iconst(Type::I64, 64);
            let next = self.b.binary(BinaryOp::Iadd, i, bytes);
            let more = self.b.icmp(IntCC::Ne, next, boundary);
            self.b.brif(more, wide, &[next], tail, &[]);
            self.b.switch_to_block(tail);
            boundary
        } else { start };
        let more = self.b.icmp(IntCC::Ult, start, limit);
        self.b.brif(more, body, &[start], done, &[]);
        self.b.switch_to_block(body);
        group(self, index, 0, None)?;
        let next = self.b.binary(BinaryOp::Iadd, index, step);
        let more = self.b.icmp(IntCC::Ult, next, limit);
        self.b.brif(more, body, &[next], done, &[]);
        self.b.switch_to_block(done);
        self.finish_range(&p, width, final_index, scalar)
    }

    /// The range, stride, target and conversion are all checked before a
    /// write. The integer induction and its final value fit exactly in a
    /// double even when the last step overshoots an inclusive bound.
    fn fill_range(&mut self, t: &Typed, node: Node, p: &Plan, start: Value, stop: Value, miss: Block) -> Result<Value, String> {
        let (on, source, step) = p.fill.unwrap();
        let empty = BTreeMap::new();
        let step = self.argument(t, node, step, &empty, miss)?;
        let stride = self.positive_stride(step, miss);
        let one = self.b.iconst(Type::I64, 1);
        let last = self.b.binary(BinaryOp::Isub, stop, one);
        let last = self.element_position(last, t.policy_at(node.1).rules.index(), miss);
        let fixed = if source == Arg::Input(p.counter.unwrap()) { None }
            else { Some(self.argument(t, node, source, &empty, miss)?) };
        let view = self.packed_parameter(on, miss);
        let (base, count, kind) = self.scan_span(view, miss);
        self.b.guard_in_bounds(last, count, miss);
        super::check_store(&mut self.b, view, kind, miss);
        let done = self.b.create_block();
        let end = self.b.append_block_param(done, Type::I64);
        self.store_kinds(kind, miss, |l, mem| {
            let bits = fixed.map(|v| super::store_bits(&mut l.b, mem, v));
            let body = l.b.create_block();
            let i = l.b.append_block_param(body, Type::I64);
            l.b.jump(body, &[start]);
            l.b.switch_to_block(body);
            let bits = bits.unwrap_or_else(|| {
                if mem.ty() == Type::I32 { l.b.convert(ConvOp::Wrap, Type::I32, i) }
                else { l.b.convert(ConvOp::FromUint, mem.ty(), i) }
            });
            let at = l.b.scaled_addr(base, i, i64::from(mem.bytes()));
            l.b.store(mem, at, bits, 0);
            let next = l.b.binary(BinaryOp::Iadd, i, stride);
            let more = l.b.icmp(IntCC::Ult, next, stop);
            l.b.brif(more, body, &[next], done, &[next]);
        });
        self.b.switch_to_block(done);
        Ok(end)
    }

    fn positive_stride(&mut self, step: Value, miss: Block) -> Value {
        let stride = self.b.index_from_f64(step, Type::I64, miss);
        let one = self.b.iconst(Type::I64, 1);
        let delta = self.b.binary(BinaryOp::Isub, stride, one);
        let max = self.b.iconst(Type::I64, 1 << 32);
        self.b.guard_in_bounds(delta, max, miss);
        stride
    }

    fn store_kinds(&mut self, kind: Value, miss: Block, mut emit: impl FnMut(&mut Self, MemKind)) {
        // Signed and unsigned integer stores of a given width are identical.
        for (n, &(code, mem)) in super::ELEMENTS.iter().enumerate() {
            let same = |other: MemKind| mem.ty() == other.ty() && mem.bytes() == other.bytes();
            if super::ELEMENTS[..n].iter().any(|&(_, m)| same(m)) { continue; }
            let code = self.int(code);
            let mut matches = self.b.icmp(IntCC::Eq, kind, code);
            for &(id, other) in &super::ELEMENTS[n + 1..] {
                if same(other) {
                    let id = self.int(id);
                    let either = self.b.icmp(IntCC::Eq, kind, id);
                    matches = self.b.binary(BinaryOp::Bor, matches, either);
                }
            }
            let next_kind = self.b.create_block();
            self.check(matches, next_kind);
            emit(self, mem);
            self.b.switch_to_block(next_kind);
        }
        self.b.jump(miss, &[]);
    }

    fn finish_range(&mut self, p: &Plan, width: Kind, limit: Value, scalar: Block) -> Result<(), String> {
        let ty = width.ty().ok_or("invalid induction variable")?;
        let i = p.counter.unwrap();
        if let Some(pc) = p.line {
            if let Op::Line { line, ref chunk } = self.f.code[pc].op {
                let chunk = self.build.pool.add(chunk);
                self.position(line, chunk);
            }
        }
        // Execute the original exit test and any odd tail in the scalar body.
        let final_index = match width {
            Kind::Num => self.b.convert(ConvOp::FromUint, ty, limit),
            Kind::Int32 => self.b.convert(ConvOp::Wrap, ty, limit),
            _ => limit,
        };
        self.numbers(scalar)?.set(i, final_index, ty);
        self.b.jump(scalar, &[]);
        self.b.switch_to_block(scalar);
        Ok(())
    }

    fn argument(&mut self, t: &Typed, node: Node, a: Arg, values: &BTreeMap<usize, Value>, miss: Block) -> Result<Value, String> {
        Ok(match a {
            Arg::Input(r) if t.states[&node].get(&r) == Some(&Kind::Num) => self.numbers(miss)?.get(r, Type::F64),
            Arg::Input(r) => {
                let tag = self.has_tag(r, abi::NUM);
                self.check(tag, miss);
                self.bits(MemKind::F64, r)
            }
            Arg::Literal(v) => self.b.f64const(v),
            Arg::Result(n) => values[&n],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::Arith;
    use super::super::super::Policy;

    fn example() -> Typed {
        let node = (0, 0);
        Typed { counts: Default::default(), elements: Default::default(), expected: Default::default(), whole: Default::default(), loans: Default::default(), fields: Default::default(), shapes: Default::default(), straight: Default::default(), busy: Default::default(), lends: false, spans: Default::default(),
            acts: BTreeMap::from([
                (0, vec![Act::IfCmp { op: CmpOp::Lt, x: 0, y: 1, when: false, to: 7 }]),
                (1, vec![Act::Arith(Arith::Add, 4, 0, Rhs::Reg(2))]),
                (2, vec![Act::Index { on: 3, key: 4, value: 5, store: false }]),
                (3, vec![Act::Arith(Arith::Mul, 5, 5, Rhs::Const(Const::Num(-1.5)))]),
                (4, vec![Act::Index { on: 3, key: 0, value: 5, store: true }]),
                (5, vec![Act::Step(0, 0, 1)]),
                (6, vec![Act::Goto(0)]),
            ]),
            nodes: BTreeMap::new(), first: 0, end: None,
            states: BTreeMap::from([(node, BTreeMap::from([(0, Kind::Num)]))]),
            live: BTreeMap::from([(0, BTreeSet::from([0, 1, 2, 3])), (7, BTreeSet::from([0]))]),
            falls_back: BTreeSet::new(), special: BTreeMap::new(), held: BTreeMap::new(),
            policy: Policy { rules: abi::Rules::default(), guess: Kind::Num, suspends: false, packed: true, expects: false },
            clean: Default::default(),
        }
    }

    #[test]
    fn word_cleanup_counted_loop_keeps_named_resets_and_nil_copies() {
        let mut t = example();
        let mut f = crate::ir::Function { regs: 9, ..Default::default() };
        t.acts.insert(1, vec![Act::Clear { first: 6, count: 2 }]);
        t.acts.insert(2, vec![Act::Copy(8, 6)]);
        t.acts.insert(3, vec![Act::Set(5, Const::Num(7.0))]);
        let find = |f: &crate::ir::Function| Plan::find_in(f, &t, (0, 0), 6);
        assert!(find(&f).is_some());
        for reg in [7, 8] {
            f.locals = vec![crate::ir::Local { name: "later".into(), reg, from: 7, to: 8 }];
            assert!(find(&f).is_none());
        }
    }

    #[test]
    fn strided_fills_and_ordered_folds_require_independent_inputs() {
        let mut t = example();
        let node = (0, 0);
        t.acts.insert(0, vec![Act::IfCmp { op: CmpOp::Le, x: 0, y: 1, when: false, to: 7 }]);
        for pc in 1..=3 { t.acts.insert(pc, vec![Act::Nop]); }
        t.acts.insert(4, vec![Act::Index { on: 3, key: 0, value: 0, store: true }]);
        t.acts.insert(5, vec![Act::Arith(Arith::Add, 0, 0, Rhs::Reg(2))]);
        let p = Plan::find(&t, node, 6).unwrap();
        assert!(p.inclusive && matches!(p.fill, Some((3, Arg::Input(0), Arg::Input(2)))));
        t.acts.insert(3, vec![Act::Index { on: 3, key: 0, value: 5, store: false }]);
        assert!(Plan::find(&t, node, 6).is_none());
        t.states.get_mut(&node).unwrap().insert(2, Kind::Num);
        t.acts.insert(4, vec![Act::Arith(Arith::Sub, 2, 2, Rhs::Reg(5))]);
        t.acts.insert(5, vec![Act::Step(0, 0, 1)]);
        assert_eq!(Plan::find(&t, node, 6).unwrap().fold, Some((2, 1)));
        t.acts.insert(1, vec![Act::Arith(Arith::Add, 4, 0, Rhs::Reg(2))]);
        t.acts.insert(3, vec![Act::Index { on: 3, key: 4, value: 5, store: false }]);
        assert!(Plan::find(&t, node, 6).is_none());
    }

    #[test]
    fn ordered_update_merges_numeric_arms_only_before_an_unconditional_write() {
        let node = (0, 0);
        let mut t = example();
        t.policy.rules = abi::Rules::DOUBLE_NUMBERS;
        t.acts = BTreeMap::from([
            (0, vec![Act::IfCmp { op: CmpOp::Lt, x: 0, y: 1, when: false, to: 10 }]),
            (1, vec![Act::Arith(Arith::Sub, 5, 0, Rhs::Const(Const::Num(1.0)))]),
            (2, vec![Act::Index { on: 3, key: 5, value: 4, store: false }]),
            (3, vec![Act::IfCmp { op: CmpOp::Eq, x: 4, y: 2, when: false, to: 6 }]),
            (4, vec![Act::Arith(Arith::Add, 6, 4, Rhs::Const(Const::Num(2.0)))]),
            (5, vec![Act::Goto(7)]),
            (6, vec![Act::Arith(Arith::Sub, 6, 4, Rhs::Const(Const::Num(1.0)))]),
            (7, vec![Act::Index { on: 3, key: 0, value: 6, store: true }]),
            (8, vec![Act::Step(0, 0, 1)]),
            (9, vec![Act::Goto(0)]),
        ]);
        t.live.insert(7, BTreeSet::from([0, 1, 2, 3, 6]));
        t.live.insert(10, BTreeSet::from([0]));
        let p = Plan::find(&t, node, 9).unwrap();
        assert!(p.ordered && p.actions.iter().any(|a| matches!(a, Action::Scalar(Scalar::Choose { .. }))));
        t.acts.insert(4, vec![Act::Index { on: 3, key: 0, value: 4, store: true }]);
        assert!(Plan::find(&t, node, 9).is_none());
        t.acts.insert(4, vec![Act::Unknown]);
        assert!(Plan::find(&t, node, 9).is_none());
    }

    #[test]
    fn contiguous_requires_a_complete_unit_stride_loop_without_live_temporaries() {
        let node = (0, 0);
        let mut t = example();
        assert!(Plan::find(&t, node, 6).is_some());
        assert!(Plan::find(&t, node, 5).is_none());
        t.acts.insert(6, vec![Act::Goto(1)]);
        assert!(Plan::find(&t, node, 6).is_none());
        t.acts.insert(6, vec![Act::Goto(0)]);
        t.live.get_mut(&7).unwrap().insert(5);
        assert!(Plan::find(&t, node, 6).is_none());
        t.live.get_mut(&7).unwrap().remove(&5);
        t.acts.insert(5, vec![Act::Step(0, 0, 2)]);
        assert!(Plan::find(&t, node, 6).is_none());
        t.acts.insert(5, vec![Act::Step(0, 0, 1)]);
        t.acts.insert(3, vec![Act::Unknown]);
        assert!(Plan::find(&t, node, 6).is_none());
        t.acts.insert(1, vec![Act::Copy(4, 0)]);
        t.acts.insert(3, vec![Act::Arith(Arith::Add, 5, 5, Rhs::Const(Const::Num(2.0)))]);
        t.policy.rules = abi::Rules::new(crate::aot_abi::FROM_END, crate::aot_abi::CODE_POINTS, abi::NumberFormat::Repr);
        for (k, one) in [(Kind::Int, Const::Int(1)), (Kind::Int32, Const::Int32(1))] {
            t.states.insert(node, BTreeMap::from([(0, k), (1, k)]));
            t.acts.insert(5, vec![Act::Arith(Arith::Add, 0, 0, Rhs::Const(one))]);
            assert!(Plan::find(&t, node, 6).is_some());
            t.acts.insert(5, vec![Act::Arith(Arith::Add, 0, 0, Rhs::Const(Const::Num(1.0)))]);
            assert!(Plan::find(&t, node, 6).is_none());
            t.acts.insert(5, vec![Act::Step(0, 0, 1)]);
            assert!(Plan::find(&t, node, 6).is_some());
            t.states.get_mut(&node).unwrap().insert(1, Kind::Bool);
            assert!(Plan::find(&t, node, 6).is_none());
        }
    }
}
