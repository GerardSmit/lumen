//! A path through an inlined initializer on which the only effects are named stores.
//! The caller must prove both the current closure and every addition before taking the
//! path. The ordinary instructions remain the way to learn those steps and to handle
//! anything else, including an inherited setter.
use super::{abi, Const, Ends, FuncId, Function, Module, Op, Reg, Rules};
use crate::ir::{live::Clean, Compare, Hook};
use std::collections::BTreeMap;

#[derive(Clone)]
pub(crate) enum Start {
    New { asks: bool },
    Existing { member: Const },
}

/// What must be checked about a class that another one is based on, and about the environment of the initializer of that
/// other one, before using any of the stores on this path.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Parent {
    /// The capture of that initializer that holds its class.
    pub home: Option<usize>,
    pub member: Const,
    /// What the initializer was looked up under.
    pub rules: Rules,
    pub function: FuncId,
    /// Captured cells read by the child. Each must still contain nil
    /// or the exact method whose body was inlined.
    pub cells: Vec<(usize, Option<FuncId>)>,
}

/// A [`Parent`] while the path has not come to its initializer.
#[derive(Default)]
struct Level {
    home: Option<usize>,
    lookup: Option<(Const, Rules)>,
    function: Option<FuncId>,
    cells: Vec<(usize, Option<FuncId>)>,
}

impl Level {
    /// Note that the path looks the initializer up under `member`. False when it did so under another name.
    fn looks_up(&mut self, member: &Const, rules: Rules) -> bool {
        if self.lookup.as_ref().is_some_and(|(old, _)| old != member) { return false; }
        self.lookup = Some((member.clone(), rules));
        true
    }

    fn parent(&self) -> Option<Parent> {
        let (member, rules) = self.lookup.clone()?;
        Some(Parent { home: self.home, member, rules, function: self.function?, cells: self.cells.clone() })
    }
}

/// A class and its initializer have a number: 0 is the one constructed, and each other is what the one before is based on.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Fact {
    Receiver, Nil, Hole, Flag(bool), Literal(usize), List, Input(Reg), Method(FuncId), Earlier(usize),
    /// What the initializer with the first number captured there.
    Capture(usize, usize),
    Cell(usize, usize),
    Class(usize),
    Initializer(usize),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Value {
    Input(Reg),
    Constant(Const),
}

#[derive(Clone)]
pub(crate) struct Field {
    pub pc: usize,
    pub name: Const,
    pub value: Value,
}

impl Field {
    pub(crate) fn input(&self) -> Option<Reg> {
        match self.value { Value::Input(r) => Some(r), Value::Constant(_) => None }
    }
}

#[derive(Clone)]
pub(crate) struct Initialization {
    pub start: Start,
    pub class: Reg,
    pub init: Reg,
    pub function: FuncId,
    /// The classes that it is based on, the nearest one first.
    pub parents: Vec<Parent>,
    /// The path is that of a library which goes over its values as declared.
    pub steps: bool,
    /// Where the new object goes, or the receiver that is there already.
    pub object: Reg,
    /// The sites that added the fields and the last values stored in them, in insertion order.
    pub fields: Vec<Field>,
    /// All writes except the new object and the initializer.
    pub scratch: Vec<Reg>,
    /// Those of them that are read after the exit, with what they hold there: a value, or the object.
    pub kept: Vec<(Reg, Option<Value>)>,
    pub next: usize,
}

impl Initialization {
    /// Only scratch writes disappear entirely. The result and initializer
    /// still have their old slots until the new fields have their owners.
    pub(crate) fn scratch_owners(&self, plain: impl Fn(u32) -> bool) -> Vec<u32> {
        self.scratch.iter().map(|&r| r as u32).filter(|&r| !plain(r)).collect()
    }

    /// Old frame words that the original instructions would overwrite.
    /// An existing receiver is changed in place, not replaced.
    pub(crate) fn overwritten(&self) -> impl Iterator<Item = Reg> + '_ {
        let object = matches!(self.start, Start::New { .. }).then_some(self.object);
        std::iter::once(self.init).chain(object).chain(self.scratch.iter().copied())
    }

    pub(crate) fn writes(&self, r: Reg) -> bool {
        self.overwritten().any(|slot| slot == r)
    }
}

/// Registers that a path can leave to what follows, besides the object.
const MOST_KEPT: usize = 8;

/// With `keeps`, a path that would have no end otherwise can leave something in [`Initialization::kept`].
pub(crate) fn plans(m: &Module, f: &Function, ends: &Ends, clean: &Clean, keeps: bool) -> BTreeMap<usize, Initialization> {
    (0..f.code.len()).filter_map(|pc| Some((pc, path(m, f, (ends, clean), pc, keeps)?))).collect()
}

fn path(m: &Module, f: &Function, (ends, clean): (&Ends, &Clean), pc: usize, keeps: bool) -> Option<Initialization> {
    let (start, class, init, mut object) = match &f.code[pc].op {
        Op::Instance { dst, init, class, asks } if dst != init && dst != class =>
            (Start::New { asks: *asks }, *class, *init, Some(*dst)),
        Op::FindInitializer { class, member, dst, asks: false } =>
            (Start::Existing { member: member.clone() }, *class, *dst, None),
        _ => return None,
    };
    let rules = m.rules_at(f, pc);
    if class == init || rules.has(Rules::FIELD_ROLES) { return None; }
    let (mut function, mut fields, mut scratch) = (None, Vec::<Field>::new(), Vec::new());
    // What reads of fields on the path gave.
    let mut earlier = Vec::<Value>::new();
    let derived = matches!(start, Start::New { asks: true })
        && !m.library.hooks.iter().any(|(h, _)| *h == Hook::Protect);
    let mut facts = BTreeMap::new();
    if let Some(r) = object { facts.insert(r, Fact::Receiver); }
    let mut levels = Vec::<Level>::new();
    let mut steps = false;
    let (mut at, mut exit, mut later) = (pc + 1, None, None);
    // Bound the work and the amount of straight-line code per construction. Only
    // follow forward edges with a known answer. No handler or loop entry is crossed.
    for _ in 0..256 {
        let Some(i) = f.code.get(at) else { break };
        // Each store on the path succeeds.
        if !m.rules_at(f, at).stores_alike(rules) || clean.entering(pc, at).is_some() { break; }
        let mut next = at + 1;
        let temporary = |r| r != init && Some(r) != object && r != class;
        let mut sets = None;
        match i.op {
            Op::Nop => {}
            Op::Jump { to } => next = to,
            Op::BranchNil { test, when, empty: false, to } => {
                let nil = match facts.get(&test) {
                    _ if test == init => false,
                    Some(Fact::Initializer(_) | Fact::Receiver | Fact::Method(_)) => false,
                    Some(Fact::Nil) => true,
                    _ => break,
                };
                if nil == when { next = to; }
            }
            Op::IsClosure { dst, src, function: id } if src == init && function.is_none() && temporary(dst) => {
                if !m.functions.get(id)?.traits.method { return None; }
                function = Some(id);
                sets = Some((dst, Fact::Flag(true)));
            }
            Op::Branch { test, when, to } => {
                let Some(&Fact::Flag(answer)) = facts.get(&test) else { break };
                if answer == when { next = to; }
            }
            Op::Intact { dst, steps: true } if temporary(dst) => {
                steps = true;
                sets = Some((dst, Fact::Flag(true)));
            }
            Op::CaptureOf { dst, closure, function: id, index, cell } if derived && temporary(dst) => {
                let number = match facts.get(&closure) {
                    _ if closure == init => 0,
                    Some(&Fact::Initializer(number)) => number,
                    _ => break,
                };
                let known = if number == 0 { function } else { levels[number - 1].function };
                if known != Some(id) || index >= m.functions[id].captures { break; }
                sets = Some((dst, if cell { Fact::Cell(number, index) } else { Fact::Capture(number, index) }));
            }
            Op::GetPrototype { dst, src } if derived && temporary(dst) && levels.len() < abi::Birth::LEVELS => {
                let (number, home) = match facts.get(&src) {
                    _ if src == class => (0, None),
                    Some(&Fact::Capture(number, index)) => (number, Some(index)),
                    _ => break,
                };
                if number != levels.len() { break; }
                levels.push(Level { home, ..Level::default() });
                sets = Some((dst, Fact::Class(levels.len())));
            }
            // A forwarded argument list is only an owner on the original
            // arm. No operation here can expose it, inspect it or mutate it.
            Op::New { dst, kind: abi::LIST, .. } if derived && temporary(dst) && fields.is_empty() => {
                sets = Some((dst, Fact::List));
            }
            Op::Const { dst, value: Const::Text(_) | Const::Int(_) | Const::Num(_) | Const::Int32(_) | Const::Float32(_) | Const::Null }
                if function.is_some() && temporary(dst) => {
                sets = Some((dst, Fact::Literal(at)));
            }
            // Whether it asks for the class is as certain as which function it is.
            Op::FindInitializer { class, ref member, dst, .. } if temporary(dst) => {
                let Some(&Fact::Class(number)) = facts.get(&class) else { break };
                if !levels[number - 1].looks_up(member, m.rules_at(f, at)) { break; }
                sets = Some((dst, Fact::Initializer(number)));
            }
            Op::IsClosure { dst, src, function: id } if temporary(dst) && matches!(facts.get(&src), Some(Fact::Initializer(_))) => {
                let Some(&Fact::Initializer(number)) = facts.get(&src) else { break };
                if !m.functions.get(id)?.traits.method { break; }
                let known = &mut levels[number - 1].function;
                if known.is_some_and(|old| old != id) { break; }
                *known = Some(id);
                sets = Some((dst, Fact::Flag(true)));
            }
            // Choose the non-nil arm only when the inliner has exposed
            // a method there. Its ordinary instructions must pass exactly
            // the same tests as those of the constructor.
            Op::GetCell { dst, cell, unset: false } if temporary(dst) => {
                let Some(&Fact::Cell(number, index)) = facts.get(&cell) else { break };
                if levels.get(number).is_none_or(|level| level.function.is_none()) { break; }
                let method = match f.code.get(at + 1..at + 3) {
                    Some([branch, check]) if matches!(branch.op, Op::BranchNil { test, when: true, empty: false, .. } if test == dst) =>
                        match check.op {
                            Op::IsClosure { src, function, .. } if src == dst && m.functions.get(function)?.traits.method => Some(function),
                            _ => None,
                        },
                    _ => None,
                };
                levels[number].cells.push((index, method));
                sets = Some((dst, method.map_or(Fact::Nil, Fact::Method)));
            }
            Op::IsClosure { dst, src, function: id } if temporary(dst) && facts.get(&src) == Some(&Fact::Method(id)) => {
                sets = Some((dst, Fact::Flag(true)));
            }
            Op::Copy { dst, src } if derived && facts.get(&src) == Some(&Fact::Receiver) => {
                if temporary(dst) { sets = Some((dst, Fact::Receiver)); }
                else if Some(dst) != object { break; }
            }
            Op::Copy { dst, src } if derived && temporary(dst) && src != init => {
                let fact = facts.get(&src).copied().unwrap_or(Fact::Input(src));
                sets = Some((dst, fact));
            }
            Op::Clear { first, count } if !levels.is_empty() && count <= 32 && (first..first + count).all(temporary) => {
                for r in first..first + count {
                    scratch.push(r);
                    facts.insert(r, Fact::Nil);
                }
            }
            Op::Const { dst, value: Const::Hole } if derived && temporary(dst) => sets = Some((dst, Fact::Hole)),
            Op::Const { dst, value: Const::Bool(value) } if function.is_some() && temporary(dst) => sets = Some((dst, Fact::Flag(value))),
            Op::Compare { dst, op: Compare::Same, lhs, rhs } if derived && temporary(dst) => {
                let same = match (facts.get(&lhs), facts.get(&rhs)) {
                    (Some(Fact::Hole), Some(Fact::Hole)) => true,
                    (Some(Fact::Receiver), Some(Fact::Hole)) | (Some(Fact::Hole), Some(Fact::Receiver)) => false,
                    _ => break,
                };
                sets = Some((dst, Fact::Flag(same)));
            }
            Op::GetField { dst, on, ref name, called: false } if temporary(dst) && facts.get(&on) == Some(&Fact::Receiver)
                && !rules.has(Rules::NIL_REMOVES) => {
                let Some(field) = fields.iter().find(|field| field.name == *name) else { break };
                earlier.push(field.value.clone());
                sets = Some((dst, Fact::Earlier(earlier.len() - 1)));
            }
            Op::SetField { on, name: Const::Text(_), src } | Op::Define { on, src, enumerable: true, .. } if function.is_some() => {
                if facts.get(&on) != Some(&Fact::Receiver) && (on == init || scratch.contains(&on) || object.is_some_and(|r| r != on)) { break; }
                let name = match &i.op {
                    Op::SetField { name, .. } => name,
                    Op::Define { key, .. } if !rules.has(Rules::NIL_REMOVES) => {
                        let Some(&Fact::Literal(k)) = facts.get(key) else { break };
                        let Op::Const { dst, value: name @ Const::Text(_) } = &f.code[k].op else { break };
                        // The site's cache is also used on other paths. It
                        // must be for the same literal as the one we proved.
                        if dst != key || !crate::ir::splice::keeps(f, k, at, *key) { break; }
                        name
                    }
                    _ => break,
                };
                // A second write changes the value alone. Where NIL takes a field away, it can add the field again.
                let old = fields.iter().position(|field| field.name == *name);
                if old.is_some() && rules.has(Rules::NIL_REMOVES) { break; }
                // A store cannot add one of these, and nothing adds one again.
                if name.is_own_name() && old.is_none() == matches!(i.op, Op::SetField { .. }) { break; }
                let value = match facts.get(&src) {
                    Some(&Fact::Input(r)) if !levels.is_empty() => Value::Input(r),
                    None => Value::Input(src),
                    Some(&Fact::Earlier(n)) => earlier[n].clone(),
                    Some(&Fact::Literal(k)) => {
                        let Op::Const { ref value, .. } = f.code[k].op else { break };
                        Value::Constant(value.clone())
                    }
                    Some(&Fact::Flag(v)) => Value::Constant(Const::Bool(v)),
                    Some(Fact::Nil) if !rules.has(Rules::NIL_REMOVES) => Value::Constant(Const::Nil),
                    _ => break,
                };
                if let Value::Input(r) = value {
                    if r == on || Some(r) == object || r == init || scratch.contains(&r) { break; }
                }
                object.get_or_insert(on);
                match old {
                    Some(old) => fields[old].value = value,
                    None => fields.push(Field { pc: at, name: name.clone(), value }),
                }
            }
            // The test for a constructor returning a replacement is often known
            // here. Stop at an unknown return and let the usual test decide.
            Op::Const { dst, value: Const::Nil } if function.is_some() && temporary(dst) => {
                sets = Some((dst, Fact::Nil));
            }
            Op::IsKind { dst, src, kinds, negate } if temporary(dst) => {
                let answer = match facts.get(&src) {
                    Some(Fact::Nil) => kinds.has(abi::ON_NIL),
                    Some(Fact::Receiver) if derived => crate::ir::scalars::table_answer(kinds)?,
                    _ => break,
                };
                sets = Some((dst, Fact::Flag(answer != negate)));
            }
            _ => break,
        }
        if next <= at || next >= f.code.len() { break; }
        if let Some((dst, value)) = sets {
            scratch.push(dst);
            facts.insert(dst, value);
        }
        if !fields.is_empty() && levels.iter().all(|level| level.function.is_some()) && ends.free_at(next, init) {
            let mut read: Vec<Reg> = scratch.iter().copied().filter(|&r| !ends.free_at(next, r)).collect();
            read.sort_unstable();
            read.dedup();
            let kept = if !read.is_empty() && (!keeps || exit.is_some() || read.len() > MOST_KEPT) { None } else {
                let holds = |r: &Reg| Some((*r, match *facts.get(r)? {
                    Fact::Receiver => None,
                    Fact::Nil => Some(Value::Constant(Const::Nil)),
                    Fact::Flag(v) => Some(Value::Constant(Const::Bool(v))),
                    Fact::Input(r) => {
                        if Some(r) == object || scratch.contains(&r) { return None; }
                        Some(Value::Input(r))
                    }
                    Fact::Earlier(n) => Some(earlier[n].clone()),
                    Fact::Literal(k) => match &f.code[k].op { Op::Const { value, .. } => Some(Value::Constant(value.clone())), _ => return None },
                    _ => return None,
                }));
                read.iter().map(holds).collect::<Option<Vec<_>>>()
            };
            if let Some(kept) = kept {
                let to = if kept.is_empty() { &mut exit } else { &mut later };
                *to = Some((next, fields.clone(), scratch.len(), levels.iter().filter_map(Level::parent).collect(), steps, kept));
            }
        }
        at = next;
    }
    let (mut next, fields, dead, parents, steps, kept) = exit.or(later)?;
    let mut object = object?;
    scratch.truncate(dead);
    // A final handoff needs no intermediate owner. Keep the original result
    // register when a handler, debugger or a later use can still read it.
    if matches!(start, Start::New { .. }) && next + 1 < f.code.len() && clean.entering(pc, next).is_none()
        && m.rules_at(f, next).stores_alike(rules) && ends.ends(next, object)
    {
        if let Op::Copy { dst, src } = f.code[next].op {
            if src == object && dst != object && dst != class && dst != init && !scratch.contains(&dst)
                && !fields.iter().map(|field| &field.value).chain(kept.iter().filter_map(|(_, v)| v.as_ref())).any(|v| *v == Value::Input(dst))
            {
                scratch.push(object);
                object = dst;
                next += 1;
            }
        }
    }
    scratch.sort_unstable();
    scratch.dedup();
    // A named local can become visible later, even without an explicit read.
    let hidden = |r: Reg| r == init || scratch.contains(&r) && !kept.iter().any(|k| k.0 == r);
    if f.locals.iter().any(|l| hidden(l.reg)) { return None; }
    Some(Initialization { start, class, init, function: function?, parents, steps, object, fields, scratch, kept, next })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{Args, Builder, Kinds, Local};

    fn example(existing: bool) -> Module {
        let mut b = Builder::new("construct", 4);
        let (new, init, test, given) = (b.reg(), b.reg(), b.reg(), b.reg());
        let object = if existing { 3 } else { new };
        let (slow, done) = (b.label(), b.label());
        if existing {
            b.emit(Op::FindInitializer { class: 0, member: Const::text("init"), dst: init, asks: false });
        } else {
            b.emit(Op::Instance { dst: object, init, class: 0, asks: false });
        }
        b.branch_nil(init, true, slow);
        b.emit(Op::IsClosure { dst: test, src: init, function: 1 });
        b.branch(test, false, slow);
        b.set_field(object, "right", 2);
        b.set_field(object, "left", 1);
        b.constant(given, Const::Nil);
        b.emit(Op::IsKind { dst: test, src: given, kinds: Kinds::of(&[abi::ON_NIL]), negate: false });
        b.branch(test, true, done);
        b.emit(Op::Copy { dst: object, src: given });
        b.bind(done);
        b.ret([object]);
        b.bind(slow);
        b.ret([init]);
        let mut g = Builder::new("method", 3);
        g.function().traits.method = true;
        g.ret(Args::none());
        Module { functions: vec![b.finish().unwrap(), g.finish().unwrap()], ..Module::default() }
    }

    fn first(m: &Module) -> Option<Initialization> {
        let f = &m.functions[0];
        plans(m, f, &Ends::of(f), &Clean::default(), false).remove(&0)
    }

    fn inputs(p: &Initialization) -> Vec<(usize, Reg)> {
        p.fields.iter().map(|field| (field.pc, field.input().unwrap())).collect()
    }

    #[test]
    fn parent_stores_precede_the_child_and_need_both_closures() {
        let mut b = Builder::new("construct", 3);
        let (obj, init, test, home, cell) = (b.reg(), b.reg(), b.reg(), b.reg(), b.reg());
        let (parent, base, alias, hole, current) = (b.reg(), b.reg(), b.reg(), b.reg(), b.reg());
        let (slow, ready) = (b.label(), b.label());
        b.emit(Op::Instance { dst: obj, init, class: 0, asks: true });
        b.emit(Op::IsClosure { dst: test, src: init, function: 1 });
        b.branch(test, false, slow);
        b.emit(Op::CaptureOf { dst: home, closure: init, function: 1, index: 0, cell: false });
        b.emit(Op::CaptureOf { dst: cell, closure: init, function: 1, index: 1, cell: true });
        b.constant(current, Const::Hole);
        b.emit(Op::GetPrototype { dst: parent, src: home });
        b.copy(alias, obj);
        b.constant(hole, Const::Hole);
        b.compare(test, Compare::Same, current, hole);
        b.branch(test, false, slow);
        b.emit(Op::FindInitializer { class: parent, member: Const::text("init"), dst: base, asks: false });
        b.branch_nil(base, true, slow);
        b.emit(Op::IsClosure { dst: test, src: base, function: 2 });
        b.branch(test, false, slow);
        b.set_field(obj, "left", 1);
        b.emit(Op::GetCell { dst: base, cell, unset: false });
        b.branch_nil(base, true, ready);
        b.jump(slow);
        b.bind(ready);
        b.set_field(alias, "right", 2);
        b.compare(test, Compare::Same, alias, hole);
        b.branch(test, true, slow);
        b.copy(obj, alias);
        b.get_field(test, obj, "right");
        b.ret([test]);
        b.bind(slow);
        b.ret(Args::none());
        let mut g = Builder::new("method", 2);
        g.function().traits.method = true;
        g.function().captures = 2;
        g.ret(Args::none());
        let g = g.finish().unwrap();
        let mut m = Module { functions: vec![b.finish().unwrap(), g.clone(), g], ..Module::default() };
        let p = first(&m).unwrap();
        assert_eq!(inputs(&p), [(15, 1), (19, 2)]);
        assert_eq!(p.next, 23);
        let [proof] = &p.parents[..] else { panic!() };
        assert_eq!((proof.home, proof.function, &proof.cells), (Some(0), 2, &vec![(1, None)]));
        let mut local = m.clone();
        crate::ir::scalars::regions::module(&mut local);
        assert!(matches!(local.functions[0].code[0].op, Op::GuardInstance { span: 23, .. }));
        m.functions[2].traits.method = false;
        assert!(first(&m).is_none());
        m.functions[2].traits.method = true;
        m.functions[0].code[5].op = Op::Copy { dst: current, src: 2 };
        assert!(first(&m).is_none());
    }

    #[test]
    fn a_forwarded_list_is_left_out() {
        let mut b = Builder::new("construct", 2);
        let (obj, init, test, parent, list, base, copy) = (b.reg(), b.reg(), b.reg(), b.reg(), b.reg(), b.reg(), b.reg());
        let slow = b.label();
        b.emit(Op::Instance { dst: obj, init, class: 0, asks: true });
        b.emit(Op::IsClosure { dst: test, src: init, function: 1 });
        b.branch(test, false, slow);
        b.copy(copy, 1);
        b.emit(Op::New { dst: list, kind: abi::LIST, items: vec![1, copy] });
        b.emit(Op::GetPrototype { dst: parent, src: 0 });
        b.emit(Op::FindInitializer { class: parent, member: Const::text("init"), dst: base, asks: true });
        b.branch_nil(base, true, slow);
        b.emit(Op::IsClosure { dst: test, src: base, function: 2 });
        b.branch(test, false, slow);
        b.set_field(obj, "left", 1);
        b.set_field(obj, "right", copy);
        b.get_field(test, obj, "right");
        b.ret([test]);
        b.bind(slow);
        b.ret([init]);
        let mut m = Module { functions: vec![b.finish().unwrap(), method(0), method(0)], ..Module::default() };
        let p = first(&m).unwrap();
        assert_eq!(inputs(&p), [(10, 1), (11, 1)]);
        assert_eq!(p.parents[0].function, 2);
        // Something else sees it.
        m.functions[0].code[5].op = Op::SetGlobal { name: Const::text("seen"), src: list };
        assert!(first(&m).is_none());
    }

    /// A function that a class can have as its initializer, with so many captures.
    fn method(captures: usize) -> Function {
        let mut g = Builder::new("method", 3);
        g.function().traits.method = true;
        g.function().captures = captures;
        g.ret(Args::none());
        g.finish().unwrap()
    }

    #[test]
    fn a_chain_of_classes_needs_a_proof_of_each() {
        let mut b = Builder::new("construct", 3);
        let (obj, init, test, home, class, base, above) = (b.reg(), b.reg(), b.reg(), b.reg(), b.reg(), b.reg(), b.reg());
        let slow = b.label();
        let found = |b: &mut Builder, src: Reg, function: FuncId, slow: usize| {
            b.emit(Op::IsClosure { dst: test, src, function });
            b.branch(test, false, slow);
        };
        b.emit(Op::Instance { dst: obj, init, class: 0, asks: true });
        found(&mut b, init, 1, slow);
        b.emit(Op::GetPrototype { dst: class, src: 0 });
        b.emit(Op::FindInitializer { class, member: Const::text("init"), dst: base, asks: true });
        found(&mut b, base, 2, slow);
        b.emit(Op::CaptureOf { dst: home, closure: base, function: 2, index: 1, cell: false });
        b.emit(Op::GetPrototype { dst: class, src: home });
        b.emit(Op::FindInitializer { class, member: Const::text("init"), dst: above, asks: false });
        found(&mut b, above, 3, slow);
        b.set_field(obj, "left", 1);
        b.set_field(obj, "right", 2);
        b.ret([obj]);
        b.bind(slow);
        b.ret([init]);
        let mut m = Module { functions: vec![b.finish().unwrap(), method(0), method(2), method(0)], ..Module::default() };
        let p = first(&m).unwrap();
        assert_eq!(inputs(&p), [(12, 1), (13, 2)]);
        let of = |p: &Initialization| p.parents.iter().map(|p| (p.home, p.function)).collect::<Vec<_>>();
        assert_eq!(of(&p), [(None, 2), (Some(1), 3)]);
        // The class is not the one that the initializer before captured.
        m.functions[0].code[8].op = Op::GetPrototype { dst: class, src: 0 };
        assert!(first(&m).is_none());
    }

    #[test]
    fn what_is_read_behind_the_path_is_left_there_when_a_plan_may_do_so() {
        let mut m = example(false);
        // The register of the known return is an argument of a call behind the path.
        let call = |args: Vec<Reg>| Op::Call { callee: 3, receiver: Some(4), args: args.into(), results: crate::ir::Results::NONE };
        m.functions[0].code[10].op = call(vec![7]);
        m.functions[0].code[11].op = Op::Return { values: Args::one(4) };
        let find = |m: &Module, keeps: bool| plans(m, &m.functions[0], &Ends::of(&m.functions[0]), &Clean::default(), keeps).remove(&0);
        let all = find(&m, true).unwrap();
        assert!(all.kept.is_empty() && all.next < 10, "an end that leaves nothing is taken where there is one");
        // All ends have to leave the object in a second register.
        let mut b = Builder::new("construct", 3);
        let (obj, init, test, on) = (b.reg(), b.reg(), b.reg(), b.reg());
        let slow = b.label();
        b.emit(Op::Instance { dst: obj, init, class: 0, asks: true });
        b.emit(Op::IsClosure { dst: test, src: init, function: 1 });
        b.branch(test, false, slow);
        b.copy(on, obj);
        b.copy(test, 2);
        b.set_field(on, "left", 1);
        b.emit(Op::Call { callee: 2, receiver: Some(on), args: Args::one(test), results: crate::ir::Results::NONE });
        b.ret([obj]);
        b.bind(slow);
        b.ret([init]);
        let mut m = Module { functions: vec![b.finish().unwrap(), method(0)], ..Module::default() };
        assert!(find(&m, false).is_none());
        let p = find(&m, true).unwrap();
        assert_eq!((p.next, &p.kept[..]), (6, &[(test, Some(Value::Input(2))), (on, None)][..]));
        // What the register is to hold is gone at the end of the path.
        m.functions[0].code[4].op = Op::Copy { dst: test, src: on };
        assert_eq!(find(&m, true).unwrap().kept, [(test, None), (on, None)]);
    }

    #[test]
    fn declared_fields_use_the_checked_method_and_the_original_owner() {
        let mut b = Builder::new("construct", 2);
        let (obj, init, test, parent, base, cell, method, key, value, result) =
            (b.reg(), b.reg(), b.reg(), b.reg(), b.reg(), b.reg(), b.reg(), b.reg(), b.reg(), b.reg());
        let slow = b.label();
        b.emit(Op::Instance { dst: obj, init, class: 0, asks: true });
        b.emit(Op::IsClosure { dst: test, src: init, function: 1 });
        b.branch(test, false, slow);
        b.emit(Op::CaptureOf { dst: cell, closure: init, function: 1, index: 0, cell: true });
        b.emit(Op::GetPrototype { dst: parent, src: 0 });
        b.emit(Op::FindInitializer { class: parent, member: Const::text("init"), dst: base, asks: false });
        b.emit(Op::IsClosure { dst: test, src: base, function: 2 });
        b.branch(test, false, slow);
        b.set_field(obj, "owner", 1);
        b.emit(Op::GetCell { dst: method, cell, unset: false });
        b.branch_nil(method, true, slow);
        b.emit(Op::IsClosure { dst: test, src: method, function: 3 });
        b.branch(test, false, slow);
        b.constant(key, "kind");
        b.constant(value, "a long shared literal");
        b.emit(Op::Define { on: obj, key, src: value, enumerable: true });
        b.constant(key, "again");
        b.get_field(value, obj, "owner");
        b.emit(Op::Define { on: obj, key, src: value, enumerable: true });
        b.get_field(result, obj, "again");
        b.ret([result]);
        b.bind(slow);
        b.ret([init]);
        let mut g = Builder::new("method", 1);
        g.function().traits.method = true;
        g.ret(Args::none());
        let g = g.finish().unwrap();
        let mut m = Module { functions: vec![b.finish().unwrap(), g.clone(), g.clone(), g], ..Module::default() };
        m.functions[1].captures = 1;
        let p = first(&m).unwrap();
        assert_eq!(p.parents[0].cells, [(0, Some(3))]);
        assert_eq!(p.fields.len(), 3);
        assert_eq!(p.fields[1].value, Value::Constant(Const::text("a long shared literal")));
        assert_eq!(p.fields[2].value, Value::Input(1));
        let mut local = m.clone();
        crate::ir::scalars::regions::module(&mut local);
        let f = &local.functions[0];
        let Op::GuardInstance { other, ref values, .. } = f.code[0].op else { panic!("{local}") };
        assert_eq!(values, &[1, 1]);
        assert!(f.code[1..other].iter().any(|i| matches!(i.op, Op::Copy { dst, src: 1 } if dst == result)));
        assert!(!f.code[1..other].iter().any(|i| matches!(i.op, Op::NewObject { .. } | Op::Define { .. })));
        m.functions[0].code[15].op = Op::Define { on: obj, key, src: value, enumerable: false };
        let prefix = first(&m).unwrap();
        assert_eq!(prefix.fields.len(), 1);
        assert!(prefix.next <= 15);
    }

    #[test]
    fn an_initializer_keeps_store_order_and_skips_only_a_known_primitive_return() {
        for existing in [false, true] {
            let mut m = example(existing);
            let p = first(&m).unwrap();
            assert_eq!(inputs(&p), [(4, 2), (5, 1)]);
            assert_eq!((p.function, p.next), (1, 10));
            assert_eq!(p.writes(p.object), !existing);
            assert!(p.writes(5) && p.writes(6) && p.writes(7));
            m.functions[0].code[6].op = Op::Copy { dst: 7, src: 1 };
            assert_eq!(first(&m).unwrap().next, 6);
            m.functions[0].code[5].op = Op::SetGlobal { name: Const::text("leaked"), src: p.object };
            assert_eq!(inputs(&first(&m).unwrap()), [(4, 2)]);
        }
    }

    #[test]
    fn a_caller_that_ignores_failed_stores_has_the_same_plan() {
        let mut m = example(false);
        let rules = m.rules_at(&m.functions[0], 0);
        for pc in [4, 5] { m.functions[0].code[pc].rules = Some(rules.with(Rules::IGNORED_WRITES)); }
        assert_eq!(inputs(&first(&m).unwrap()), [(4, 2), (5, 1)]);
        m.functions[0].code[5].rules = Some(rules.with(Rules::NIL_REMOVES));
        assert_eq!(inputs(&first(&m).unwrap()), [(4, 2)]);
    }

    #[test]
    fn a_repeated_field_is_added_once_with_its_last_value() {
        for existing in [false, true] {
            let mut m = example(existing);
            let Initialization { object: on, next, .. } = first(&m).unwrap();
            m.functions[0].code[5].op = Op::SetField { on, name: Const::text("right"), src: 1 };
            let p = first(&m).unwrap();
            assert_eq!(inputs(&p), [(4, 1)]);
            assert_eq!(p.next, next);
            let rules = m.rules;
            m.rules = rules.with(Rules::NIL_REMOVES);
            let p = first(&m).unwrap();
            assert_eq!((inputs(&p), p.next), (vec![(4, 2)], 5));
            m.rules = rules;
            m.functions[0].code[5].op = Op::SetField { on, name: Const::text("left"), src: 2 };
            assert_eq!(inputs(&first(&m).unwrap()), [(4, 2), (5, 2)]);
        }
    }

    #[test]
    fn the_general_call_arm_does_not_overwrite_inputs_on_the_guarded_path() {
        let mut m = example(false);
        m.functions[0].code[3].op = Op::Branch { test: 6, when: true, to: 5 };
        m.functions[0].code[4].op = Op::Call { callee: 5, receiver: Some(4), args: Args::none(), results: crate::ir::Results::one(1) };
        let p = first(&m).unwrap();
        assert_eq!(inputs(&p), [(5, 1)]);
        assert!(!p.writes(1));
    }

    #[test]
    fn a_last_handoff_can_write_the_result_directly() {
        let mut m = example(false);
        m.functions[0].code[10].op = Op::Copy { dst: 3, src: 4 };
        m.functions[0].code[11].op = Op::Return { values: Args::one(3) };
        let p = first(&m).unwrap();
        assert_eq!((p.next, p.object), (11, 3));
        assert!(p.writes(4));
        // The handoff destination and the original temporary can both
        // have old owners. Neither of the input words belongs here.
        assert_eq!(p.overwritten().collect::<Vec<_>>(), [5, 3, 4, 6, 7]);
        assert_eq!(p.scratch_owners(|_| false), [4, 6, 7]);
        m.functions[0].code[11].op = Op::Return { values: Args::one(4) };
        let p = first(&m).unwrap();
        assert_eq!((p.next, p.object), (10, 4));
    }

    #[test]
    fn guarding_old_owners_excludes_the_existing_receiver() {
        let p = first(&example(true)).unwrap();
        assert_eq!(p.overwritten().collect::<Vec<_>>(), [5, 6, 7]);
        assert_eq!(p.scratch_owners(|_| false), [6, 7]);
        assert!(!p.writes(p.object));
    }

    #[test]
    fn no_path_through_a_call_a_live_closure_or_an_unproved_receiver() {
        let mut m = example(false);
        m.functions[1].traits.method = false;
        assert!(first(&m).is_none());
        m.functions[1].traits.method = true;
        m.functions[0].locals.push(Local { name: "visible".into(), reg: 5, from: 10, to: 11 });
        assert!(first(&m).is_none());
        m.functions[0].locals.clear();
        m.functions[0].code[10].op = Op::Return { values: Args::one(5) };
        assert!(first(&m).is_none());
        m.functions[0].code[10].op = Op::Return { values: Args::one(4) };
        m.functions[0].code[4].op = Op::Call { callee: 5, receiver: Some(4), args: Args::none(), results: crate::ir::Results::NONE };
        assert!(first(&m).is_none());
    }
}
