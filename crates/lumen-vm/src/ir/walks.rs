//! Runs library methods that call a function for each element as loops.
//!
//! A call of a declared method such as [`Intrinsic::ListFind`] with a function that is known becomes a loop with
//! an ordinary call of that function in it, which later passes know as well as any other call. Before the loop
//! one test tells whether the receiver is an ordinary container and the method that of the library
//! ([`Op::RunsNative`]). When it is not, the call happens as it was written.
//!
//! The loops do what [`Rules::LIVE_CALLBACK_ITEMS`] says, and only calls that follow it become loops: the length is
//! read once, each element just before its turn, and an element that is missing by then is passed by, except
//! by a search. The function can change the container and all it inherits from, so elements are read and looked
//! for with the operations of the language.
//!
//! A sort is a merge of ever longer runs of positions, so that no element moves before the function has compared
//! them all. When it fails, the list is as it was.
use super::settled::{self, Settled};
use super::splice::{keeps, replace_with, Sequence, Straight};
use super::{opt, Arith, Compare, Const, FuncId, Function, Global, Hook, Intrinsic, Kinds, Module, Op, Operand, Over, Reg, Results, Rules, Spread};
use crate::aot_abi::{dynamic as abi, ZERO_BASED};
use std::collections::BTreeMap;

/// Functions of more instructions, and those with more registers, keep their calls.
const MOST_CODE: usize = 20_000;
const MOST_REGS: usize = 8_000;
/// A list of a given length that is made at once holds at most this many elements here.
const MOST_BUILT: usize = 1 << 24;
/// Shorter lists are sorted by a call, which needs no lists beside them.
const LEAST_SORTED: usize = 8;
/// Two runs of at least this length are not merged when the end of one and the start of the other are in order, and
/// are merged from both ends when they are not.
const LEAST_SEAM: usize = 8;
/// Longer functions are not written twice into a merge from both ends.
const MOST_TWICE: usize = 24;

pub(crate) fn module(m: &mut Module) {
    if !m.rule_sets().iter().any(|r| r.has(Rules::LIVE_CALLBACK_ITEMS)) { return; }
    if !m.library.methods.iter().any(|&(_, _, id)| walks(id)) && !Global::any_intrinsic(&m.library.globals, |_, id| id == Intrinsic::ListFrom) { return; }
    let settled = settled::module(m);
    for id in 0..m.functions.len() {
        let f = &m.functions[id];
        if f.traits.elsewhere || f.code.len() > MOST_CODE || f.regs > MOST_REGS { continue; }
        let straight = Straight::of(f);
        let mut found: BTreeMap<usize, Walk> = (0..f.code.len()).filter_map(|pc| Some((pc, walk(m, &settled, &straight, id, pc)?))).collect();
        if found.is_empty() { continue; }
        let f = &mut m.functions[id];
        let t = Temps::from(f.regs);
        f.regs = if found.values().any(|w| w.ids.iter().any(|&id| sorts(id))) { SortTemps::from(&t).end() } else { t.end() };
        replace_with(f, |pc, op, out| match found.remove(&pc) {
            Some(w) => w.write(&t, op).finish(out),
            None => {
                out.push(op);
                vec![]
            }
        });
        // A failure leaves a function that does the same.
        let _ = opt::function(m, id, true);
    }
}

/// Whether a method with this function becomes a loop.
fn walks(id: Intrinsic) -> bool {
    use Intrinsic as I;
    matches!(id, I::ListSome | I::ListEvery | I::ListFind | I::ListFindIndex | I::ListFindLast | I::ListFindLastIndex | I::ListFilter
        | I::ListMap | I::ListForEach | I::ListReduce | I::ListReduceRight | I::ListFlatMap | I::MapForEach) || sorts(id)
}

fn sorts(id: Intrinsic) -> bool { matches!(id, Intrinsic::ListSort | Intrinsic::ListSorted) }

/// The registers of the loops of a function.
struct Temps {
    test: Reg,
    at: Reg,
    count: Reg,
    zero: Reg,
    item: Reg,
    result: Reg,
    /// The list that is made, or the value that is folded.
    made: Reg,
    this: Reg,
    /// The position and length of a list that is spread, or an iterator and its flag.
    inner: Reg,
    length: Reg,
    /// Two in a row.
    pair: Reg,
}

impl Temps {
    const COUNT: usize = 12;
    fn from(r: Reg) -> Self {
        Self {
            test: r, at: r + 1, count: r + 2, zero: r + 3, item: r + 4, result: r + 5, made: r + 6, this: r + 7, inner: r + 8, length: r + 9,
            pair: r + 10,
        }
    }
    fn end(&self) -> Reg { self.test + Self::COUNT }
}

/// The registers of one end of a merge: the next positions of both runs, and where the next one of the result goes.
#[derive(Clone, Copy)]
struct End {
    left: Reg,
    right: Reg,
    out: Reg,
    /// The positions that are compared, what is at them, and what the function says.
    places: [Reg; 2],
    items: [Reg; 2],
    result: Reg,
    /// Where `left` and `right` go on, and the position that is taken.
    next: [Reg; 2],
    chosen: Reg,
}

impl End {
    const COUNT: usize = 11;
    fn from(r: Reg) -> Self {
        Self { left: r, right: r + 1, out: r + 2, places: [r + 3, r + 4], items: [r + 5, r + 6], result: r + 7, next: [r + 8, r + 9], chosen: r + 10 }
    }
}

/// The registers of the sorts of a function, behind the others.
struct SortTemps {
    /// What is compared, and the positions in order. These lie in a list with room for two orders: one is read while
    /// the other is written.
    values: Reg,
    places: Reg,
    /// Where the order that is read starts, and the one that is written.
    from: Reg,
    to: Reg,
    /// The length of the runs that are merged, and where the first of two starts.
    width: Reg,
    low: Reg,
    left_end: Reg,
    right_end: Reg,
    /// Only the end of one run and the start of the other are compared.
    seam: Reg,
    limit: Reg,
    /// A merge from one end, and one from both.
    one: End,
    both: [End; 2],
}

impl SortTemps {
    const COUNT: usize = 10 + 3 * End::COUNT;
    fn from(t: &Temps) -> Self {
        let r = t.end();
        let end = |i| End::from(r + 10 + i * End::COUNT);
        Self {
            values: r, places: r + 1, from: r + 2, to: r + 3, width: r + 4, low: r + 5, left_end: r + 6, right_end: r + 7, seam: r + 8, limit: r + 9,
            one: end(0), both: [end(1), end(2)],
        }
    }
    fn end(&self) -> Reg { self.values + Self::COUNT }
}

/// A call that becomes a loop.
struct Walk {
    /// What the method can be, by the kind of the receiver. Empty for a list of a given length.
    ids: Vec<Intrinsic>,
    rules: Rules,
    callee: Reg,
    on: Reg,
    /// The second argument: the receiver of the function, or the first value of a fold.
    second: Option<Reg>,
    function: Reg,
    /// The register holds a closure for certain, and no variable that can still be unset.
    direct: bool,
    /// The function takes a receiver, and this many arguments make a difference to it.
    method: bool,
    takes: usize,
    /// The function is short.
    twice: bool,
    dst: Option<Reg>,
    /// The name that tells how a value is iterated.
    iterated: Option<String>,
}

/// The function that `r` holds before `pc`, a register that holds it then, and whether that is a closure for certain
/// and no variable that can still be unset.
pub(super) fn function(settled: &Settled, straight: &Straight, id: FuncId, f: &Function, pc: usize, r: Reg) -> Option<(FuncId, Reg, bool)> {
    let (at, made) = straight.origin(f, pc, r)?;
    let (g, direct) = match f.code[at].op {
        Op::Closure { function, .. } => (function, true),
        Op::GetCapture { index, .. } | Op::GetCapturedCell { index, .. } => (settled.capture(id, index)?, false),
        Op::GetCell { cell, .. } => (settled.register(id, cell)?, false),
        _ => return None,
    };
    Some((g, if keeps(f, at, pc, made) { made } else { r }, direct))
}

fn walk(m: &Module, settled: &Settled, straight: &Straight, id: FuncId, pc: usize) -> Option<Walk> {
    let f = &m.functions[id];
    let Op::Call { callee, receiver: Some(on), args, results: Results::To { first, count: count @ (0 | 1) } } = &f.code[pc].op else { return None };
    let rules = m.rules_at(f, pc);
    if args.open || !(1..=2).contains(&args.regs.len()) || !rules.has(Rules::LIVE_CALLBACK_ITEMS) || rules.index() != ZERO_BASED
        || rules.has(Rules::TRACE_FRAMES) || rules.has(Rules::CHECKED_ARITY) || rules.has(Rules::FIELD_ROLES) { return None; }
    let (at, _) = straight.origin(f, pc, *callee)?;
    let Op::GetField { name: Const::Text(name), called: true, .. } = &f.code[at].op else { return None };
    let mut ids = vec![];
    for (kind, declared, id) in &m.library.methods {
        let kind = matches!(*kind, abi::ON_LIST | abi::ON_MAP | abi::ON_SET);
        if kind && walks(*id) && declared.as_bytes() == &name[..] && !ids.contains(id) { ids.push(*id); }
    }
    // A second argument of a sort, and a result of the function that is no number, mean something else elsewhere.
    if args.regs.len() != 1 || !rules.has(Rules::COERCES_TO_NUMBER) { ids.retain(|&id| !sorts(id)); }
    let named = |n: &str, id: Intrinsic| id == Intrinsic::ListFrom && n.as_bytes() == &name[..];
    let builds = ids.is_empty() && rules.has(Rules::ARRAY_LIKE_INPUTS) && Global::any_intrinsic(&m.library.globals, named)
        && args.regs.len() == 2 && sized(f, straight, pc, args.regs[0]);
    if ids.is_empty() && !builds { return None; }
    let (g, function, direct) = function(settled, straight, id, f, pc, args.regs[usize::from(builds)])?;
    let g = &m.functions[g];
    let t = &g.traits;
    if t.generator || t.asynchronous || t.promise || t.collects_named || t.traced || t.elsewhere || g.only_named != 0 { return None; }
    let method = t.method;
    let second = args.regs.get(1).copied().filter(|_| !builds);
    // The method of a map or set does not hand on a receiver.
    if method && second.is_some() { ids.retain(|&id| id != Intrinsic::MapForEach); }
    if ids.is_empty() && !builds { return None; }
    let sees_all = t.variadic || t.marks_missing || g.code.iter().any(|i| matches!(i.op, Op::ArgCount { .. }));
    Some(Walk {
        ids, rules, callee: *callee, on: if builds { args.regs[0] } else { *on }, second, function, direct, method,
        takes: if sees_all { usize::MAX } else { g.params.saturating_sub(usize::from(method)) },
        twice: g.code.len() <= MOST_TWICE,
        dst: (*count == 1).then_some(*first),
        iterated: m.library.hooks.iter().find(|(h, _)| *h == Hook::Iterate).map(|(_, name)| name.clone()),
    })
}

/// Whether `r` holds an object of this function that has a length and nothing else.
fn sized(f: &Function, straight: &Straight, pc: usize, r: Reg) -> bool {
    let Some((at, _)) = straight.origin(f, pc, r) else { return false };
    let Op::New { kind: abi::OBJECT, items, .. } = &f.code[at].op else { return false };
    let [key, _] = items[..] else { return false };
    // The object is still as it was made: only the call sees it.
    let mut seen = false;
    for (here, i) in f.code.iter().enumerate().take(pc).skip(at + 1) {
        if matches!(i.op, Op::Copy { .. }) { continue; }
        i.op.visit(&mut |x, written| seen |= !written && straight.origin(f, here, x).is_some_and(|o| o.0 == at));
    }
    !seen && straight.origin(f, at, key).is_some_and(|(at, _)| matches!(&f.code[at].op, Op::Const { value: Const::Text(name), .. } if name == b"length"))
}

impl Walk {
    fn number(&self, s: &mut Sequence, dst: Reg, n: usize) {
        s.op(Op::Const { dst, value: if self.rules.has(Rules::DOUBLE_NUMBERS) { Const::Num(n as f64) } else { Const::Int(n as i64) } });
    }

    fn step(&self, s: &mut Sequence, r: Reg, op: Arith) {
        let one = if self.rules.has(Rules::DOUBLE_NUMBERS) { Const::Num(1.0) } else { Const::Int(1) };
        s.op(Op::Binary { dst: r, op, lhs: r, rhs: one.into(), in_place: false });
    }

    /// Call the function with those of `args` that it can see.
    fn call(&self, s: &mut Sequence, dst: Reg, this: Reg, args: &[Reg]) {
        s.op(Op::Call {
            callee: self.function, receiver: self.method.then_some(this), args: args[..self.takes.min(args.len())].to_vec().into(),
            results: Results::one(dst),
        });
    }

    fn give(&self, s: &mut Sequence, op: impl FnOnce(Reg) -> Op) { if let Some(dst) = self.dst { s.op(op(dst)); } }

    fn append(s: &mut Sequence, to: Reg, item: Reg) { s.op(Op::Append { to, items: [item].into() }); }

    /// The tests, then the call `op` itself for when none of the loops can run, then the loops. The call comes
    /// before the loops, which can write over the register of its callee: others look back from it for the method.
    fn write(&self, t: &Temps, op: Op) -> Sequence {
        let mut s = Sequence::default();
        let (call, done) = (s.label(), s.label());
        if !self.direct {
            s.op(Op::IsKind { dst: t.test, src: self.function, kinds: Kinds::of(&[abi::ON_FUNCTION]), negate: false });
            s.branch(Op::Branch { test: t.test, when: false, to: 0 }, call);
        }
        let mut loops = vec![];
        if self.ids.is_empty() {
            let run = s.label();
            self.sized(&mut s, t, call);
            s.jump(run);
            loops.push((run, None));
        }
        for &id in &self.ids {
            let run = s.label();
            s.op(Op::RunsNative { dst: t.test, callee: self.callee, id, on: Some(self.on) });
            if sorts(id) {
                let other = s.label();
                s.branch(Op::Branch { test: t.test, when: false, to: 0 }, other);
                s.op(Op::Length { dst: t.length, src: self.on });
                self.number(&mut s, t.zero, LEAST_SORTED);
                s.branch(Op::BranchCompare { op: Compare::Ge, lhs: t.length, rhs: t.zero, when: true, to: 0 }, run);
                s.bind(other);
            } else { s.branch(Op::Branch { test: t.test, when: true, to: 0 }, run); }
            loops.push((run, Some(id)));
        }
        s.bind(call);
        s.op(op.clone());
        s.jump(done);
        for (run, id) in loops {
            s.bind(run);
            if self.method { s.op(Op::Const { dst: t.this, value: Const::Nil }); }
            match id {
                None => self.build(&mut s, t, done),
                Some(Intrinsic::MapForEach) => self.entries(&mut s, t, done),
                Some(id) if sorts(id) => self.sort(&mut s, t, id, done),
                Some(id) => self.items(&mut s, t, id, done, &op),
            }
        }
        s.bind(done);
        s
    }

    /// The methods of a list. A fold without a first value of a list without elements is the call `op`.
    fn items(&self, s: &mut Sequence, t: &Temps, id: Intrinsic, done: usize, op: &Op) {
        use Intrinsic as I;
        let folds = matches!(id, I::ListReduce | I::ListReduceRight);
        let backwards = matches!(id, I::ListReduceRight | I::ListFindLast | I::ListFindLastIndex);
        let searches = matches!(id, I::ListFind | I::ListFindIndex | I::ListFindLast | I::ListFindLastIndex);
        let makes = matches!(id, I::ListMap | I::ListFilter | I::ListFlatMap);
        let this = self.second.filter(|_| !folds).unwrap_or(t.this);
        let visit = [t.item, t.at, self.on];
        let [head, next, end, hit] = std::array::from_fn(|_| s.label());

        s.op(Op::Length { dst: t.count, src: self.on });
        if backwards {
            s.op(Op::Copy { dst: t.at, src: t.count });
            self.number(s, t.zero, 0);
        } else { self.number(s, t.at, 0); }
        if makes { s.op(Op::New { dst: t.made, kind: abi::LIST, items: vec![] }); }
        if folds {
            match self.second {
                Some(src) => s.op(Op::Copy { dst: t.made, src }),
                None => s.op(Op::Const { dst: t.inner, value: Const::Bool(false) }),
            }
        }
        s.bind(head);
        if backwards {
            s.branch(Op::BranchCompare { op: Compare::Gt, lhs: t.at, rhs: t.zero, when: false, to: 0 }, end);
            self.step(s, t.at, Arith::Sub);
        } else {
            s.branch(Op::BranchCompare { op: Compare::Lt, lhs: t.at, rhs: t.count, when: false, to: 0 }, end);
        }
        s.op(Op::GetIndex { dst: t.item, on: self.on, key: t.at });
        if !searches {
            let present = s.label();
            s.branch(Op::BranchNil { test: t.item, when: false, empty: false, to: 0 }, present);
            s.op(Op::library(t.test, I::HasAttribute, [self.on, t.at]));
            s.branch(Op::Branch { test: t.test, when: true, to: 0 }, present);
            if id == I::ListMap {
                s.op(Op::Const { dst: t.test, value: Const::Hole });
                Self::append(s, t.made, t.test);
            }
            s.jump(next);
            s.bind(present);
        }
        match id {
            I::ListReduce | I::ListReduceRight => {
                if self.second.is_none() {
                    let fold = s.label();
                    s.branch(Op::Branch { test: t.inner, when: true, to: 0 }, fold);
                    s.op(Op::Copy { dst: t.made, src: t.item });
                    s.op(Op::Const { dst: t.inner, value: Const::Bool(true) });
                    s.jump(next);
                    s.bind(fold);
                }
                self.call(s, t.made, this, &[t.made, t.item, t.at, self.on]);
            }
            _ => self.call(s, t.result, this, &visit),
        }
        match id {
            I::ListEvery => s.branch(Op::Branch { test: t.result, when: false, to: 0 }, hit),
            I::ListSome | I::ListFind | I::ListFindIndex | I::ListFindLast | I::ListFindLastIndex =>
                s.branch(Op::Branch { test: t.result, when: true, to: 0 }, hit),
            I::ListFilter => {
                s.branch(Op::Branch { test: t.result, when: false, to: 0 }, next);
                Self::append(s, t.made, t.item);
            }
            I::ListMap => Self::append(s, t.made, t.result),
            I::ListFlatMap => self.spread(s, t, next),
            _ => {}
        }
        s.bind(next);
        if !backwards { self.step(s, t.at, Arith::Add); }
        s.jump(head);

        s.bind(end);
        match id {
            I::ListEvery | I::ListSome => self.give(s, |dst| Op::Const { dst, value: Const::Bool(id == I::ListEvery) }),
            I::ListFindIndex | I::ListFindLastIndex => {
                let none = if self.rules.has(Rules::DOUBLE_NUMBERS) { Const::Num(-1.0) } else { Const::Int(-1) };
                self.give(s, |dst| Op::Const { dst, value: none });
            }
            I::ListMap | I::ListFilter | I::ListFlatMap => self.give(s, |dst| Op::Copy { dst, src: t.made }),
            I::ListReduce | I::ListReduceRight => {
                // Nothing has happened yet, so the method itself can fail.
                let folded = s.label();
                if self.second.is_none() {
                    s.branch(Op::Branch { test: t.inner, when: true, to: 0 }, folded);
                    s.op(op.clone());
                    s.jump(done);
                }
                s.bind(folded);
                self.give(s, |dst| Op::Copy { dst, src: t.made });
            }
            _ => self.give(s, |dst| Op::Const { dst, value: Const::Nil }),
        }
        s.jump(done);
        s.bind(hit);
        if searches || matches!(id, I::ListEvery | I::ListSome) {
            self.give(s, |dst| match id {
                I::ListEvery | I::ListSome => Op::Const { dst, value: Const::Bool(id == I::ListSome) },
                I::ListFind | I::ListFindLast => Op::Copy { dst, src: t.item },
                _ => Op::Copy { dst, src: t.at },
            });
            s.jump(done);
        }
    }

    /// Append the result, or the elements of a list.
    fn spread(&self, s: &mut Sequence, t: &Temps, next: usize) {
        let [head, whole] = std::array::from_fn(|_| s.label());
        s.op(Op::IsKind { dst: t.test, src: t.result, kinds: Kinds::of(&[abi::ON_LIST]), negate: false });
        s.branch(Op::Branch { test: t.test, when: false, to: 0 }, whole);
        s.op(Op::Length { dst: t.length, src: t.result });
        self.number(s, t.inner, 0);
        s.bind(head);
        s.branch(Op::BranchCompare { op: Compare::Lt, lhs: t.inner, rhs: t.length, when: false, to: 0 }, next);
        s.op(Op::GetIndex { dst: t.item, on: t.result, key: t.inner });
        Self::append(s, t.made, t.item);
        self.step(s, t.inner, Arith::Add);
        s.jump(head);
        s.bind(whole);
        Self::append(s, t.made, t.result);
    }

    /// The entries of a map, or the members of a set as keys and values.
    fn entries(&self, s: &mut Sequence, t: &Temps, done: usize) {
        let [head, end] = std::array::from_fn(|_| s.label());
        s.op(Op::Iterate { dst: t.inner, src: self.on, over: Over::Pairs });
        s.bind(head);
        s.op(Op::Next { dst: t.item, iterator: t.inner, has: t.length });
        s.branch(Op::Branch { test: t.length, when: false, to: 0 }, end);
        s.op(Op::Unpack { first: t.pair, count: 2, src: t.item, how: Spread::Pad });
        self.call(s, t.result, t.this, &[t.pair + 1, t.pair, self.on]);
        s.jump(head);
        s.bind(end);
        self.give(s, |dst| Op::Const { dst, value: Const::Nil });
        s.jump(done);
    }

    fn plus(s: &mut Sequence, dst: Reg, lhs: Reg, rhs: Reg) {
        s.op(Op::Binary { dst, op: Arith::Add, lhs, rhs: Operand::Reg(rhs), in_place: false });
    }

    /// `length` elements in order.
    fn sort(&self, s: &mut Sequence, t: &Temps, id: Intrinsic, done: usize) {
        let less = |lhs, rhs, when| Op::BranchCompare { op: Compare::Lt, lhs, rhs, when, to: 0 };
        let [pass, pair, merge, compare, pick, rest, last, passed, end] = std::array::from_fn(|_| s.label());
        let w = SortTemps::from(t);
        let one = w.one;

        s.op(Op::library(w.values, Intrinsic::SortValues, [self.on]));
        s.op(Op::Length { dst: t.count, src: w.values });
        s.op(Op::library(w.places, Intrinsic::SortPlaces, [t.count]));
        self.number(s, t.zero, 0);
        self.number(s, w.from, 0);
        s.op(Op::Copy { dst: w.to, src: t.count });
        self.number(s, w.width, 1);

        s.bind(pass);
        s.branch(less(w.width, t.count, false), end);
        self.number(s, w.low, 0);

        // Two runs from `low` on. The last ones can be shorter, or missing.
        s.bind(pair);
        s.branch(less(w.low, t.count, false), passed);
        Self::plus(s, one.left, w.from, w.low);
        Self::plus(s, one.out, w.to, w.low);
        for end in [w.left_end, w.right_end] {
            let within = s.label();
            Self::plus(s, w.low, w.low, w.width);
            s.branch(less(w.low, t.count, true), within);
            s.op(Op::Copy { dst: w.low, src: t.count });
            s.bind(within);
            Self::plus(s, end, w.from, w.low);
        }
        s.op(Op::Copy { dst: one.right, src: w.left_end });
        s.branch(less(one.right, w.right_end, false), rest);
        s.op(Op::Const { dst: w.seam, value: Const::Bool(false) });
        self.number(s, w.limit, LEAST_SEAM);
        s.branch(less(w.width, w.limit, true), merge);
        s.op(Op::Const { dst: w.seam, value: Const::Bool(true) });
        s.op(Op::Copy { dst: one.places[0], src: w.left_end });
        self.step(s, one.places[0], Arith::Sub);
        s.op(Op::GetIndex { dst: one.places[0], on: w.places, key: one.places[0] });
        s.jump(compare);

        s.bind(merge);
        s.op(Op::GetIndex { dst: one.places[0], on: w.places, key: one.left });
        s.bind(compare);
        s.op(Op::GetIndex { dst: one.places[1], on: w.places, key: one.right });
        self.compare(s, t, &w, one);
        s.branch(Op::Branch { test: w.seam, when: false, to: 0 }, pick);
        s.op(Op::Const { dst: w.seam, value: Const::Bool(false) });
        s.branch(less(one.result, t.zero, false), rest);
        if self.twice { self.merge_both(s, t, &w, pair); }
        s.jump(merge);
        s.bind(pick);
        self.take(s, t, &w, one, false);
        s.branch(less(one.left, w.left_end, false), last);
        s.branch(less(one.right, w.right_end, true), merge);

        s.bind(rest);
        self.copy(s, &w, one.left, w.left_end);
        s.bind(last);
        self.copy(s, &w, one.right, w.right_end);
        s.jump(pair);

        s.bind(passed);
        s.op(Op::Copy { dst: t.at, src: w.from });
        s.op(Op::Copy { dst: w.from, src: w.to });
        s.op(Op::Copy { dst: w.to, src: t.at });
        Self::plus(s, w.width, w.width, w.width);
        s.jump(pass);

        s.bind(end);
        let list = if id == Intrinsic::ListSort { self.on } else {
            s.op(Op::Const { dst: t.item, value: Const::Nil });
            t.item
        };
        s.op(Op::library(t.result, Intrinsic::SortDone, [list, w.values, w.places, w.from, t.length]));
        self.give(s, |dst| Op::Copy { dst, src: t.result });
        s.jump(done);
    }

    /// Compare what is at the two positions of `e`. The function gets the later of two elements first, as the call gives
    /// them to it.
    fn compare(&self, s: &mut Sequence, t: &Temps, w: &SortTemps, e: End) {
        for (item, at) in e.items.into_iter().zip(e.places) { s.op(Op::GetIndex { dst: item, on: w.values, key: at }); }
        self.call(s, e.result, t.this, &[e.items[1], e.items[0]]);
        // This converts the result.
        let nothing = if self.rules.has(Rules::DOUBLE_NUMBERS) { Const::Num(0.0) } else { Const::Int(0) };
        s.op(Op::Binary { dst: e.result, op: Arith::Sub, lhs: e.result, rhs: nothing.into(), in_place: false });
    }

    /// Write the position that comes first, or the one that comes last. Which one that is cannot be predicted, so all
    /// that depends on it is to be chosen without a jump.
    fn take(&self, s: &mut Sequence, t: &Temps, w: &SortTemps, e: End, backwards: bool) {
        let [right, store] = std::array::from_fn(|_| s.label());
        let step = if backwards { Arith::Sub } else { Arith::Add };
        for (dst, src) in e.next.into_iter().zip([e.left, e.right]) {
            s.op(Op::Copy { dst, src });
            self.step(s, dst, step);
        }
        s.branch(Op::BranchCompare { op: Compare::Lt, lhs: e.result, rhs: t.zero, when: !backwards, to: 0 }, right);
        s.op(Op::Copy { dst: e.chosen, src: e.places[0] });
        s.op(Op::Copy { dst: e.left, src: e.next[0] });
        s.jump(store);
        s.bind(right);
        s.op(Op::Copy { dst: e.chosen, src: e.places[1] });
        s.op(Op::Copy { dst: e.right, src: e.next[1] });
        s.bind(store);
        s.op(Op::SetIndex { on: w.places, key: e.out, src: e.chosen });
        self.step(s, e.out, step);
    }

    /// Merge two runs of the same length from both ends, then go to `pair`. The comparisons at one end do not wait for
    /// those at the other. Each end takes as many as there are in one run, so it cannot get past the runs. When the ends
    /// do not meet, the function contradicts itself, and this goes on behind it with nothing done.
    fn merge_both(&self, s: &mut Sequence, t: &Temps, w: &SortTemps, pair: usize) {
        let compare = |op, lhs, rhs, when| Op::BranchCompare { op, lhs, rhs, when, to: 0 };
        let [head, other] = std::array::from_fn(|_| s.label());
        let [first, last] = w.both;
        Self::plus(s, last.right, w.left_end, w.width);
        s.branch(compare(Compare::Lt, w.right_end, last.right, true), other);
        s.op(Op::Copy { dst: last.left, src: w.left_end });
        s.op(Op::Copy { dst: last.out, src: w.one.out });
        for _ in 0..2 { Self::plus(s, last.out, last.out, w.width); }
        for r in [last.left, last.right, last.out] { self.step(s, r, Arith::Sub); }
        for (dst, src) in [(first.left, w.one.left), (first.right, w.one.right), (first.out, w.one.out)] { s.op(Op::Copy { dst, src }); }
        s.bind(head);
        for e in w.both {
            for (place, at) in e.places.into_iter().zip([e.left, e.right]) { s.op(Op::GetIndex { dst: place, on: w.places, key: at }); }
            self.compare(s, t, w, e);
        }
        self.take(s, t, w, first, false);
        self.take(s, t, w, last, true);
        s.branch(compare(Compare::Lt, first.out, last.out, true), head);
        s.branch(compare(Compare::Gt, first.left, last.left, false), other);
        s.branch(compare(Compare::Gt, first.right, last.right, true), pair);
        s.bind(other);
    }

    /// The positions from `at` up to `end` come next.
    fn copy(&self, s: &mut Sequence, w: &SortTemps, at: Reg, end: Reg) {
        let [head, done] = std::array::from_fn(|_| s.label());
        let e = w.one;
        s.bind(head);
        s.branch(Op::BranchCompare { op: Compare::Lt, lhs: at, rhs: end, when: false, to: 0 }, done);
        s.op(Op::GetIndex { dst: e.chosen, on: w.places, key: at });
        s.op(Op::SetIndex { on: w.places, key: e.out, src: e.chosen });
        self.step(s, e.out, Arith::Add);
        self.step(s, at, Arith::Add);
        s.jump(head);
        s.bind(done);
    }

    /// Go to `other` unless the call makes a list of the length that the object in `on` has.
    fn sized(&self, s: &mut Sequence, t: &Temps, other: usize) {
        s.op(Op::RunsNative { dst: t.test, callee: self.callee, id: Intrinsic::ListFrom, on: None });
        s.branch(Op::Branch { test: t.test, when: false, to: 0 }, other);
        if let Some(name) = &self.iterated {
            s.op(Op::GetField { dst: t.test, on: self.on, name: Const::text(name), called: false });
            s.branch(Op::BranchNil { test: t.test, when: false, empty: false, to: 0 }, other);
        }
        s.op(Op::GetField { dst: t.count, on: self.on, name: Const::text("length"), called: false });
        s.op(Op::library(t.test, Intrinsic::IsInteger, [t.count]));
        s.branch(Op::Branch { test: t.test, when: false, to: 0 }, other);
        self.number(s, t.zero, 0);
        s.branch(Op::BranchCompare { op: Compare::Ge, lhs: t.count, rhs: t.zero, when: false, to: 0 }, other);
        self.number(s, t.zero, MOST_BUILT);
        s.branch(Op::BranchCompare { op: Compare::Le, lhs: t.count, rhs: t.zero, when: false, to: 0 }, other);
    }

    /// A list of `count` elements that the function gives.
    fn build(&self, s: &mut Sequence, t: &Temps, done: usize) {
        let [head, end] = std::array::from_fn(|_| s.label());
        s.op(Op::New { dst: t.made, kind: abi::LIST, items: vec![] });
        self.number(s, t.at, 0);
        s.bind(head);
        s.branch(Op::BranchCompare { op: Compare::Lt, lhs: t.at, rhs: t.count, when: false, to: 0 }, end);
        s.op(Op::GetIndex { dst: t.item, on: self.on, key: t.at });
        self.call(s, t.result, t.this, &[t.item, t.at]);
        Self::append(s, t.made, t.result);
        self.step(s, t.at, Arith::Add);
        s.jump(head);
        s.bind(end);
        self.give(s, |dst| Op::Copy { dst, src: t.made });
        s.jump(done);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{Args, Builder};

    const RULES: Rules = Rules::LIVE_CALLBACK_ITEMS.with(Rules::DOUBLE_NUMBERS).with(Rules::ARRAY_LIKE_INPUTS).with(Rules::COERCES_TO_NUMBER);

    #[derive(Clone, Debug, PartialEq)]
    enum V { C(Const), L(Vec<Const>), Function }

    fn num(n: f64) -> V { V::C(Const::Num(n)) }
    fn list(items: &[f64]) -> Vec<Const> { items.iter().map(|&n| Const::Num(n)).collect() }

    fn library(m: &mut Module) {
        use Intrinsic as I;
        m.rules = RULES;
        m.library.methods = [
            ("some", I::ListSome), ("every", I::ListEvery), ("find", I::ListFind), ("findIndex", I::ListFindIndex), ("findLast", I::ListFindLast),
            ("findLastIndex", I::ListFindLastIndex), ("filter", I::ListFilter), ("map", I::ListMap), ("each", I::ListForEach),
            ("reduce", I::ListReduce), ("reduceRight", I::ListReduceRight), ("flatMap", I::ListFlatMap), ("size", I::ListCount),
            ("sort", I::ListSort), ("sorted", I::ListSorted),
        ].iter().map(|&(name, id)| (abi::ON_LIST, name.to_string(), id)).collect();
        m.library.methods.push((abi::ON_MAP, "each".into(), I::MapForEach));
        m.library.methods.push((abi::ON_SET, "each".into(), I::MapForEach));
        m.library.globals = vec![("list".into(), Global::Library(vec![("from".into(), Global::Value(Const::Native(I::ListFrom)))]))];
    }

    /// A program that returns `on.name(callback, second)`, where the callback takes `takes` arguments.
    fn program(name: &str, takes: usize, second: bool, change: impl FnOnce(&mut Function)) -> Module {
        let mut g = Builder::new("callback", takes);
        change(g.function());
        g.ret([0]);
        let mut b = Builder::new("main", 0);
        let (on, callee, f, extra, out) = (b.reg(), b.reg(), b.reg(), b.reg(), b.reg());
        b.get_global(on, "input");
        b.emit(Op::GetField { dst: callee, on, name: Const::text(name), called: true });
        b.emit(Op::Closure { dst: f, function: 1, captures: vec![] });
        b.constant(extra, Const::Num(100.0));
        let args: Args = if second { [f, extra].into() } else { [f].into() };
        b.emit(Op::Call { callee, receiver: Some(on), args, results: Results::one(out) });
        b.ret([out]);
        let mut m = Module { functions: vec![b.finish().unwrap(), g.finish().unwrap()], init: vec![0], ..Module::default() };
        library(&mut m);
        m.check().unwrap();
        module(&mut m);
        m.check().unwrap();
        m
    }

    fn loops(m: &Module) -> usize { m.functions[0].code.iter().filter(|i| matches!(i.op, Op::RunsNative { .. })).count() }

    /// What the first function returns for the list `input`. `callback` gets the list and its arguments. None
    /// when the call was made as it was written.
    fn run(m: &Module, mut input: Vec<Const>, callback: &mut dyn FnMut(&mut Vec<Const>, &[V]) -> V) -> Option<V> {
        let f = &m.functions[0];
        let mut regs = vec![V::C(Const::Nil); f.regs];
        // The registers that hold the input.
        let mut shared = std::collections::BTreeSet::new();
        let (mut pc, mut fuel) = (0, 100_000);
        let truth = |v: &V| !matches!(v, V::C(Const::Nil | Const::Hole | Const::Bool(false))) && *v != num(0.0);
        let item = |items: &[Const], key: &V| match key {
            V::C(Const::Num(n)) => items.get(*n as usize).filter(|c| **c != Const::Hole).cloned(),
            _ => panic!("no position"),
        };
        loop {
            fuel -= 1;
            assert!(fuel > 0, "the loop does not end:\n{m}");
            let op = &f.code[pc].op;
            pc += 1;
            let mut set = |regs: &mut Vec<V>, dst: Reg, v: V| { shared.remove(&dst); regs[dst] = v; };
            match op {
                Op::Nop => {}
                Op::GetGlobal { dst, .. } => { set(&mut regs, *dst, V::Function); shared.insert(*dst); }
                Op::GetField { dst, .. } | Op::Closure { dst, .. } => set(&mut regs, *dst, V::Function),
                Op::RunsNative { dst, .. } => set(&mut regs, *dst, V::C(Const::Bool(true))),
                Op::Const { dst, value } => set(&mut regs, *dst, V::C(value.clone())),
                Op::Copy { dst, src } => {
                    regs[*dst] = regs[*src].clone();
                    if shared.contains(src) { shared.insert(*dst); } else { shared.remove(dst); }
                }
                Op::New { dst, .. } => set(&mut regs, *dst, V::L(vec![])),
                Op::Length { dst, src } => {
                    let n = if shared.contains(src) { input.len() } else if let V::L(l) = &regs[*src] { l.len() } else { panic!("no list") };
                    shared.remove(dst);
                    regs[*dst] = num(n as f64);
                }
                Op::GetIndex { dst, on, key } => {
                    let v = if shared.contains(on) { item(&input, &regs[*key]) } else if let V::L(l) = &regs[*on] { item(l, &regs[*key]) } else { panic!("no list") };
                    shared.remove(dst);
                    regs[*dst] = V::C(v.unwrap_or(Const::Nil));
                }
                Op::Library { dst, id: Intrinsic::HasAttribute, args } => {
                    let has = item(&input, &regs[args[1]]).is_some();
                    set(&mut regs, *dst, V::C(Const::Bool(has)));
                }
                Op::Library { dst, id: Intrinsic::SortValues, .. } => set(&mut regs, *dst, V::L(input.iter().filter(|c| **c != Const::Nil).cloned().collect())),
                Op::Library { dst, id: Intrinsic::SortPlaces, args } => {
                    let V::C(Const::Num(n)) = regs[args[0]] else { panic!("no count") };
                    set(&mut regs, *dst, V::L((0..n as usize * 2).map(|i| Const::Num(if i < n as usize { i as f64 } else { -1.0 })).collect()));
                }
                Op::Library { dst, id: Intrinsic::SortDone, args } => {
                    let (V::L(values), V::L(places), V::C(Const::Num(first)), V::C(Const::Num(length))) =
                        (&regs[args[1]], &regs[args[2]], &regs[args[3]], &regs[args[4]]) else { panic!("no sort") };
                    let mut sorted: Vec<Const> = (0..values.len()).map(|i| item(values, &V::C(places[*first as usize + i].clone())).unwrap()).collect();
                    sorted.resize(*length as usize, Const::Nil);
                    if regs[args[0]] != V::C(Const::Nil) { input = sorted.clone(); }
                    set(&mut regs, *dst, V::L(sorted));
                }
                Op::IsKind { dst, src, kinds, .. } => {
                    let is = if *kinds == Kinds::of(&[abi::ON_LIST]) { matches!(regs[*src], V::L(_)) } else { regs[*src] == V::Function };
                    set(&mut regs, *dst, V::C(Const::Bool(is)));
                }
                Op::SetIndex { on, key, src } => {
                    let (V::C(Const::Num(at)), V::C(v)) = (regs[*key].clone(), regs[*src].clone()) else { panic!("no element") };
                    let V::L(l) = &mut regs[*on] else { panic!("no list") };
                    l[at as usize] = v;
                }
                Op::Append { to, items } => {
                    let V::C(v) = regs[items.regs[0]].clone() else { panic!("a list in a list") };
                    let V::L(l) = &mut regs[*to] else { panic!("no list") };
                    l.push(v);
                }
                Op::Increment { dst, src, by } => {
                    let V::C(Const::Num(x)) = regs[*src] else { panic!("no number") };
                    set(&mut regs, *dst, num(x + f64::from(*by)));
                }
                Op::Binary { dst, op, lhs, rhs, .. } => {
                    let y = match rhs { Operand::Reg(r) => regs[*r].clone(), Operand::Const(c) => V::C(c.clone()) };
                    let (V::C(Const::Num(x)), V::C(Const::Num(y))) = (regs[*lhs].clone(), y) else { panic!("no numbers") };
                    set(&mut regs, *dst, num(if *op == Arith::Sub { x - y } else { x + y }));
                }
                Op::Jump { to } => pc = *to,
                Op::Branch { test, when, to } => if truth(&regs[*test]) == *when { pc = *to; },
                Op::BranchNil { test, when, to, .. } => if (regs[*test] == V::C(Const::Nil)) == *when { pc = *to; },
                Op::BranchCompare { op, lhs, rhs, when, to } => {
                    let (V::C(Const::Num(x)), V::C(Const::Num(y))) = (&regs[*lhs], &regs[*rhs]) else { panic!("no numbers") };
                    let holds = match op { Compare::Gt => x > y, Compare::Ge => x >= y, Compare::Lt => x < y, Compare::Le => x <= y, _ => panic!("{op:?}") };
                    if holds == *when { pc = *to; }
                }
                Op::Call { receiver: Some(_), .. } => return None,
                Op::Call { args, results: Results::To { first, .. }, .. } => {
                    let given: Vec<V> = args.regs.iter().map(|&r| regs[r].clone()).collect();
                    let v = callback(&mut input, &given);
                    set(&mut regs, *first, v);
                }
                Op::Return { values } => return Some(regs[values.regs[0]].clone()),
                op => panic!("{op:?} in\n{m}"),
            }
        }
    }

    fn over(name: &str, takes: usize, second: bool, input: Vec<Const>, mut callback: impl FnMut(&mut Vec<Const>, &[V]) -> V) -> Option<V> {
        let m = program(name, takes, second, |_| {});
        assert!(loops(&m) > 0, "{m}");
        run(&m, input, &mut callback)
    }

    fn above(limit: f64) -> impl FnMut(&mut Vec<Const>, &[V]) -> V {
        move |_, args| V::C(Const::Bool(matches!(args[0], V::C(Const::Num(n)) if n > limit)))
    }

    #[test]
    fn each_method_gives_what_it_gives_as_a_call() {
        let input = || list(&[1.0, 5.0, 3.0, 7.0]);
        let yes = |b| Some(V::C(Const::Bool(b)));
        assert_eq!(over("some", 1, false, input(), above(4.0)), yes(true));
        assert_eq!(over("some", 1, false, input(), above(9.0)), yes(false));
        assert_eq!(over("every", 1, false, input(), above(0.0)), yes(true));
        assert_eq!(over("every", 1, false, input(), above(1.0)), yes(false));
        assert_eq!(over("find", 1, false, input(), above(2.0)), Some(num(5.0)));
        assert_eq!(over("find", 1, false, input(), above(9.0)), Some(V::C(Const::Nil)));
        assert_eq!(over("findIndex", 1, false, input(), above(2.0)), Some(num(1.0)));
        assert_eq!(over("findIndex", 1, false, input(), above(9.0)), Some(num(-1.0)));
        assert_eq!(over("findLast", 1, false, input(), above(2.0)), Some(num(7.0)));
        assert_eq!(over("findLastIndex", 1, false, input(), above(4.0)), Some(num(3.0)));
        assert_eq!(over("filter", 1, false, input(), above(2.0)), Some(V::L(list(&[5.0, 3.0, 7.0]))));
        let mut seen = vec![];
        let result = over("each", 2, false, input(), |_, args| { seen.push(args.to_vec()); num(1.0) });
        assert_eq!(result, Some(V::C(Const::Nil)));
        assert_eq!(seen[3], [num(7.0), num(3.0)]);
        let double = |_: &mut Vec<Const>, args: &[V]| match args[0] { V::C(Const::Num(n)) => num(n * 2.0), _ => panic!("no number") };
        assert_eq!(over("map", 1, false, input(), double), Some(V::L(list(&[2.0, 10.0, 6.0, 14.0]))));
        let twice = |_: &mut Vec<Const>, args: &[V]| match &args[0] {
            V::C(Const::Num(n)) if *n == 3.0 => num(0.5),
            V::C(c) => V::L(vec![c.clone(), c.clone()]),
            _ => panic!("no element"),
        };
        assert_eq!(over("flatMap", 1, false, input(), twice), Some(V::L(list(&[1.0, 1.0, 5.0, 5.0, 0.5, 7.0, 7.0]))));
        let less = |_: &mut Vec<Const>, args: &[V]| match args { [V::C(Const::Num(a)), V::C(Const::Num(b))] => num(a * 10.0 - b), _ => panic!("no numbers") };
        assert_eq!(over("reduce", 2, false, list(&[1.0, 2.0, 3.0]), less), Some(num(77.0)));
        assert_eq!(over("reduce", 2, true, list(&[1.0, 2.0]), less), Some(num(9988.0)));
        assert_eq!(over("reduceRight", 2, false, list(&[1.0, 2.0, 3.0]), less), Some(num(279.0)));
        // Without anything to fold the method fails by itself.
        assert_eq!(over("reduce", 2, false, vec![], less), None);
        assert_eq!(over("reduce", 2, true, vec![], less), Some(num(100.0)));
    }

    fn difference(calls: &mut usize) -> impl FnMut(&mut Vec<Const>, &[V]) -> V + '_ {
        move |_, args| {
            *calls += 1;
            // The later one of two elements comes first.
            match args { [V::C(Const::Num(a)), V::C(Const::Num(b))] => num((a / 10.0).floor() - (b / 10.0).floor()), _ => panic!("no numbers") }
        }
    }

    #[test]
    fn a_sort_gives_every_length_in_order() {
        for n in LEAST_SORTED..70 {
            // Elements that compare as equal differ in the last digit.
            let input: Vec<f64> = (0..n).map(|i| ((i * 13 + 7) % 11 * 10 + i % 10) as f64).collect();
            let mut expected = input.clone();
            expected.sort_by_key(|x| *x as usize / 10);
            for name in ["sort", "sorted"] {
                let mut calls = 0;
                let sorted = over(name, 2, false, list(&input), difference(&mut calls));
                assert_eq!(sorted, Some(V::L(list(&expected))), "{name} of {n}");
                assert!(calls <= n * (usize::BITS - n.leading_zeros()) as usize + n / 4, "{calls} for {n}");
            }
        }
    }

    #[test]
    fn a_sort_loses_nothing_to_a_function_that_contradicts_itself() {
        for n in LEAST_SORTED..70 {
            let input: Vec<f64> = (0..n).map(|i| i as f64).collect();
            for kind in 0..3_u32 {
                let mut state = n as u32;
                let sorted = over("sort", 2, false, list(&input), |_, _| {
                    state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    num([-1.0, 1.0, f64::from((state >> 16) % 3) - 1.0][kind as usize])
                });
                let Some(V::L(mut sorted)) = sorted else { panic!("no list") };
                let place = |c: &Const| if let Const::Num(n) = c { *n as usize } else { panic!("{c:?}") };
                sorted.sort_by_key(place);
                assert_eq!(sorted, list(&input), "{n} elements, {kind}");
            }
        }
    }

    #[test]
    fn a_sort_in_order_compares_seams_only() {
        let mut calls = 0;
        let input: Vec<f64> = (0..1024).map(f64::from).collect();
        assert_eq!(over("sort", 2, false, list(&input), difference(&mut calls)), Some(V::L(list(&input))));
        // Runs shorter than the least that have a seam are merged: 512 with 1, 256 with 2 and 128 with 4 each.
        assert_eq!(calls, 3 * 512 + 127);
    }

    #[test]
    fn a_sort_leaves_out_what_is_absent_and_short_lists() {
        let mut input = list(&[90.0, 80.0, 70.0, 60.0, 50.0, 40.0, 30.0]);
        assert_eq!(over("sort", 2, false, input.clone(), |_, _| panic!("a short list")), None);
        input.insert(3, Const::Nil);
        let mut expected = list(&[30.0, 40.0, 50.0, 60.0, 70.0, 80.0, 90.0]);
        expected.push(Const::Nil);
        assert_eq!(over("sort", 2, false, input, difference(&mut 0)), Some(V::L(expected)));
        assert_eq!((loops(&program("sort", 2, true, |_| {})), loops(&program("sort", 2, false, |_| {}))), (0, 1));
    }

    #[test]
    fn a_search_stops_at_the_first_hit() {
        for (name, calls) in [("some", 2), ("find", 2), ("findIndex", 2), ("findLast", 1), ("every", 1)] {
            let mut count = 0;
            let mut test = above(4.0);
            over(name, 1, false, list(&[1.0, 5.0, 3.0, 7.0]), |l, args| { count += 1; test(l, args) }).unwrap();
            assert_eq!(count, calls, "{name}");
        }
    }

    #[test]
    fn the_function_can_change_the_list() {
        let first = |args: &[V]| args[0].clone();
        // Longer: the new elements are not visited. Shorter: those that are gone are passed by.
        let grown = over("map", 1, false, list(&[1.0, 2.0]), |l, args| { l.push(Const::Num(9.0)); first(args) });
        assert_eq!(grown, Some(V::L(list(&[1.0, 2.0]))));
        let mut seen = vec![];
        over("each", 1, false, list(&[1.0, 2.0, 3.0]), |l, args| { l.truncate(1); seen.push(first(args)); num(0.0) }).unwrap();
        assert_eq!(seen, [num(1.0)]);
        // A search visits them as nil.
        let mut seen = vec![];
        over("find", 1, false, list(&[1.0, 2.0]), |l, args| { l.clear(); seen.push(first(args)); num(0.0) }).unwrap();
        assert_eq!(seen, [num(1.0), V::C(Const::Nil)]);
        // Each element is read just before its turn, and stays what it was for the result.
        let replaced = over("filter", 1, false, list(&[1.0, 2.0]), |l, _| { l[0] = Const::Num(7.0); l[1] = Const::Num(8.0); num(1.0) });
        assert_eq!(replaced, Some(V::L(list(&[1.0, 8.0]))));
    }

    #[test]
    fn holes_are_passed_by_and_kept() {
        let input = || vec![Const::Num(1.0), Const::Hole, Const::Nil];
        let mut count = 0;
        let mapped = over("map", 1, false, input(), |_, _| { count += 1; num(4.0) });
        assert_eq!((mapped, count), (Some(V::L(vec![Const::Num(4.0), Const::Hole, Const::Num(4.0)])), 2));
        assert_eq!(over("every", 1, false, input(), |_, _| num(1.0)), Some(V::C(Const::Bool(true))));
        let mut count = 0;
        over("findIndex", 1, false, input(), |_, _| { count += 1; num(0.0) }).unwrap();
        assert_eq!(count, 3);
    }

    #[test]
    fn the_function_gets_only_what_it_can_see() {
        let given = |takes: usize, name: &str, change: fn(&mut Function)| {
            let m = program(name, takes, false, change);
            m.functions[0].code.iter().find_map(|i| match &i.op {
                Op::Call { receiver, args, .. } if args.regs.first() != Some(&2) => Some((receiver.is_some(), args.regs.len())),
                _ => None,
            })
        };
        assert_eq!(given(1, "map", |_| {}), Some((false, 1)));
        assert_eq!(given(5, "map", |_| {}), Some((false, 3)));
        assert_eq!(given(5, "reduce", |_| {}), Some((false, 4)));
        assert_eq!(given(1, "map", |f| f.traits.variadic = true), Some((false, 3)));
        assert_eq!(given(2, "map", |f| f.traits.method = true), Some((true, 1)));
    }

    #[test]
    fn the_call_comes_before_what_writes_over_its_callee() {
        let mut g = Builder::new("callback", 1);
        g.ret([0]);
        let mut b = Builder::new("main", 0);
        let (on, callee, f) = (b.reg(), b.reg(), b.reg());
        b.get_global(on, "input");
        b.emit(Op::GetField { dst: callee, on, name: Const::text("find"), called: true });
        b.emit(Op::Closure { dst: f, function: 1, captures: vec![] });
        b.emit(Op::Call { callee, receiver: Some(on), args: [f].into(), results: Results::one(callee) });
        b.ret([callee]);
        let mut m = Module { functions: vec![b.finish().unwrap(), g.finish().unwrap()], init: vec![0], ..Module::default() };
        library(&mut m);
        module(&mut m);
        m.check().unwrap();
        let writer = m.functions[0].code.iter().rev().skip_while(|i| !matches!(i.op, Op::Call { receiver: Some(_), .. })).skip(1).find(|i| {
            let mut writes = false;
            i.op.visit(&mut |r, written| writes |= written && r == callee);
            writes
        });
        assert!(matches!(writer.unwrap().op, Op::GetField { .. }), "{m}");
        assert_eq!(run(&m, list(&[1.0, 5.0]), &mut above(2.0)), Some(num(5.0)));
    }

    #[test]
    fn other_calls_stay_as_they_are() {
        for change in [(|f: &mut Function| f.traits.generator = true) as fn(&mut Function), |f| f.traits.asynchronous = true] {
            assert_eq!(loops(&program("map", 1, false, change)), 0);
        }
        assert_eq!(loops(&program("size", 1, false, |_| {})), 0);
        // The receiver can be a list or a map, and each has its own method.
        assert_eq!(loops(&program("each", 1, false, |_| {})), 2);
        let calls = |m: &Module| m.functions[0].code.iter().filter(|i| matches!(i.op, Op::Call { receiver: Some(_), .. })).count();
        assert_eq!(calls(&program("map", 1, false, |_| {})), 1);
        // Without the rule the elements are a copy.
        let mut m = program("size", 1, false, |_| {});
        m.library.methods.push((abi::ON_LIST, "size".into(), Intrinsic::ListMap));
        m.rules = Rules::DOUBLE_NUMBERS;
        module(&mut m);
        assert_eq!(loops(&m), 0);
        m.rules = RULES;
        module(&mut m);
        assert_eq!(loops(&m), 1);
    }

    #[test]
    fn a_list_of_a_given_length_is_made_in_place() {
        for (name, items) in [("length", 1), ("size", 1), ("length", 2)] {
            let mut g = Builder::new("callback", 2);
            g.ret([1]);
            let mut b = Builder::new("main", 0);
            let (on, callee, key, n, source, f, out) = (b.reg(), b.reg(), b.reg(), b.reg(), b.reg(), b.reg(), b.reg());
            b.get_global(on, "list");
            b.emit(Op::GetField { dst: callee, on, name: Const::text("from"), called: true });
            b.constant(key, Const::text(name));
            b.constant(n, Const::Num(3.0));
            b.emit(Op::New { dst: source, kind: abi::OBJECT, items: [key, n].repeat(items) });
            b.emit(Op::Closure { dst: f, function: 1, captures: vec![] });
            b.emit(Op::Call { callee, receiver: Some(on), args: [source, f].into(), results: Results::one(out) });
            b.ret([out]);
            let mut m = Module { functions: vec![b.finish().unwrap(), g.finish().unwrap()], init: vec![0], ..Module::default() };
            library(&mut m);
            module(&mut m);
            m.check().unwrap();
            assert_eq!(loops(&m), usize::from(name == "length" && items == 1), "{m}");
        }
    }
}
