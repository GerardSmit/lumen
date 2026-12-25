//! Spells out what makes instances of classes and what reads and stores in fields that call functions: as ordinary
//! calls, which later passes know as well as any other.
//!
//! Nothing here is proven. A class, its prototype and the accessors on it can change at any time, through any object
//! that leads there, so each place asks first ([`Op::Instance`], [`Op::FindAccessor`]) what is there now, and what was
//! written stays as the other way. The answers come from what the output keeps of the lookup before, for as long as
//! nothing changed that it went through. This pass only decides where asking is worth it.
use super::splice::{replace_with, Sequence, Straight};
use super::{expect, infer, opt, specialize::looped};
use super::{Args, Const, Function, Kinds, Module, Op, Reg, Results, Rules};
use crate::aot_abi::dynamic as abi;
use std::collections::{BTreeMap, BTreeSet};

/// Functions of more instructions keep what they have, and those with more registers.
const MOST_CODE: usize = 4_000;
const MOST_REGS: usize = 8_000;
/// Instructions of a function that is worth a call of its own here.
const MOST_CALLED: usize = 60;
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

#[derive(Clone, Copy)]
enum Change { Read, Store, Make }

pub(crate) fn module(m: &mut Module) {
    // A call can suspend where an accessor or a construction cannot.
    if m.suspends { return; }
    let accessors = Accessors::of(m);
    let makes = |f: &Function| f.code.iter().any(|i| matches!(i.op, Op::Construct { .. }));
    let expected = if m.functions.iter().any(makes) { expect::callees(m, &infer::module(m)) } else { BTreeMap::new() };
    // An initializer that asks for the class needs the construction to tell it.
    let called: Vec<bool> = m.functions.iter().map(|g| {
        let t = &g.traits;
        t.method && !(t.generator || t.asynchronous || t.promise || t.variadic || t.elsewhere) && g.code.len() <= MOST_CALLED
            && !g.code.iter().any(|i| matches!(i.op, Op::NewTarget { .. }))
    }).collect();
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
                Op::GetField { name, called: false, .. } if accessors.has(name, false) => Change::Read,
                Op::SetField { name, .. } if accessors.has(name, true) => Change::Store,
                Op::Construct { .. } if expected.get(&(id, pc)).is_some_and(|&g| called[g]) => Change::Make,
                _ => continue,
            };
            found.insert(pc, change);
        }
        if found.is_empty() { continue; }
        let replaces: BTreeSet<usize> = found.keys().copied().filter(|&pc| m.rules_at(f, pc).has(Rules::CONSTRUCTOR_RESULT)).collect();
        let f = &mut m.functions[id];
        let free = f.regs;
        f.regs += 4;
        replace_with(f, |pc, op, out| match found.get(&pc) {
            Some(change) => change.write(free, replaces.contains(&pc), op).finish(out),
            None => {
                out.push(op);
                vec![]
            }
        });
        // A failure leaves a function that does the same.
        let _ = opt::function(m, id);
    }
}

impl Change {
    /// `op` with the other way before it. Four registers from `t` are free.
    fn write(self, t: Reg, replaces: bool, op: Op) -> Sequence {
        let mut s = Sequence::default();
        let (usual, over) = (s.label(), s.label());
        match (self, &op) {
            (Self::Read, &Op::GetField { dst, on, ref name, .. }) => {
                s.op(Op::FindAccessor { dst: t, on, name: name.clone(), setter: false });
                s.branch(Op::BranchNil { test: t, when: true, empty: false, to: 0 }, usual);
                s.op(Op::Call { callee: t, receiver: Some(on), args: Args::none(), results: Results::one(dst) });
                s.op(Op::Clear { first: t, count: 1 });
            }
            (Self::Store, &Op::SetField { on, ref name, src }) => {
                s.op(Op::FindAccessor { dst: t, on, name: name.clone(), setter: true });
                s.branch(Op::BranchNil { test: t, when: true, empty: false, to: 0 }, usual);
                s.op(Op::Call { callee: t, receiver: Some(on), args: Args::one(src), results: Results::NONE });
                s.op(Op::Clear { first: t, count: 1 });
            }
            (Self::Make, Op::Construct { dst, class, args }) => {
                let (object, init, given, kept) = (t, t + 1, t + 2, t + 3);
                s.op(Op::Instance { dst: object, init, class: *class });
                s.branch(Op::BranchNil { test: init, when: true, empty: false, to: 0 }, usual);
                s.op(Op::Call { callee: init, receiver: Some(object), args: args.clone().into(), results: Results::one(given) });
                if replaces {
                    let (own, done) = (s.label(), s.label());
                    s.op(Op::IsKind { dst: kept, src: given, kinds: PLAIN, negate: false });
                    s.branch(Op::Branch { test: kept, when: true, to: 0 }, own);
                    s.op(Op::Copy { dst: *dst, src: given });
                    s.jump(done);
                    s.bind(own);
                    s.op(Op::Copy { dst: *dst, src: object });
                    s.bind(done);
                } else {
                    s.op(Op::Copy { dst: *dst, src: object });
                }
                s.op(Op::Clear { first: t, count: 3 });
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
        // A name that plain fields have, other rules, and calls that could suspend.
        assert_eq!(count(&changed(program(false, true, uses)), |op| matches!(op, Op::FindAccessor { .. })), 0);
        let mut m = program(false, false, uses);
        m.rules = RULES.with(Rules::FIELD_ROLES);
        assert_eq!(count(&changed(m), |op| matches!(op, Op::FindAccessor { .. })), 0);
        let mut m = program(false, false, uses);
        m.suspends = true;
        assert_eq!(count(&changed(m), |op| matches!(op, Op::FindAccessor { .. })), 0);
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
}
