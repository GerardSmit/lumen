//! Spells out what makes instances of classes and what reads and stores in fields that call functions: as ordinary
//! calls, which later passes know as well as any other.
//!
//! Nothing here is proven. A class, its prototype and the accessors on it can change at any time, through any object
//! that leads there, so each place asks first ([`Op::Instance`], [`Op::FindAccessor`]) what is there now, and what was
//! written stays as the other way. The answers come from what the output keeps of the lookup before, for as long as
//! nothing changed that it went through. This pass only decides where asking is worth it.
use super::live::Ends;
use super::splice::{replace_with, Sequence, Straight};
use super::{expect, infer, inline::captured_as, opt, specialize::looped};
use super::{Args, Capture, Captured, Const, FuncId, Function, Kinds, Module, Op, Part, Reg, Results, Rules};
use crate::aot_abi::dynamic as abi;
use std::collections::{BTreeMap, BTreeSet};

pub(crate) mod initialization;
mod forward;

/// Functions of more instructions keep what they have, and those with more registers.
const MOST_CODE: usize = 4_000;
const MOST_REGS: usize = 8_000;
/// Instructions of a function that is worth a call of its own here.
const MOST_CALLED: usize = 60;
/// Of an initializer that asks for the class. Sites in loops and small
/// functions forwarding to a parent get a copy capturing that class.
const MOST_ASKING: usize = 100;
const MOST_COPIES: usize = 64;
/// Classes that a construction can go through, each based on the next one.
const MOST_LEVELS: usize = 8;
/// Instructions of a function that can come to stand in a loop of another one.
const MOST_OUTSIDE: usize = 80;

/// What a construction gives when its initializer returns one of these is the instance.
const PLAIN: Kinds = Kinds::of(&[
    abi::ON_NIL, abi::ON_NULL, abi::ON_BOOL, abi::ON_INTEGER, abi::ON_NUMBER, abi::ON_TEXT, abi::ON_SYMBOL, abi::ON_BIGINT,
]);

/// Which fields have accessors in the program, getters and setters.
#[derive(Default)]
struct Accessors([BTreeSet<Vec<u8>>; 2]);

impl Accessors {
    fn of(m: &Module) -> Self {
        let mut out = Self::default();
        // A name that is given to plain fields and methods, too, mostly means those.
        let mut plain: BTreeSet<Vec<u8>> = BTreeSet::new();
        for f in &m.functions {
            if !f.code.iter().any(|i| matches!(i.op, Op::Accessor { .. } | Op::Define { .. } | Op::DefineField { .. } | Op::New { .. })) { continue; }
            let straight = Straight::of(f);
            let text = |pc: usize, r: Reg| match straight.origin(f, pc, r).map(|(at, _)| &f.code[at].op) {
                Some(Op::Const { value: Const::Text(t), .. }) => Some(t.clone()),
                _ => None,
            };
            for (pc, i) in f.code.iter().enumerate() {
                match &i.op {
                    Op::Accessor { key, setter, .. } => { out.0[usize::from(*setter)].extend(text(pc, *key)); }
                    Op::Define { key, .. } => plain.extend(text(pc, *key)),
                    Op::DefineField { name: Const::Text(t), .. } => { plain.insert(t.clone()); }
                    Op::New { kind: abi::OBJECT, items, .. } => for pair in items.chunks_exact(2) { plain.extend(text(pc, pair[0])); },
                    _ => {}
                }
            }
        }
        for names in &mut out.0 { names.retain(|n| !plain.contains(n)); }
        out
    }

    fn has(&self, name: &Const, setter: bool) -> bool { matches!(name, Const::Text(t) if self.0[usize::from(setter)].contains(t)) }
}

#[derive(Clone)]
enum Change {
    Read,
    /// Read behind a prototype, which has a getter there or something to call.
    Parent { getter: bool },
    Store,
    Make,
    MakeWith(With),
    Forward(forward::Forward),
    /// Initialize an object that is there.
    Start,
    StartWith(With),
}

/// How to initialize with a copy of a function that is told the class it asks for.
#[derive(Clone)]
struct With {
    function: FuncId,
    copy: FuncId,
    /// What the function captured, as a cell, as a value or not at all.
    captures: Vec<Option<bool>>,
    /// The call in it that hands on the arguments that it was given.
    forward: Option<Box<forward::Forward>>,
}

/// The functions that calls and constructions are expected to reach.
type Expected = BTreeMap<(FuncId, usize), FuncId>;

/// Whether an initializer needs whoever calls it to tell it the class that is constructed.
fn asks(g: &Function) -> bool { g.code.iter().any(|i| matches!(i.op, Op::NewTarget { .. })) }

fn called(g: &Function, most: usize) -> bool {
    let t = &g.traits;
    t.method && !(t.generator || t.asynchronous || t.promise || t.elsewhere) && g.code.len() <= most
}

impl With {
    /// For a call of `function`, which asks for the class, with `given` arguments. `from` are the functions around it.
    fn of(m: &Module, function: FuncId, given: usize, expected: &Expected, from: &mut Vec<FuncId>) -> Option<Self> {
        let g = &m.functions[function];
        if from.contains(&function) || from.len() > MOST_LEVELS || !copies(g, given) { return None; }
        let mut forward = None;
        if g.traits.variadic {
            if g.code.len() > MOST_ASKING { return None; }
            from.push(function);
            forward = forward::plan(m, function, given + 1 - g.params, expected, from).map(Box::new);
            from.pop();
        }
        if forward.is_none() && !called(g, MOST_ASKING) { return None; }
        Some(Self { function, copy: 0, captures: captures(m, function)?, forward })
    }

    /// Call the copy with the object, the arguments and the class in `target`. The initializer is in `init`, and the
    /// registers from `t` are free.
    fn call(&self, s: &mut Sequence, t: Reg, init: Reg, (object, args): (Reg, Args), target: Reg, results: Results) {
        let mut held = vec![];
        for (index, cell) in self.captures.iter().enumerate() {
            // Nobody looks at one that is not used.
            let Some(cell) = *cell else { held.push(Capture::Reg(init)); continue };
            let dst = t + 1 + index;
            s.op(Op::CaptureOf { dst, closure: init, function: self.function, index, cell });
            held.push(Capture::Reg(dst));
        }
        held.push(Capture::Reg(target));
        s.op(Op::Closure { dst: t, function: self.copy, captures: held });
        s.op(Op::Call { callee: t, receiver: Some(object), args, results });
    }
}

pub(crate) fn module(m: &mut Module) {
    // A call can suspend where an accessor or a construction cannot.
    if m.suspends { return; }
    let accessors = Accessors::of(m);
    let makes = |f: &Function| f.code.iter().any(|i| matches!(i.op, Op::Construct { .. } | Op::Initialize { .. } | Op::Accessor { .. }));
    let (expected, asked) = if m.functions.iter().any(makes) { expect::callees_and_accessors(m, &infer::module(m)) } else { Default::default() };
    let mut changes: Vec<BTreeMap<usize, Change>> = vec![BTreeMap::new(); m.functions.len()];
    for id in 0..m.functions.len() {
        let f = &m.functions[id];
        if f.traits.elsewhere || f.code.len() > MOST_CODE || f.regs > MOST_REGS { continue; }
        let inside = looped(f);
        let once = f.code.len() > MOST_OUTSIDE || m.init.contains(&id);
        let mut found: BTreeMap<usize, Change> = BTreeMap::new();
        for (pc, i) in f.code.iter().enumerate() {
            if once && !inside[pc] { continue; }
            let rules = m.rules_at(f, pc);
            // Elsewhere a lookup decides what a function gets as its receiver.
            if rules.has(Rules::FIELD_ROLES) || !rules.has(Rules::PROTOTYPE_FIELD) { continue; }
            let change = match &i.op {
                Op::GetField { name, called: false, .. } if accessors.has(name, false) || asked.contains(&(id, pc)) => Change::Read,
                Op::GetParent { name, .. } if !rules.has(Rules::BINDS_METHODS) => Change::Parent { getter: accessors.has(name, false) || asked.contains(&(id, pc)) },
                Op::SetField { name, .. } if accessors.has(name, true) || asked.contains(&(id, pc)) => Change::Store,
                Op::Construct { args, .. } => {
                    let Some(&function) = expected.get(&(id, pc)) else { continue };
                    let g = &m.functions[function];
                    if !asks(g) {
                        if !called(g, MOST_CALLED) { continue; }
                        Change::Make
                    } else {
                        if g.traits.variadic && rules.has(Rules::CHECKED_ARITY) { continue; }
                        let Some(with) = With::of(m, function, args.len(), &expected, &mut vec![id]) else { continue };
                        let starts = || g.code.iter().any(|i| matches!(i.op, Op::Initialize { .. }));
                        if with.forward.is_none() && !inside[pc] && !starts() { continue; }
                        Change::MakeWith(with)
                    }
                }
                Op::Initialize { args, .. } => {
                    let Some(&function) = expected.get(&(id, pc)) else { continue };
                    let g = &m.functions[function];
                    if !asks(g) {
                        if !called(g, MOST_CALLED) { continue; }
                        Change::Start
                    } else {
                        if g.traits.variadic && rules.has(Rules::CHECKED_ARITY) { continue; }
                        let Some(with) = With::of(m, function, args.len(), &expected, &mut vec![id]) else { continue };
                        Change::StartWith(with)
                    }
                }
                _ => continue,
            };
            found.insert(pc, change);
        }
        changes[id] = found;
    }
    // Each place has a copy of its own, which can then run there.
    let own = changes.clone();
    // The functions that each one is a copy in, and that itself.
    let mut from: Vec<Vec<FuncId>> = (0..changes.len()).map(|id| vec![id]).collect();
    let mut id = 0;
    while id < changes.len() {
        let mut found = std::mem::take(&mut changes[id]);
        found.retain(|_, change| {
            let with = match change {
                // Only a copy is worth copies of what the class is based on.
                Change::StartWith(_) if id < own.len() => return false,
                Change::MakeWith(with) | Change::StartWith(with) => with,
                Change::Forward(plan) => match &mut plan.told { Some(with) => with, None => return true },
                _ => return true,
            };
            if m.functions.len() - own.len() >= MOST_COPIES || from[id].len() > MOST_LEVELS || from[id].contains(&with.function) { return false; }
            with.copy = m.functions.len();
            let told = told(&m.functions[with.function]);
            m.functions.push(told);
            // What changes there changes here, but for constructions of something else.
            let mut same: BTreeMap<_, _> = own[with.function].iter().filter(|(_, c)| !matches!(c, Change::MakeWith(_)))
                .map(|(&pc, c)| (pc, c.clone())).collect();
            if let Some(plan) = with.forward.take() { same.insert(plan.pc, Change::Forward(*plan)); }
            changes.push(same);
            from.push(from[id].iter().copied().chain([with.function]).collect());
            true
        });
        changes[id] = found;
        id += 1;
    }
    for (id, found) in changes.into_iter().enumerate() {
        if found.is_empty() { continue; }
        let f = &m.functions[id];
        let replaces: BTreeSet<usize> = found.keys().copied().filter(|&pc| m.rules_at(f, pc).has(Rules::CONSTRUCTOR_RESULT)).collect();
        let f = &mut m.functions[id];
        let free = f.regs;
        f.regs += found.values().map(Change::registers).max().unwrap_or(0);
        replace_with(f, |pc, op, out| match found.get(&pc) {
            Some(change) => change.write(free, replaces.contains(&pc), op).finish(out),
            None => {
                out.push(op);
                vec![]
            }
        });
        // A failure leaves a function that does the same.
        let _ = opt::function(m, id, true);
    }
}

/// Where the body of an accessor stands in place of its call and does not use the closure, ask for that accessor with one
/// test instead of getting it, looking at it and letting go of it.
pub(crate) fn shorten(m: &mut Module) {
    for id in 0..m.functions.len() {
        let f = &m.functions[id];
        if f.traits.elsewhere || !f.code.iter().any(|i| matches!(i.op, Op::FindAccessor { .. })) { continue; }
        let ends = Ends::of(f);
        let mut found: BTreeMap<usize, [Op; 2]> = (0..f.code.len()).filter_map(|pc| Some((pc, body_of(m, f, &ends, pc)?))).collect();
        replace_with(&mut m.functions[id], |pc, op, out| {
            out.extend(found.remove(&pc).into_iter().flatten());
            out.push(op);
            vec![]
        });
    }
}

/// The test for the accessor whose body the code behind the lookup at `pc` leads to, and the branch there.
fn body_of(m: &Module, f: &Function, ends: &Ends, pc: usize) -> Option<[Op; 2]> {
    let Op::FindAccessor { dst, on, name, setter } = &f.code[pc].op else { return None };
    let mut next = (pc + 1..f.code.len()).filter(|&at| !matches!(f.code[at].op, Op::Nop));
    let Op::BranchNil { test, when: true, to: none, .. } = &f.code[next.next()?].op else { return None };
    let Op::IsClosure { dst: same, src, function } = f.code[next.next()?].op else { return None };
    let at = next.next()?;
    let Op::Branch { test: asked, when, to } = f.code[at].op else { return None };
    let body = if when { to } else { at + 1 };
    let free = |r: Reg| ends.free_at(body, r);
    // The register for the answer is written before the lookup, which still happens when it is no.
    if test != dst || src != *dst || asked != same || same == *dst || same == *on || !free(*dst) || !free(same) || !ends.free_at(*none, same)
        || !m.functions[function].traits.method { return None; }
    Some([
        Op::HasAccessor { dst: same, on: *on, name: name.clone(), setter: *setter, function },
        Op::Branch { test: same, when: true, to: body },
    ])
}

/// A copy can be told the class when all parameters are supplied and it
/// cannot inspect itself. A variadic copy also needs a forwarding proof.
fn copies(g: &Function, given: usize) -> bool {
    let t = &g.traits;
    (given + 1 == g.params || t.variadic && given + 1 > g.params) && g.only_named == 0 && !t.defaults_captured && !t.named_defaults_captured
        && !g.code.iter().any(|i| matches!(i.op, Op::Running { .. } | Op::ArgCount { .. }))
}

/// How `g` uses what it captured. None where that differs from place to place.
fn captures(m: &Module, g: FuncId) -> Option<Vec<Option<bool>>> {
    (0..m.functions[g].captures).map(|index| match captured_as(m, g, index, &mut BTreeSet::new()) {
        (true, true) => None,
        (false, false) => Some(None),
        (cell, _) => Some(Some(cell)),
    }).collect()
}

/// The function `g`, which captured the class that it asks for behind all else.
fn told(g: &Function) -> Function {
    let mut f = g.clone();
    let index = f.captures;
    if f.captured.len() == index { f.captured.push(Captured { name: "".into(), cell: false }); }
    f.captures += 1;
    for i in &mut f.code { if let Op::NewTarget { dst } = i.op { i.op = Op::GetCapture { dst, index }; } }
    f
}

/// Registers that a change needs, besides those for a copy that is told the class and for the arguments handed on.
const FREE: usize = 5;

impl Change {
    fn registers(&self) -> usize {
        // The copy, and one for each capture.
        let told = |with: &With| 1 + with.captures.len();
        FREE + match self {
            Self::MakeWith(with) | Self::StartWith(with) => told(with),
            Self::Forward(plan) => plan.count + plan.told.as_ref().map_or(0, told),
            _ => 0,
        }
    }

    /// `op` with the other way before it. The registers from `t` are free.
    fn write(&self, t: Reg, replaces: bool, op: Op) -> Sequence {
        let mut s = Sequence::default();
        let (usual, over) = (s.label(), s.label());
        match (self, &op) {
            (Self::Read, &Op::GetField { dst, on, ref name, .. }) => {
                s.op(Op::FindAccessor { dst: t, on, name: name.clone(), setter: false });
                s.branch(Op::BranchNil { test: t, when: true, empty: false, to: 0 }, usual);
                s.op(Op::Call { callee: t, receiver: Some(on), args: Args::none(), results: Results::one(dst) });
                s.op(Op::Clear { first: t, count: 1 });
            }
            (&Self::Parent { getter }, &Op::GetParent { dst, receiver, after, ref name }) => {
                let (parent, found) = (t, t + 1);
                s.op(Op::GetPrototype { dst: parent, src: after });
                if getter {
                    s.op(Op::FindAccessor { dst: found, on: parent, name: name.clone(), setter: false });
                    s.branch(Op::BranchNil { test: found, when: true, empty: false, to: 0 }, usual);
                    s.op(Op::Call { callee: found, receiver: Some(receiver), args: Args::none(), results: Results::one(dst) });
                } else {
                    s.branch(Op::GetInherited { dst: found, proto: parent, name: name.clone(), other: 0 }, usual);
                    s.op(Op::Copy { dst, src: found });
                }
                s.op(Op::Clear { first: t, count: 2 });
                s.jump(over);
                s.bind(usual);
                s.op(op);
                s.op(Op::Clear { first: t, count: 2 });
                s.bind(over);
                return s;
            }
            (Self::Store, &Op::SetField { on, ref name, src }) => {
                s.op(Op::FindAccessor { dst: t, on, name: name.clone(), setter: true });
                s.branch(Op::BranchNil { test: t, when: true, empty: false, to: 0 }, usual);
                s.op(Op::Call { callee: t, receiver: Some(on), args: Args::one(src), results: Results::NONE });
                s.op(Op::Clear { first: t, count: 1 });
            }
            (Self::Make, Op::Construct { dst, class, args }) => {
                let (object, init, given, kept) = (t, t + 1, t + 2, t + 3);
                s.op(Op::Instance { dst: object, init, class: *class, asks: false });
                s.branch(Op::BranchNil { test: init, when: true, empty: false, to: 0 }, usual);
                s.op(Op::Call { callee: init, receiver: Some(object), args: args.clone().into(), results: Results::one(given) });
                if replaces { replace(&mut s, object, given, kept); }
                s.op(Op::Copy { dst: *dst, src: object });
                s.op(Op::Clear { first: t, count: 3 });
            }
            (Self::MakeWith(with), Op::Construct { dst, class, args }) => {
                let (object, init, given, kept, told) = (t, t + 1, t + 2, t + 3, t + FREE);
                s.op(Op::Instance { dst: object, init, class: *class, asks: true });
                s.op(Op::IsClosure { dst: kept, src: init, function: with.function });
                s.branch(Op::Branch { test: kept, when: false, to: 0 }, usual);
                with.call(&mut s, told, init, (object, args.clone().into()), *class, Results::one(given));
                if replaces { replace(&mut s, object, given, kept); }
                s.op(Op::Copy { dst: *dst, src: object });
                s.op(Op::Clear { first: t, count: self.registers() });
                s.jump(over);
                s.bind(usual);
                // It is made here too when another function initializes it.
                s.op(Op::Clear { first: t, count: 2 });
                s.op(op.clone());
                s.bind(over);
                return s;
            }
            (Self::Start, Op::Initialize { ran, class, member, object, args, .. }) => {
                let (init, given, kept) = (t, t + 1, t + 2);
                s.op(Op::FindInitializer { dst: init, class: *class, member: member.clone(), asks: false });
                s.branch(Op::BranchNil { test: init, when: true, empty: false, to: 0 }, usual);
                s.op(Op::Call { callee: init, receiver: Some(*object), args: args.clone().into(), results: Results::one(given) });
                if replaces { replace(&mut s, *object, given, kept); }
                s.op(Op::Const { dst: *ran, value: Const::Bool(true) });
                s.op(Op::Clear { first: t, count: 2 });
            }
            (Self::StartWith(_) | Self::Forward(_), Op::Initialize { ran, class, member, object, target, .. } | Op::InitializeList { ran, class, member, object, target, .. }) => {
                let (function, with, mut args, extras) = match (self, &op) {
                    (Self::StartWith(with), Op::Initialize { args, .. }) => (with.function, Some(with), args.clone(), 0),
                    (Self::Forward(plan), Op::InitializeList { parts, .. }) =>
                        (plan.method, plan.told.as_ref(), parts[..parts.len() - 1].iter().map(Part::reg).collect(), plan.count),
                    _ => unreachable!("another operation than was found"),
                };
                let (init, given, kept, first) = (t, t + 1, t + 2, t + FREE);
                s.op(Op::FindInitializer { dst: init, class: *class, member: member.clone(), asks: with.is_some() });
                s.branch(Op::BranchNil { test: init, when: true, empty: false, to: 0 }, usual);
                s.op(Op::IsClosure { dst: kept, src: init, function });
                s.branch(Op::Branch { test: kept, when: false, to: 0 }, usual);
                if extras != 0 { s.op(Op::Varargs { results: Results::To { first, count: extras } }); }
                args.extend(first..first + extras);
                let (call, results) = ((*object, Args::from(args)), Results::one(given));
                match with {
                    Some(with) => with.call(&mut s, first + extras, init, call, *target, results),
                    None => s.op(Op::Call { callee: init, receiver: Some(call.0), args: call.1, results }),
                }
                if replaces { replace(&mut s, *object, given, kept); }
                s.op(Op::Const { dst: *ran, value: Const::Bool(true) });
                s.op(Op::Clear { first: t, count: self.registers() });
                s.jump(over);
                s.bind(usual);
                s.op(Op::Clear { first: t, count: 1 });
                s.op(op);
                s.bind(over);
                return s;
            }
            _ => unreachable!("another operation than was found"),
        }
        s.jump(over);
        s.bind(usual);
        s.op(op);
        s.bind(over);
        s
    }
}

/// Put what an initializer returned in the place of the object where that is an object itself.
fn replace(s: &mut Sequence, object: Reg, given: Reg, kept: Reg) {
    let own = s.label();
    s.op(Op::IsKind { dst: kept, src: given, kinds: PLAIN, negate: false });
    s.branch(Op::Branch { test: kept, when: true, to: 0 }, own);
    s.op(Op::Copy { dst: object, src: given });
    s.bind(own);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{Builder, Hook};

    const RULES: Rules = Rules::DOUBLE_NUMBERS.with(Rules::PROTOTYPE_FIELD).with(Rules::FIELDS_ARE_KEYS).with(Rules::CONSTRUCTOR_RESULT);

    fn getter(name: &str) -> Function {
        let mut b = Builder::new(name, 1);
        b.function().traits.method = true;
        let r = b.reg();
        b.get_field(r, 0, "x");
        b.ret([r]);
        b.finish().unwrap()
    }

    fn initializer(asks: bool) -> Function {
        let mut b = Builder::new("init", 2);
        b.function().traits.method = true;
        if asks { let r = b.reg(); b.emit(Op::NewTarget { dst: r }); b.set_global("target", r); }
        b.set_field(0, "x", 1);
        b.ret(Args::none());
        b.finish().unwrap()
    }

    /// Makes a prototype with an accessor `sum` and a class that inherits it, and passes both on to `uses`.
    fn program(asks: bool, plain: bool, uses: impl FnOnce(&mut Builder)) -> Module {
        let mut b = Builder::new("main", 0);
        let (nil, proto, class, key, f) = (b.reg(), b.reg(), b.reg(), b.reg(), b.reg());
        b.constant(nil, Const::Nil);
        b.emit(Op::NewObject { dst: proto, kind: abi::OBJECT, proto: nil });
        b.emit(Op::NewClass { dst: class, name: Const::text("C"), bases: vec![], members: None });
        b.constant(key, Const::text("start"));
        b.emit(Op::Closure { dst: f, function: 2, captures: vec![] });
        b.emit(Op::Define { on: proto, key, src: f, enumerable: false });
        b.constant(key, Const::text("prototype"));
        b.emit(Op::Define { on: class, key, src: proto, enumerable: false });
        b.emit(Op::Closure { dst: f, function: 1, captures: vec![] });
        b.constant(key, Const::text("sum"));
        for setter in [false, true] { b.emit(Op::Accessor { on: proto, key, function: f, setter, enumerable: false }); }
        if plain { b.emit(Op::Define { on: class, key, src: f, enumerable: true }); }
        b.set_global("C", class);
        b.emit(Op::Closure { dst: f, function: 3, captures: vec![] });
        b.set_global("uses", f);
        b.call(f, f, [class]);
        b.ret(Args::none());
        let mut u = Builder::new("uses", 1);
        uses(&mut u);
        let functions = vec![b.finish().unwrap(), getter("sum"), initializer(asks), u.finish().unwrap()];
        let mut m = Module { rules: RULES, functions, init: vec![0], ..Module::default() };
        m.library.hooks = vec![(Hook::Initialize, "start".into())];
        m
    }

    fn count(m: &Module, is: impl Fn(&Op) -> bool) -> usize { m.functions[3].code.iter().filter(|i| is(&i.op)).count() }

    fn changed(mut m: Module) -> Module {
        module(&mut m);
        crate::ir::verify::module(&m).unwrap_or_else(|why| panic!("{why}\n{m}"));
        m
    }

    #[test]
    fn fields_with_accessors_are_asked_for_and_keep_the_usual_way() {
        let uses = |b: &mut Builder| {
            let r = b.reg();
            b.get_field(r, 0, "sum");
            b.set_field(0, "sum", r);
            b.get_field(r, 0, "other");
            b.ret([r]);
        };
        let m = changed(program(false, false, uses));
        assert_eq!(count(&m, |op| matches!(op, Op::FindAccessor { .. })), 2);
        assert_eq!(count(&m, |op| matches!(op, Op::Call { receiver: Some(_), .. })), 2);
        assert_eq!(count(&m, |op| matches!(op, Op::GetField { .. })), 2);
        assert_eq!(count(&m, |op| matches!(op, Op::SetField { .. })), 1);
        // A name that plain fields have, where nothing is known of the object, other rules, and calls that could suspend.
        assert_eq!(count(&changed(program(false, true, uses)), |op| matches!(op, Op::FindAccessor { .. })), 0);
        let mut m = program(false, false, uses);
        m.rules = RULES.with(Rules::FIELD_ROLES);
        assert_eq!(count(&changed(m), |op| matches!(op, Op::FindAccessor { .. })), 0);
        let mut m = program(false, false, uses);
        m.suspends = true;
        assert_eq!(count(&changed(m), |op| matches!(op, Op::FindAccessor { .. })), 0);
    }

    #[test]
    fn a_member_of_the_parent_is_read_from_the_prototype_and_keeps_the_usual_way() {
        let uses = |name: &'static str| move |b: &mut Builder| {
            let (f, r) = (b.reg(), b.reg());
            b.emit(Op::GetParent { dst: f, receiver: 0, after: 0, name: Const::text(name) });
            b.emit(Op::Call { callee: f, receiver: Some(0), args: Args::none(), results: Results::one(r) });
            b.ret([r]);
        };
        let ways = |m: &Module| [
            count(m, |op| matches!(op, Op::GetPrototype { src: 0, .. })), count(m, |op| matches!(op, Op::GetInherited { .. })),
            count(m, |op| matches!(op, Op::FindAccessor { setter: false, .. })), count(m, |op| matches!(op, Op::GetParent { .. })),
        ];
        assert_eq!(ways(&changed(program(false, false, uses("other")))), [1, 1, 0, 1]);
        assert_eq!(ways(&changed(program(false, false, uses("sum")))), [1, 0, 1, 1]);
        for rule in [Rules::FIELD_ROLES, Rules::BINDS_METHODS] {
            let mut m = program(false, false, uses("other"));
            m.rules = RULES.with(rule);
            assert_eq!(ways(&changed(m)), [0, 0, 0, 1]);
        }
    }

    #[test]
    fn an_object_of_a_class_with_accessors_is_asked_for_them_whatever_else_has_the_name() {
        let m = changed(program(false, true, |b| {
            let (n, made, r) = (b.reg(), b.reg(), b.reg());
            b.constant(n, Const::Num(1.0));
            b.emit(Op::Construct { dst: made, class: 0, args: vec![n] });
            b.get_field(r, made, "sum");
            b.set_field(made, "sum", r);
            b.get_field(r, made, "x");
            b.get_field(r, 0, "sum");
            b.ret([r]);
        }));
        assert_eq!(count(&m, |op| matches!(op, Op::FindAccessor { setter: false, .. })), 1, "{m}");
        assert_eq!(count(&m, |op| matches!(op, Op::FindAccessor { setter: true, .. })), 1, "{m}");
    }

    #[test]
    fn a_construction_is_an_instance_and_a_call_unless_the_initializer_asks_for_the_class() {
        for asks in [false, true] {
            let m = changed(program(asks, false, |b| {
                let (n, r) = (b.reg(), b.reg());
                b.constant(n, Const::Num(1.0));
                b.emit(Op::Construct { dst: r, class: 0, args: vec![n] });
                b.ret([r]);
            }));
            assert_eq!(count(&m, |op| matches!(op, Op::Instance { .. })), usize::from(!asks), "{m}");
            assert_eq!(count(&m, |op| matches!(op, Op::Construct { .. })), 1);
            // What the initializer returns can take the place of the instance.
            assert_eq!(count(&m, |op| matches!(op, Op::IsKind { .. })), usize::from(!asks));
        }
    }

    #[test]
    fn an_accessor_whose_body_is_there_is_asked_for_with_one_test() {
        // `uses` reads the closure behind the test, or not.
        let shortened = |uses: bool, when: bool| {
            let mut b = Builder::new("f", 1);
            let (t, same, out) = (b.reg(), b.reg(), b.reg());
            let (usual, body, end) = (b.label(), b.label(), b.label());
            b.emit(Op::FindAccessor { dst: t, on: 0, name: Const::text("sum"), setter: false });
            b.branch_nil(t, true, usual);
            b.emit(Op::IsClosure { dst: same, src: t, function: 1 });
            let other = b.label();
            if when { b.branch(same, true, body); } else { b.branch(same, false, other); }
            if !when {
                b.bind(body);
                b.get_field(out, 0, "x");
                if uses { b.set_global("kept", t); }
                b.jump(end);
            }
            b.bind(other);
            b.emit(Op::Call { callee: t, receiver: Some(0), args: Args::none(), results: Results::one(out) });
            b.jump(end);
            if when {
                b.bind(body);
                b.get_field(out, 0, "x");
                if uses { b.set_global("kept", t); }
                b.jump(end);
            }
            b.bind(usual);
            b.get_field(out, 0, "sum");
            b.bind(end);
            b.emit(Op::Clear { first: t, count: 1 });
            b.ret([out]);
            let mut m = Module { rules: RULES, functions: vec![b.finish().unwrap(), getter("sum")], init: vec![0], ..Module::default() };
            shorten(&mut m);
            crate::ir::verify::module(&m).unwrap_or_else(|why| panic!("{why}\n{m}"));
            let code = &m.functions[0].code;
            let at = code.iter().position(|i| matches!(i.op, Op::HasAccessor { function: 1, setter: false, .. }));
            if let Some(at) = at {
                let Op::Branch { when: true, to, .. } = code[at + 1].op else { panic!("{m}") };
                assert!(matches!(&code[to].op, Op::GetField { name: Const::Text(name), .. } if name == b"x"), "{m}");
                // What was there follows for every other function.
                assert!(matches!(code[at + 2].op, Op::FindAccessor { .. }));
            }
            at.is_some()
        };
        for when in [false, true] { assert!(shortened(false, when) && !shortened(true, when)); }
    }

    #[test]
    fn a_copy_of_an_initializer_is_told_the_class_in_a_loop() {
        for given in [1, 2] {
            let m = changed(program(true, false, |b| {
                let (n, r) = (b.reg(), b.reg());
                b.constant(n, Const::Num(1.0));
                let again = b.here();
                b.emit(Op::Construct { dst: r, class: 0, args: vec![n; given] });
                b.jump(again);
            }));
            // Its class is not known when it gets other arguments than it has parameters.
            let copies = usize::from(given == 1);
            assert_eq!(m.functions.len(), 4 + copies, "{m}");
            assert_eq!(count(&m, |op| matches!(op, Op::Instance { asks: true, .. })), copies);
            assert_eq!(count(&m, |op| matches!(op, Op::Closure { function: 4, .. })), copies);
            assert_eq!(count(&m, |op| matches!(op, Op::Construct { .. })), 1);
            for f in m.functions.iter().skip(4) {
                assert!(!f.code.iter().any(|i| matches!(i.op, Op::NewTarget { .. })));
                assert_eq!(f.captures, 1);
            }
        }
    }

    #[test]
    fn the_initializer_of_a_class_runs_by_a_call_on_an_object_there_is() {
        for asks in [false, true] {
            let m = changed(program(asks, false, |b| {
                let (object, ran, n) = (b.reg(), b.reg(), b.reg());
                b.constant(object, Const::Nil);
                b.constant(n, Const::Num(1.0));
                b.emit(Op::Initialize { ran, class: 0, member: Const::text("start"), object, target: 0, args: vec![n] });
                b.ret([ran, object]);
            }));
            assert_eq!(count(&m, |op| matches!(op, Op::FindInitializer { .. })), usize::from(!asks), "{m}");
            assert_eq!(count(&m, |op| matches!(op, Op::Initialize { .. })), 1);
        }
    }

    #[test]
    fn two_classes_with_the_same_names_keep_their_own_functions() {
        let mut b = Builder::new("main", 0);
        let (nil, one) = (b.reg(), b.reg());
        b.constant(nil, Const::Nil);
        b.constant(one, Const::Num(1.0));
        let mut calls = vec![];
        for k in 0..2 {
            let (proto, class, key, f, o) = (b.reg(), b.reg(), b.reg(), b.reg(), b.reg());
            b.emit(Op::NewClass { dst: class, name: Const::text("C"), bases: vec![], members: None });
            b.emit(Op::NewObject { dst: proto, kind: abi::OBJECT, proto: nil });
            for (on, name, value) in [(class, "prototype", proto), (proto, "constructor", class)] {
                b.constant(key, Const::text(name));
                b.emit(Op::Define { on, key, src: value, enumerable: false });
            }
            for (name, function) in [("start", 1 + 2 * k), ("plus", 2 + 2 * k)] {
                b.emit(Op::Closure { dst: f, function, captures: vec![] });
                b.constant(key, Const::text(name));
                b.emit(Op::Define { on: proto, key, src: f, enumerable: false });
            }
            b.emit(Op::Construct { dst: o, class, args: vec![one] });
            let at = b.function().code.len();
            b.emit(Op::GetField { dst: f, on: o, name: Const::text("plus"), called: true });
            b.emit(Op::Call { callee: f, receiver: Some(o), args: Args::none(), results: Results::one(o) });
            calls.push((at - 1, at + 1));
        }
        b.ret(Args::none());
        let functions = vec![b.finish().unwrap(), initializer(false), getter("plus"), initializer(false), getter("plus")];
        let mut m = Module { rules: RULES, functions, init: vec![0], ..Module::default() };
        m.library.hooks = vec![(Hook::Initialize, "start".into())];
        let found = expect::callees(&m, &infer::module(&m));
        for (k, (made, called)) in calls.into_iter().enumerate() {
            assert_eq!([made, called].map(|pc| found.get(&(0, pc)).copied()), [Some(1 + 2 * k), Some(2 + 2 * k)], "{m}");
        }
    }
}
