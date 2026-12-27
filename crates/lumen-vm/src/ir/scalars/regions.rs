//! Keep just the lifetime of a private instance in registers. A failed
//! guard goes to the original Instance, including its ordinary call arm.
//! Other entries to the same instructions still see the original program.
use super::{abi, forget, name, successors, table_answer, write_from, Act, Analysis, BTreeMap, BTreeSet,
    Build, Capture, Const, Held, Module, Op, Reg, Rules, State, Step, MOST_PARTS};
use crate::ir::{classes::initialization::{self, Initialization, Start}, fit, live::Clean, Inst};

const MOST_STEPS: usize = 96;
const MOST_ADDED: usize = 512;

/// Run after fitting. No later rewrite may move an instruction between
/// the guard and the original stores whose caches it reads.
pub(crate) fn module(m: &mut Module) {
    // NewObject inherits a declared layout from its prototype. The plain
    // image has no such slots. Only UseLayout can introduce one.
    let layouts = m.functions.iter().flat_map(|f| &f.code).any(|i| matches!(i.op, Op::UseLayout { .. }));
    for id in 0..m.functions.len() {
        let f = &m.functions[id];
        if f.traits.generator || f.traits.asynchronous || f.regs > 4096 || !f.locals.is_empty() { continue; }
        let count = f.code.iter().filter(|i| matches!(i.op, Op::Instance { .. })).count();
        let Some(mut a) = Analysis::for_sites(m, id, count) else { continue };
        // All other creations keep their original code, even when they
        // supply a value held in a private field.
        a.kept.extend(f.code.iter().enumerate().filter_map(|(pc, i)| super::makes(&i.op).then_some(pc)));
        let plans = initialization::plans(m, f, &a.ends, &Clean::default());
        let (mut added, mut regs, mut after) = (0, f.regs, 0);
        let mut insert = BTreeMap::new();
        for (pc, p) in plans {
            if pc < after || !matches!(p.start, Start::New { .. }) { continue; }
            let Some(r) = region(&a, pc, &p, layouts) else { continue };
            if added + r.code.len() > MOST_ADDED { break; }
            added += r.code.len();
            regs = regs.max(r.regs);
            after = p.next;
            insert.insert(pc, r);
        }
        if insert.is_empty() { continue; }
        let f = &mut m.functions[id];
        let mut places = Vec::with_capacity(f.code.len() + 1);
        let mut inner = Vec::new();
        f.regs = regs;
        for (pc, i) in std::mem::take(&mut f.code).into_iter().enumerate() {
            let base = f.code.len();
            places.push(base);
            if let Some(r) = insert.remove(&pc) {
                inner.extend(r.inner.into_iter().map(|(at, to)| (base + at, base + to)));
                f.code.extend(r.code);
            }
            f.code.push(i);
        }
        places.push(f.code.len());
        fit::moved(f, &places);
        for (at, to) in inner { *f.code[at].op.target_mut().unwrap() = to; }
    }
}

struct Region {
    code: Vec<Inst>,
    inner: Vec<(usize, usize)>,
    regs: usize,
}

/// The object has no externally visible identity. An arbitrary operation
/// can nevertheless need that identity, including through an exception
/// edge. Stop *before* it. Ordinary arithmetic may coerce other operands,
/// but it cannot reach this object and we never reuse a member lookup.
fn local(op: &Op) -> bool {
    matches!(op, Op::Nop | Op::Line { .. } | Op::Const { .. } | Op::Copy { .. } | Op::Clear { .. } | Op::Release { .. }
        | Op::Binary { .. } | Op::Negate { .. } | Op::Increment { .. } | Op::Invert { .. } | Op::Compare { .. }
        | Op::Truth { .. } | Op::CheckSet { .. } | Op::IsKind { .. } | Op::Jump { .. } | Op::Branch { .. }
        | Op::BranchNil { .. } | Op::BranchCompare { .. } | Op::ForPrep { .. } | Op::ForLoop { .. })
}

fn region(a: &Analysis<'_>, pc: usize, p: &Initialization, layouts: bool) -> Option<Region> {
    let f = a.f;
    let rules = a.rules(pc);
    if rules.has(Rules::NIL_REMOVES) || a.fixed.contains(&p.object) || p.fields.len() > MOST_PARTS { return None; }
    let mut parts = vec![];
    let mut sources = vec![];
    let mut literals = vec![];
    let proto = f.regs;
    for field in &p.fields {
        let part = name(&field.name)?;
        if parts.contains(&part) { return None; }
        parts.push(part);
        sources.push(match &field.value {
            initialization::Value::Input(r) => *r,
            initialization::Value::Constant(value) => {
                let dst = proto + 1 + literals.len();
                literals.push(Op::Const { dst, value: value.clone() });
                dst
            }
        });
    }
    let make = Act::Make { dst: p.object, parts: parts.iter().cloned().zip(sources.iter().copied().map(Capture::Reg)).collect() };
    let held = Held { sites: BTreeSet::from([pc]), other: false, torn: false, parts, exact: true, same: p.object };
    let mut incoming = BTreeMap::from([(p.next, State::from([(p.object, held)]))]);
    let mut work = BTreeSet::from([p.next]);
    let mut steps = BTreeMap::from([(pc, Step { act: make, ..Step::default() })]);
    let mut exits = BTreeMap::new();
    let mut gain = false;
    while let Some(at) = work.pop_first() {
        if at < p.next || at >= f.code.len() || steps.len() > MOST_STEPS { return None; }
        let before = &incoming[&at];
        let mut st = before.clone();
        let op = &f.code[at].op;
        let mut step = a.step(&mut st, at);
        if let Op::IsKind { dst, src, kinds, negate } = *op {
            if before.contains_key(&src) {
                if let Some(answer) = table_answer(kinds) {
                    step.kept.clear();
                    step.act = Act::Settled(Op::Const { dst, value: Const::Bool(answer != negate) });
                }
            }
        }
        let caught = a.pads[at].iter().any(|&h| before.keys().any(|&r| !a.ends.free_at(h, r)));
        if before.is_empty() || caught || !a.rules(at).stores_alike(rules) || !step.kept.is_empty()
            || matches!(step.act, Act::Leave) && !local(op)
        {
            // Return to the ordinary instruction, with every live alias
            // restored from one object. No constructor is called again.
            let mut step = Step { act: Act::Settled(Op::Jump { to: at }), ..Step::default() };
            if let Some((&reg, h)) = before.first_key_value() {
                if layouts || !h.exact || h.torn { return None; }
                step.build.push(Build { reg, kind: abi::OBJECT, parts: h.parts.clone(), proto: Some((proto, p.object)) });
            }
            exits.insert(at, before.keys().copied().collect::<Vec<_>>());
            steps.insert(at, step);
            continue;
        }
        // All aliases name one object. Keep just one owner per field,
        // even around a backedge or when the original register is reused.
        step.act = match step.act {
            Act::Read { dst, part, .. } => { gain = true; Act::Read { dst, on: p.object, part } }
            Act::Write { part, src, shown: true, .. } if matches!(op, Op::SetField { .. } | Op::SetIndex { .. }) => {
                gain = true;
                Act::Write { on: vec![p.object], part, src, shown: true }
            }
            Act::Copy { dst, .. } | Act::LetGo { on: dst, .. } => Act::Settled(Op::Const { dst, value: Const::Nil }),
            act @ (Act::Leave | Act::Settled(_)) => act,
            _ => return None,
        };
        let actual = match &step.act { Act::Settled(op) => op, _ => op };
        for to in successors(at, actual) {
            let mut next = st.clone();
            for &r in st.keys() { if a.ends.free_at(to, r) { forget(&mut next, r); } }
            if let Some(old) = incoming.get(&to) {
                // A join may change every field value, but not which
                // registers are aliases or which names they have.
                if *old != next { return None; }
            } else {
                incoming.insert(to, next);
                work.insert(to);
            }
        }
        steps.insert(at, step);
    }
    if !gain || exits.is_empty() { return None; }
    let order: Vec<_> = steps.keys().copied().collect();
    // The input itself can own an unchanged field until its last use.
    // In particular a returned record immediately taken apart needs
    // neither intermediate field words nor extra retains.
    let mut shared = BTreeMap::new();
    let mut changed: BTreeSet<_> = p.scratch.iter().copied().collect();
    for &at in steps.keys() {
        if at == pc || exits.contains_key(&at) { continue; }
        f.code[at].op.visit(&mut |r, w| if w { changed.insert(r); });
    }
    for (field, src) in p.fields.iter().zip(sources) {
        let part = name(&field.name)?;
        if src > proto || !changed.contains(&src) && !steps.values().any(|s| matches!(&s.act, Act::Write { part: k, .. } if k == &part)) {
            shared.insert((p.object, part), src);
        }
    }
    let (mut written, regs) = write_from(f, proto + 1 + literals.len(), &shared, steps)?;
    let saved = exits.values().any(|aliases| !aliases.is_empty());
    let values = p.fields.iter().filter_map(initialization::Field::input).collect();
    let guard = Op::GuardInstance { dst: proto, class: p.class, values, span: p.next - pc, other: 0 };
    let inst = |at: usize, op| Inst { op, at: f.code[at].at, rules: f.code[at].rules };
    let mut code = vec![inst(pc, guard)];
    code.extend(literals.into_iter().map(|op| inst(pc, op)));
    let mut starts = BTreeMap::new();
    let mut inner = Vec::new();
    for (n, &at) in order.iter().enumerate() {
        starts.insert(at, code.len());
        let (mut ops, branches) = written.remove(&at).unwrap_or_else(|| (vec![f.code[at].op.clone()], vec![]));
        if !branches.is_empty() { return None; }
        if at == pc {
            // Make puts the new fields in disjoint words, leaving the old
            // result aside in its own slot until its final NIL write. Retire
            // init here too. A release can now change the class: no lookup
            // depends on it any more, even on a later materialization.
            ops.push(Op::Const { dst: p.init, value: Const::Nil });
            ops.extend(p.scratch.iter().map(|&dst| Op::Const { dst, value: Const::Nil }));
        }
        if let Some(aliases) = exits.get(&at) {
            let jump = ops.pop()?;
            if let Some((&src, rest)) = aliases.split_first() {
                ops.extend(rest.iter().map(|&dst| Op::Copy { dst, src }));
            }
            let first = proto + usize::from(!saved);
            ops.extend((first..regs).map(|dst| Op::Const { dst, value: Const::Nil }));
            ops.push(jump);
        } else {
            let last = ops.last()?;
            if let Some(to) = last.target() { inner.push((code.len() + ops.len() - 1, to)); }
            let next = if at == pc { p.next } else { at + 1 };
            if !last.ends() && order.get(n + 1) != Some(&next) {
                inner.push((code.len() + ops.len(), next));
                ops.push(Op::Jump { to: 0 });
            }
        }
        // A return to a caller with different rules must still construct
        // and define the fields under the original initializer's rules.
        let source = if exits.contains_key(&at) { pc } else { at };
        code.extend(ops.into_iter().map(|op| inst(source, op)));
    }
    for (_, to) in &mut inner { *to = *starts.get(to)?; }
    inner.push((0, code.len()));
    Some(Region { code, inner, regs })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{Args, Builder, Flow};

    fn example(use_it: impl FnOnce(&mut Builder, Reg, Reg)) -> Module {
        let mut b = Builder::new("caller", 4);
        let (obj, init, test, result) = (b.reg(), b.reg(), b.reg(), b.reg());
        let slow = b.label();
        b.emit(Op::SetGlobal { name: Const::text("before"), src: 2 });
        b.emit(Op::Instance { dst: obj, init, class: 0, asks: false });
        b.emit(Op::IsClosure { dst: test, src: init, function: 1 });
        b.branch(test, false, slow);
        b.set_field(obj, "second", 2);
        b.set_field(obj, "first", 1);
        use_it(&mut b, obj, result);
        b.bind(slow);
        b.ret([init]);
        let mut g = Builder::new("initializer", 3);
        g.function().traits.method = true;
        g.ret(Args::none());
        let mut m = Module { functions: vec![b.finish().unwrap(), g.finish().unwrap()], ..Module::default() };
        module(&mut m);
        Flow::of(&m.functions[0]).unwrap();
        m
    }

    fn fast(m: &Module) -> &[Inst] {
        let f = &m.functions[0];
        let Op::GuardInstance { other, ref values, .. } = f.code[1].op else { panic!("{m}") };
        assert_eq!(values, &[2, 1]);
        assert!(matches!(f.code[other].op, Op::Instance { .. }));
        assert_eq!(f.code.iter().filter(|i| matches!(i.op, Op::SetGlobal { .. })).count(), 1);
        &f.code[2..other]
    }

    #[test]
    fn a_projection_in_an_ordinary_body_uses_the_incoming_owner() {
        let m = example(|b, obj, result| {
            let alias = b.reg();
            b.copy(alias, obj);
            b.get_field(result, alias, "first");
            b.call(result, 3, [result]);
            b.ret([result]);
        });
        let body = fast(&m);
        assert!(body.iter().any(|i| matches!(i.op, Op::Copy { dst: 7, src: 1 })));
        assert!(!body.iter().any(|i| matches!(i.op, Op::NewObject { .. } | Op::GetField { .. } | Op::Call { .. })));
        let Op::Jump { to } = body.last().unwrap().op else { panic!("{m}") };
        assert!(matches!(m.functions[0].code[to].op, Op::Call { .. }));
    }

    #[test]
    fn old_result_and_initializer_survive_until_the_private_fields_have_owners() {
        let m = example(|b, obj, result| {
            b.copy(1, 3);
            b.copy(2, 3);
            b.get_field(result, obj, "first");
            b.ret([result]);
        });
        let body = fast(&m);
        let where_is = |op: fn(&Op) -> bool| body.iter().position(|i| op(&i.op)).unwrap();
        let first = where_is(|op| matches!(op, Op::Copy { src: 1, .. }));
        let second = where_is(|op| matches!(op, Op::Copy { src: 2, .. }));
        let result = where_is(|op| matches!(op, Op::Const { dst: 4, value: Const::Nil }));
        let init = where_is(|op| matches!(op, Op::Const { dst: 5, value: Const::Nil }));
        assert!(first.max(second) < result && result < init);
    }

    #[test]
    fn a_backedge_keeps_fields_and_a_call_gets_one_object_in_order() {
        let m = example(|b, obj, result| {
            let (alias, done) = (b.reg(), b.label());
            b.copy(alias, obj);
            let again = b.here();
            b.get_field(result, alias, "second");
            b.set_field(obj, "first", result);
            b.branch(3, true, again);
            b.branch(2, false, done);
            b.call(result, 3, [obj, alias]);
            b.bind(done);
            b.ret([result]);
        });
        let body = fast(&m);
        assert!(body.iter().any(|i| matches!(i.op, Op::Branch { to, .. } if to >= 2 && to < body.len() + 2)));
        assert_eq!(body.iter().filter(|i| matches!(i.op, Op::NewObject { .. })).count(), 1);
        assert!(body.iter().any(|i| matches!(i.op, Op::Copy { dst: 8, src: 4 })));
        let names: Vec<_> = body.iter().filter_map(|i| match &i.op {
            Op::Const { value: Const::Text(s), .. } => Some(s.as_slice()), _ => None,
        }).collect();
        assert_eq!(names, [b"second".as_slice(), b"first".as_slice()]);
    }

    #[test]
    fn an_unknown_read_before_the_first_gain_keeps_the_original() {
        let m = example(|b, obj, result| {
            b.get_field(result, obj, "inherited");
            b.ret([result]);
        });
        assert!(!m.functions[0].code.iter().any(|i| matches!(i.op, Op::GuardInstance { .. })));
    }
}
