//! A path through an inlined initializer on which the only effects are named stores.
//! The caller must prove both the current closure and every addition before taking the
//! path. The ordinary instructions remain the way to learn those steps and to handle
//! anything else, including an inherited setter.
use super::{abi, Const, Ends, FuncId, Function, Module, Op, Reg, Rules};
use crate::ir::{live::Clean, Compare, Hook, Intrinsic};
use std::collections::BTreeMap;

#[derive(Clone)]
pub(crate) enum Start {
    New { asks: bool },
    Existing { member: Const },
}

/// Facts about the immediate parent and the constructor's environment
/// that must be checked before using any of the stores on this path.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Parent {
    pub home: Option<usize>,
    pub member: Const,
    /// What its initializer was looked up under.
    pub rules: Rules,
    pub function: FuncId,
    /// Captured cells read by the child. Each must still contain nil
    /// or the exact method whose body was inlined.
    pub cells: Vec<(usize, Option<FuncId>)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fact {
    Receiver, Nil, Hole, Flag(bool), Capture(usize), Cell(usize),
    Parent(Option<usize>), Initializer, Literal(usize), List, Input(Reg),
    Method(FuncId), Earlier(usize),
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
    pub parent: Option<Parent>,
    /// The path is that of a library which goes over its values as declared.
    pub steps: bool,
    /// Where the new object goes, or the receiver that is there already.
    pub object: Reg,
    /// The sites that added the fields and the last values stored in them, in insertion order.
    pub fields: Vec<Field>,
    /// All writes except the new object and the initializer. Dead at the exit.
    pub scratch: Vec<Reg>,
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

pub(crate) fn plans(m: &Module, f: &Function, ends: &Ends, clean: &Clean) -> BTreeMap<usize, Initialization> {
    (0..f.code.len()).filter_map(|pc| Some((pc, path(m, f, ends, clean, pc)?))).collect()
}

fn path(m: &Module, f: &Function, ends: &Ends, clean: &Clean, pc: usize) -> Option<Initialization> {
    let (start, class, init, mut object) = match &f.code[pc].op {
        Op::Instance { dst, init, class, asks } if dst != init && dst != class =>
            (Start::New { asks: *asks }, *class, *init, Some(*dst)),
        Op::FindInitializer { class, member, dst } =>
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
    let (mut lookup, mut looked_up, mut parent) = (None, rules, None::<Parent>);
    let (mut needs_parent, mut steps) = (false, false);
    let (mut at, mut exit) = (pc + 1, None);
    // Bound the work and the amount of straight-line code per construction. Only
    // follow forward edges with a known answer. No handler or loop entry is crossed.
    for _ in 0..64 {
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
                    Some(Fact::Initializer | Fact::Receiver | Fact::Method(_)) => false,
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
            Op::CaptureOf { dst, closure, function: id, index, cell } if derived && closure == init
                && function == Some(id) && temporary(dst) && index < m.functions[id].captures => {
                sets = Some((dst, if cell { Fact::Cell(index) } else { Fact::Capture(index) }));
            }
            Op::GetPrototype { dst, src } if derived && temporary(dst) && !needs_parent => {
                let home = match facts.get(&src) {
                    _ if src == class => None,
                    Some(&Fact::Capture(index)) => Some(index),
                    _ => break,
                };
                sets = Some((dst, Fact::Parent(home)));
                needs_parent = true;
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
            Op::Library { dst, id: id @ (Intrinsic::HasOwn | Intrinsic::GetOwn), ref args }
                if derived && temporary(dst) && needs_parent => {
                let &[on, key] = args.as_slice() else { break };
                let (Some(&Fact::Parent(home)), Some(&Fact::Literal(k))) = (facts.get(&on), facts.get(&key)) else { break };
                let Op::Const { value: member @ Const::Text(_), .. } = &f.code[k].op else { break };
                let own = (home, member.clone());
                if lookup.as_ref().is_some_and(|old| old != &own) { break; }
                lookup = Some(own);
                looked_up = m.rules_at(f, at);
                sets = Some((dst, if id == Intrinsic::HasOwn { Fact::Flag(true) } else { Fact::Initializer }));
            }
            Op::FindInitializer { class, ref member, dst } if temporary(dst) => {
                let Some(&Fact::Parent(home)) = facts.get(&class) else { break };
                let own = (home, member.clone());
                if lookup.as_ref().is_some_and(|old| old != &own) { break; }
                lookup = Some(own);
                looked_up = m.rules_at(f, at);
                sets = Some((dst, Fact::Initializer));
            }
            Op::IsClosure { dst, src, function: id } if temporary(dst) && facts.get(&src) == Some(&Fact::Initializer) => {
                let Some((home, member)) = lookup.clone() else { break };
                if !m.functions.get(id)?.traits.method { break; }
                if parent.as_ref().is_some_and(|p| p.function != id) { break; }
                parent.get_or_insert(Parent { home, member, rules: looked_up, function: id, cells: vec![] });
                sets = Some((dst, Fact::Flag(true)));
            }
            // Choose the non-nil arm only when the inliner has exposed
            // a method there. Its ordinary instructions must pass exactly
            // the same tests as those of the constructor.
            Op::GetCell { dst, cell, unset: false } if temporary(dst) && parent.is_some() => {
                let Some(&Fact::Cell(index)) = facts.get(&cell) else { break };
                let method = match f.code.get(at + 1..at + 3) {
                    Some([branch, check]) if matches!(branch.op, Op::BranchNil { test, when: true, empty: false, .. } if test == dst) =>
                        match check.op {
                            Op::IsClosure { src, function, .. } if src == dst && m.functions.get(function)?.traits.method => Some(function),
                            _ => None,
                        },
                    _ => None,
                };
                parent.as_mut()?.cells.push((index, method));
                sets = Some((dst, method.map_or(Fact::Nil, Fact::Method)));
            }
            Op::IsClosure { dst, src, function: id } if temporary(dst) && facts.get(&src) == Some(&Fact::Method(id)) => {
                sets = Some((dst, Fact::Flag(true)));
            }
            Op::Copy { dst, src } if derived && facts.get(&src) == Some(&Fact::Receiver) => {
                if temporary(dst) && fields.is_empty() { sets = Some((dst, Fact::Receiver)); }
                else if Some(dst) != object { break; }
            }
            Op::Copy { dst, src } if derived && temporary(dst) && fields.is_empty() && src != init => {
                let fact = facts.get(&src).copied().unwrap_or(Fact::Input(src));
                sets = Some((dst, fact));
            }
            Op::Clear { first, count } if parent.is_some() && count <= 32 && (first..first + count).all(temporary) => {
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
                    Some(&Fact::Input(r)) if parent.is_some() => Value::Input(r),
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
        if !fields.is_empty() && (!needs_parent || parent.is_some()) && ends.free_at(next, init)
            && scratch.iter().all(|&r| ends.free_at(next, r)) {
            exit = Some((next, fields.clone(), scratch.len(), parent.clone(), steps));
        }
        at = next;
    }
    let (mut next, fields, dead, parent, steps) = exit?;
    let mut object = object?;
    scratch.truncate(dead);
    // A final handoff needs no intermediate owner. Keep the original result
    // register when a handler, debugger or a later use can still read it.
    if matches!(start, Start::New { .. }) && next + 1 < f.code.len() && clean.entering(pc, next).is_none()
        && m.rules_at(f, next).stores_alike(rules) && ends.ends(next, object)
    {
        if let Op::Copy { dst, src } = f.code[next].op {
            if src == object && dst != object && dst != class && dst != init && !scratch.contains(&dst)
                && !fields.iter().any(|field| field.input() == Some(dst))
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
    if f.locals.iter().any(|l| l.reg == init || scratch.contains(&l.reg)) { return None; }
    Some(Initialization { start, class, init, function: function?, parent, steps, object, fields, scratch, next })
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
            b.emit(Op::FindInitializer { class: 0, member: Const::text("init"), dst: init });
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
        plans(m, f, &Ends::of(f), &Clean::default()).remove(&0)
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
        b.emit(Op::FindInitializer { class: parent, member: Const::text("init"), dst: base });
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
        let proof = p.parent.unwrap();
        assert_eq!((proof.home, proof.function, proof.cells), (Some(0), 2, vec![(1, None)]));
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
    fn a_forwarded_list_and_own_read_need_the_same_parent_proof() {
        let mut b = Builder::new("construct", 2);
        let (obj, init, test, parent, key, list, alias, base, copy) =
            (b.reg(), b.reg(), b.reg(), b.reg(), b.reg(), b.reg(), b.reg(), b.reg(), b.reg());
        let slow = b.label();
        b.emit(Op::Instance { dst: obj, init, class: 0, asks: true });
        b.emit(Op::IsClosure { dst: test, src: init, function: 1 });
        b.branch(test, false, slow);
        b.copy(copy, 1);
        b.emit(Op::New { dst: list, kind: abi::LIST, items: vec![1, copy] });
        b.emit(Op::GetPrototype { dst: parent, src: 0 });
        b.constant(key, "init");
        b.emit(Op::library(test, Intrinsic::HasOwn, [parent, key]));
        b.branch(test, false, slow);
        b.emit(Op::library(alias, Intrinsic::GetOwn, [parent, key]));
        b.emit(Op::IsClosure { dst: test, src: alias, function: 2 });
        b.branch(test, false, slow);
        b.emit(Op::FindInitializer { class: parent, member: Const::text("init"), dst: base });
        b.branch_nil(base, true, slow);
        b.emit(Op::IsClosure { dst: test, src: base, function: 2 });
        b.branch(test, false, slow);
        b.set_field(obj, "left", 1);
        b.set_field(obj, "right", copy);
        b.get_field(test, obj, "right");
        b.ret([test]);
        b.bind(slow);
        b.ret([init]);
        let mut g = Builder::new("method", 3);
        g.function().traits.method = true;
        g.ret(Args::none());
        let g = g.finish().unwrap();
        let mut m = Module { functions: vec![b.finish().unwrap(), g.clone(), g], ..Module::default() };
        let p = first(&m).unwrap();
        assert_eq!(inputs(&p), [(16, 1), (17, 1)]);
        assert_eq!(p.parent.unwrap().function, 2);
        m.functions[0].code[6].op = Op::text(key, "other");
        assert!(first(&m).is_none());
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
        b.emit(Op::FindInitializer { class: parent, member: Const::text("init"), dst: base });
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
        assert_eq!(p.parent.unwrap().cells, [(0, Some(3))]);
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
