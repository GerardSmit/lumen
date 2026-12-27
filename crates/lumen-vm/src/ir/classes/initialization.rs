//! A path through an inlined initializer on which the only effects are named stores.
//! The caller must prove both the current closure and every addition before taking the
//! path. The ordinary instructions remain the way to learn those steps and to handle
//! anything else, including an inherited setter.
use super::{abi, Const, Ends, FuncId, Function, Module, Op, Reg, Rules};
use crate::ir::live::Clean;
use std::collections::BTreeMap;

#[derive(Clone)]
pub(crate) enum Start {
    New { asks: bool },
    Existing { member: Const },
}

#[derive(Clone)]
pub(crate) struct Initialization {
    pub start: Start,
    pub class: Reg,
    pub init: Reg,
    pub function: FuncId,
    /// Where the new object goes, or the receiver that is there already.
    pub object: Reg,
    /// Original store sites in order, and the incoming registers they read.
    pub fields: Vec<(usize, Reg)>,
    /// All writes except the new object and the initializer. Dead at the exit.
    pub scratch: Vec<Reg>,
    pub next: usize,
}

impl Initialization {
    pub(crate) fn writes(&self, r: Reg) -> bool {
        r == self.init || (matches!(self.start, Start::New { .. }) && r == self.object) || self.scratch.contains(&r)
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
    let (mut function, mut fields, mut scratch) = (None, Vec::new(), Vec::new());
    let (mut flag, mut nil) = (None, None);
    let (mut at, mut exit) = (pc + 1, None);
    // Bound the work and the amount of straight-line code per construction. Only
    // follow forward edges with a known answer. No handler or loop entry is crossed.
    for _ in 0..32 {
        let Some(i) = f.code.get(at) else { break };
        if m.rules_at(f, at) != rules || clean.entering(pc, at).is_some() { break; }
        let mut next = at + 1;
        let temporary = |r| r != init && Some(r) != object && r != class;
        match i.op {
            Op::Nop => {}
            Op::Jump { to } => next = to,
            Op::BranchNil { test, when, empty: false, to } if test == init => {
                if !when { next = to; }
            }
            Op::IsClosure { dst, src, function: id } if src == init && function.is_none() && temporary(dst) => {
                if !m.functions.get(id)?.traits.method { return None; }
                function = Some(id);
                scratch.push(dst);
                flag = Some((dst, true));
                nil = None;
            }
            Op::Branch { test, when, to } => {
                let Some((r, answer)) = flag else { break };
                if r != test { break; }
                if answer == when { next = to; }
            }
            Op::SetField { on, name: Const::Text(_), src } if function.is_some() => {
                if on == init || scratch.contains(&on) || object.is_some_and(|r| r != on)
                    || src == on || src == init || scratch.contains(&src) { break; }
                object = Some(on);
                fields.push((at, src));
            }
            // The test for a constructor returning a replacement is often known
            // here. Stop at an unknown return and let the usual test decide.
            Op::Const { dst, value: Const::Nil } if !fields.is_empty() && temporary(dst) => {
                scratch.push(dst);
                nil = Some(dst);
                flag = None;
            }
            Op::IsKind { dst, src, kinds, negate } if Some(src) == nil && temporary(dst) => {
                scratch.push(dst);
                flag = Some((dst, kinds.has(abi::ON_NIL) != negate));
                nil = None;
            }
            _ => break,
        }
        if next <= at || next >= f.code.len() { break; }
        if !fields.is_empty() && ends.free_at(next, init) && scratch.iter().all(|&r| ends.free_at(next, r)) {
            exit = Some((next, fields.len(), scratch.len()));
        }
        at = next;
    }
    let (mut next, count, dead) = exit?;
    let mut object = object?;
    fields.truncate(count);
    scratch.truncate(dead);
    // A final handoff needs no intermediate owner. Keep the original result
    // register when a handler, debugger or a later use can still read it.
    if matches!(start, Start::New { .. }) && next + 1 < f.code.len() && clean.entering(pc, next).is_none()
        && m.rules_at(f, next) == rules && ends.ends(next, object)
    {
        if let Op::Copy { dst, src } = f.code[next].op {
            if src == object && dst != object && dst != class && dst != init && !scratch.contains(&dst)
                && !fields.iter().any(|&(_, r)| r == dst)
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
    Some(Initialization { start, class, init, function: function?, object, fields, scratch, next })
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

    #[test]
    fn an_initializer_keeps_store_order_and_skips_only_a_known_primitive_return() {
        for existing in [false, true] {
            let mut m = example(existing);
            let p = first(&m).unwrap();
            assert_eq!(p.fields, [(4, 2), (5, 1)]);
            assert_eq!((p.function, p.next), (1, 10));
            assert_eq!(p.writes(p.object), !existing);
            assert!(p.writes(5) && p.writes(6) && p.writes(7));
            m.functions[0].code[6].op = Op::Copy { dst: 7, src: 1 };
            assert_eq!(first(&m).unwrap().next, 6);
            m.functions[0].code[5].op = Op::SetGlobal { name: Const::text("leaked"), src: p.object };
            assert_eq!(first(&m).unwrap().fields, [(4, 2)]);
        }
    }

    #[test]
    fn the_general_call_arm_does_not_overwrite_inputs_on_the_guarded_path() {
        let mut m = example(false);
        m.functions[0].code[3].op = Op::Branch { test: 6, when: true, to: 5 };
        m.functions[0].code[4].op = Op::Call { callee: 5, receiver: Some(4), args: Args::none(), results: crate::ir::Results::one(1) };
        let p = first(&m).unwrap();
        assert_eq!(p.fields, [(5, 1)]);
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
        m.functions[0].code[11].op = Op::Return { values: Args::one(4) };
        let p = first(&m).unwrap();
        assert_eq!((p.next, p.object), (10, 4));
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
