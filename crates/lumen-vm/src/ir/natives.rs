//! Runs library functions in place where they are only guessed.
//!
//! `ir/resolve.rs` needs a proof that nothing changed the library. One object that a program gets hold of, such as the
//! namespace itself behind a field of some other object, ends that for all its names. A call that is written like one of
//! a library function then tests what it found ([`Op::RunsNative`]) and does the operation itself. The call stays for
//! anything else.
//!
//! Where the output knows whether the library is as declared ([`Op::Intact`]), a call through the global of a namespace asks
//! that before its lookups, and does without them. A constant there is read the same way. The answer holds for all calls up to the next
//! operation that can run code. What the lookup would have found is decided then: a change between it and the
//! call, by an argument, comes too late for this call in either way. A call of the namespace itself is done like that, too.
use super::live::{entered, Ends};
use super::resolve::{operation, stands_alone};
use super::splice::{keeps, replace_with, Sequence, Straight};
use super::{infer, opt, specialize::looped, Compare, Const, FuncId, Function, Global, Hook, Intrinsic, Module, Op, Reg, Results, Rules, Type};
use std::collections::{BTreeMap, BTreeSet};

/// Functions of more instructions, and those with more registers, keep their calls.
const MOST_CODE: usize = 20_000;
const MOST_REGS: usize = 8_000;

/// How control gets to the instructions of a function.
struct Ways {
    straight: Straight,
    /// The jumps from one instruction to another, and none for the start of a handler.
    jumps: Vec<(Option<usize>, usize)>,
}

/// How many instructions a call can be behind the lookup of what it calls.
const MOST_BETWEEN: usize = 200;

impl Ways {
    fn of(f: &Function) -> Self {
        let handlers = f.frame_handler.iter().map(|h| h.at).chain(f.code.iter().filter_map(|i| match i.op { Op::Enter { handler, .. } => Some(handler), _ => None }));
        let mut jumps: Vec<_> = f.code.iter().enumerate().filter_map(|(from, i)| Some((Some(from), i.op.target()?))).collect();
        jumps.extend(handlers.map(|at| (None, at)));
        Self { straight: Straight::of(f), jumps }
    }

    /// As [`Straight::origin`], and also over jumps where control gets from there to `pc` whatever way it takes, and
    /// from nowhere else. An argument between a lookup and its call can be a condition.
    fn origin(&self, f: &Function, pc: usize, r: Reg) -> Option<(usize, Reg)> {
        self.straight.origin(f, pc, r).or_else(|| {
            let writes = |at: &usize| { let mut found = false; f.code[*at].op.visit(&mut |w, writes| found |= writes && w == r); found };
            let at = (0..pc).rev().take(MOST_BETWEEN).find(writes)?;
            let between = |at_: usize| at < at_ && at_ < pc;
            let closed = self.jumps.iter().all(|&(from, to)| from.is_some_and(between) == (between(to) || to == pc));
            closed.then_some((at, r))
        })
    }

    /// Whether no way out of the instructions between `from` and `pc` leads to where something reads one of `regs`.
    fn only_here(&self, ends: &Ends, from: usize, pc: usize, regs: &[Reg]) -> bool {
        self.jumps.iter()
            .filter(|&&(at, to)| at.is_some_and(|at| from < at && at < pc) && !(from < to && to <= pc))
            .all(|&(_, to)| regs.iter().all(|&r| ends.free_at(to, r)))
    }
}

struct Names<'m> {
    /// The functions in namespaces: by name, the namespace and what it is there.
    members: BTreeMap<&'m [u8], Vec<(&'m str, Intrinsic)>>,
    /// What a call of a namespace runs, by its name.
    calls: BTreeMap<&'m [u8], Intrinsic>,
}

impl<'m> Names<'m> {
    fn of(globals: &'m [(String, Global)]) -> Self {
        let mut out: BTreeMap<&[u8], Vec<(&str, Intrinsic)>> = BTreeMap::new();
        let calls = globals.iter().filter_map(|(space, global)| match global { Global::Callable { call, .. } => Some((space.as_bytes(), *call)), _ => None });
        for (space, global) in globals {
            let (Global::Library(fields) | Global::Callable { fields, .. }) = global else { continue };
            for (name, field) in fields {
                if let Global::Value(Const::Native(id)) = field { out.entry(name.as_bytes()).or_default().push((space, *id)); }
            }
        }
        Self { members: out, calls: calls.collect() }
    }

    /// The call at `pc` with its lookups, when these are of a namespace by its global and only the call uses them.
    fn looked_up(&self, f: &Function, ways: &Ways, ends: &Ends, pc: usize) -> Option<Lookup> {
        let Op::Call { callee, receiver, args, results: Results::To { first, count: count @ (0 | 1) } } = &f.code[pc].op else { return None };
        let (field, found) = ways.origin(f, pc, *callee)?;
        let (id, global, on) = match &f.code[field].op {
            Op::GetField { on, .. } => {
                let (global, space) = ways.straight.origin(f, field, *on)?;
                if !matches!(f.code[global].op, Op::GetGlobal { .. }) || space != *on || on == callee || !keeps(f, global, pc, *on) { return None; }
                (self.called(f, ways, pc)?, global, on)
            }
            Op::GetGlobal { name: Const::Text(name), .. } => {
                let id = *self.calls.get(&name[..])?;
                if args.open || !stands_alone(id, args.regs.len()) { return None; }
                (id, field, callee)
            }
            _ => return None,
        };
        if found != *callee || !keeps(f, field, pc, *callee) || receiver.is_some_and(|r| r == *callee) { return None; }
        let used = |at: usize| { let mut found = false; f.code[at].op.visit(&mut |r, _| found |= r == *on || r == *callee); found };
        // A handler that only covers a part of it could read them too.
        let covers = |at: usize| matches!(f.code[at].op, Op::Enter { .. } | Op::Leave);
        if (global + 1..pc).any(|at| at != field && (used(at) || covers(at) || at < field && !still(&f.code[at].op))) { return None; }
        if !ways.only_here(ends, global, pc, &[*on, *callee]) { return None; }
        let gone = |r: Reg| ends.ends(pc, r) || (*first..first + count).contains(&r);
        (!args.regs.iter().any(|r| r == on || r == callee) && gone(*on) && gone(*callee)).then_some(Lookup { id, global, field })
    }

    /// The library function that the call at `pc` is written like. Only a guess.
    fn called(&self, f: &Function, ways: &Ways, pc: usize) -> Option<Intrinsic> {
        let Op::Call { callee, args, results: Results::To { count: 0 | 1, .. }, .. } = &f.code[pc].op else { return None };
        if args.open { return None; }
        let (at, r) = ways.origin(f, pc, *callee)?;
        let Op::GetField { dst, on, name: Const::Text(name), .. } = &f.code[at].op else { return None };
        if *dst != r { return None; }
        let named = self.members.get(&name[..])?;
        let space = ways.straight.origin(f, at, *on).and_then(|(at, _)| match &f.code[at].op {
            Op::GetGlobal { name: Const::Text(name), .. } => Some(name),
            _ => None,
        });
        let id = match (space, &named[..]) {
            (Some(space), all) => all.iter().find(|(s, _)| s.as_bytes() == &space[..])?.1,
            // Out of a variable, where only one namespace has the name.
            (None, &[(_, id)]) => id,
            _ => return None,
        };
        stands_alone(id, args.regs.len()).then_some(id)
    }
}

/// What the answer to [`Op::Intact`] stands for.
struct Declared<'m> {
    /// The name under which a namespace holds what a call of it runs.
    call: Vec<u8>,
    /// The constants in namespaces, by the names of both.
    constants: BTreeMap<(&'m [u8], &'m [u8]), &'m Const>,
    /// The globals that the program assigns, also by a store to an object that may hold them, and the members that
    /// it assigns through a global. Relying on one of those would make the answer no for all the others.
    spaces: BTreeSet<Vec<u8>>,
    members: BTreeSet<(Vec<u8>, Vec<u8>)>,
    /// The members that it is asked for.
    relied: BTreeMap<(Vec<u8>, Vec<u8>), Const>,
}

impl<'m> Declared<'m> {
    fn of(m: &Module, globals: &'m [(String, Global)]) -> Self {
        let mut constants = BTreeMap::new();
        for (space, global) in globals {
            let (Global::Library(fields) | Global::Callable { fields, .. }) = global else { continue };
            for (name, field) in fields {
                if let Global::Value(value @ (Const::Num(_) | Const::Int(_) | Const::Int32(_) | Const::Float32(_) | Const::Bool(_))) = field {
                    constants.insert((space.as_bytes(), name.as_bytes()), value);
                }
            }
        }
        let mut spaces: BTreeSet<Vec<u8>> = m.exports.iter().map(|(name, _)| name.as_bytes().to_vec()).collect();
        let mut members = BTreeSet::new();
        for f in m.functions.iter().filter(|f| !f.traits.elsewhere) {
            let mut straight = None;
            for (pc, i) in f.code.iter().enumerate() {
                match &i.op {
                    Op::SetGlobal { name: Const::Text(name), .. } => { spaces.insert(name.clone()); }
                    Op::SetField { on, name: Const::Text(name), .. } => {
                        let straight = straight.get_or_insert_with(|| Straight::of(f));
                        match straight.origin(f, pc, *on).and_then(|(at, _)| global(&f.code[at].op)) {
                            Some(space) => { members.insert((space.to_vec(), name.clone())); }
                            None if globals.iter().any(|(global, _)| global.as_bytes() == name) => { spaces.insert(name.clone()); }
                            None => {}
                        }
                    }
                    _ => {}
                }
            }
        }
        let call = m.library.hooks.iter().find(|(hook, _)| *hook == Hook::Call).map(|(_, name)| name.as_bytes().to_vec()).unwrap_or_default();
        Self { call, constants, spaces, members, relied: BTreeMap::new() }
    }

    /// The names of the member that the instruction `field` reads from the global that `space` does, where the program
    /// leaves both alone. For one instruction it is what a call of the global runs.
    fn names<'f>(&'f self, f: &'f Function, space: usize, field: usize) -> Option<(&'f [u8], &'f [u8])> {
        let name = match &f.code[field].op {
            Op::GetField { name: Const::Text(name), .. } => name,
            _ if space == field && !self.call.is_empty() => &self.call,
            _ => return None,
        };
        let space = global(&f.code[space].op)?;
        (!self.spaces.contains(space) && !self.members.contains(&(space.to_vec(), name.clone()))).then_some((space, &name[..]))
    }

    /// The constant that the instruction at `pc` reads, when it is one of a namespace by its global that nothing else uses.
    fn constant(&self, f: &Function, ways: &Ways, ends: &Ends, pc: usize) -> Option<Constant> {
        let Op::GetField { dst, on, called: false, .. } = f.code[pc].op else { return None };
        let (from, space) = ways.straight.origin(f, pc, on)?;
        let value = *self.constants.get(&self.names(f, from, pc)?)?;
        if space != on || !keeps(f, from, pc, on) || !(dst == on || ends.ends(pc, on)) || !ways.only_here(ends, from, pc, &[on]) { return None; }
        let used = |at: usize| { let mut found = false; f.code[at].op.visit(&mut |r, _| found |= r == on); found };
        (from + 1..pc).all(|at| !used(at) && still(&f.code[at].op)).then(|| Constant { dst, global: from, value: value.clone() })
    }
}

/// The global that the operation reads.
fn global(op: &Op) -> Option<&[u8]> {
    match op { Op::GetGlobal { name: Const::Text(name), .. } => Some(name), _ => None }
}

/// A read of a constant: where it goes, and the instruction that reads the global.
struct Constant { dst: Reg, global: usize, value: Const }

/// The lookups of a call: the instructions that read the global and its field, or one that does both.
#[derive(Clone, Copy)]
struct Lookup { id: Intrinsic, global: usize, field: usize }

/// Whether the operation runs no code of the program and changes nothing that others look up.
pub(super) fn still(op: &Op) -> bool {
    matches!(op, Op::Nop | Op::Reached | Op::Line { .. } | Op::Const { .. } | Op::Copy { .. } | Op::Clear { .. } | Op::NewCell { .. } | Op::GetCell { .. }
        | Op::SetCell { .. } | Op::GetCapture { .. } | Op::GetCapturedCell { .. } | Op::SetCapturedCell { .. } | Op::Closure { .. } | Op::IsKind { .. }
        | Op::IsClosure { .. } | Op::StepsPlainly { .. } | Op::RunsBound { .. } | Op::CaptureOf { .. } | Op::RunsNative { .. } | Op::Intact { .. } | Op::Jump { .. } | Op::BranchNil { .. }
        | Op::Compare { op: Compare::Strict | Compare::Same, .. } | Op::BranchCompare { op: Compare::Strict | Compare::Same, .. })
}

/// Ask once whether the library is as declared for the calls of a stretch, and do without their lookups then.
fn intact(m: &mut Module, names: &Names, declared: &mut Declared, id: FuncId) {
    let f = &m.functions[id];
    let (once, inside, ways, ends) = (m.init.contains(&id), looped(f), Ways::of(f), Ends::of(f));
    let often: Vec<usize> = (0..f.code.len()).filter(|&pc| (!once || inside[pc]) && !m.rules_at(f, pc).has(Rules::FIELD_ROLES)).collect();
    let calls: BTreeMap<usize, Lookup> = often.iter()
        .filter_map(|&pc| Some((pc, names.looked_up(f, &ways, &ends, pc).filter(|l| declared.names(f, l.global, l.field).is_some())?))).collect();
    let constants: BTreeMap<usize, Constant> = often.iter().filter_map(|&pc| Some((pc, declared.constant(f, &ways, &ends, pc)?))).collect();
    if calls.is_empty() && constants.is_empty() { return; }
    let held = calls.values().map(|l| (l.global, l.field, Const::Native(l.id))).chain(constants.iter().map(|(&pc, c)| (c.global, pc, c.value.clone())));
    let relied: Vec<_> = held.filter_map(|(space, field, value)| {
        let (space, name) = declared.names(f, space, field)?;
        Some(((space.to_vec(), name.to_vec()), value))
    }).collect();
    declared.relied.extend(relied);
    // One lookup has nobody to share its answer with.
    let types = (calls.len() + constants.len() > 1).then(|| infer::function(m, id));
    let quiet = |pc: usize, id: Intrinsic| match (&types, &f.code[pc].op) {
        (Some(types), Op::Call { args, .. }) => opt::pure(&Op::Library { dst: 0, id, args: args.regs.clone() }, m.rules_at(f, pc), types, pc),
        _ => false,
    };
    let entered = entered(f);
    let fields: BTreeMap<usize, usize> = calls.iter().map(|(&pc, l)| (l.field, pc)).collect();
    let mut globals: BTreeMap<usize, Op> = calls.values().filter(|l| l.global != l.field).map(|l| l.global).chain(constants.values().map(|c| c.global)).map(|at| (at, Op::Nop)).collect();
    // The register with the answer for each call and each constant, and the lookups that ask.
    let (mut answers, mut asks, mut free) = (BTreeMap::new(), BTreeMap::new(), f.regs);
    let mut last: Option<Reg> = None;
    for pc in 0..f.code.len() {
        if entered.contains(&pc) { last = None; }
        if let Some(call) = fields.get(&pc).or(constants.contains_key(&pc).then_some(&pc)) {
            let answer = last.unwrap_or_else(|| {
                asks.insert(pc, free);
                free += 1;
                free - 1
            });
            answers.insert(*call, answer);
            last = Some(answer);
            continue;
        }
        // Where the answer is no, it stays one that is right.
        let same = match calls.get(&pc) { Some(l) => quiet(pc, l.id), None => still(&f.code[pc].op) || globals.contains_key(&pc) };
        if !same || f.code[pc].op.ends() { last = None; }
    }
    let rules: BTreeMap<usize, Rules> = calls.keys().map(|&pc| (pc, m.rules_at(f, pc))).collect();
    let f = &mut m.functions[id];
    let unused = free;
    f.regs = free + 1;
    replace_with(f, |pc, op, out| {
        if let Some(moved) = globals.get_mut(&pc) {
            // It goes to the read of its field.
            *moved = op;
            out.push(Op::Nop);
            return vec![];
        }
        if let Some(call) = fields.get(&pc) {
            let (test, over) = (answers[call], calls[call].global);
            let mut s = Sequence::default();
            let known = s.label();
            if asks.contains_key(&pc) { s.op(Op::Intact { dst: test, steps: false }); }
            s.branch(Op::Branch { test, when: true, to: 0 }, known);
            if let Some(moved) = globals.remove(&over) { s.op(moved); }
            s.op(op);
            s.bind(known);
            return s.finish(out);
        }
        if let Some(c) = constants.get(&pc) {
            let mut s = Sequence::default();
            let (known, over) = (s.label(), s.label());
            if asks.contains_key(&pc) { s.op(Op::Intact { dst: answers[&pc], steps: false }); }
            s.branch(Op::Branch { test: answers[&pc], when: true, to: 0 }, known);
            if let Some(moved) = globals.remove(&c.global) { s.op(moved); }
            s.op(op);
            s.jump(over);
            s.bind(known);
            s.op(Op::Const { dst: c.dst, value: c.value.clone() });
            s.bind(over);
            return s.finish(out);
        }
        if let Some(l) = calls.get(&pc) { return either(None, answers[&pc], unused, l.id, rules[&pc], op).finish(out); }
        out.push(op);
        vec![]
    });
}

/// `kept`: the output knows whether the library is as declared, and answers [`Op::Intact`].
pub(crate) fn module(m: &mut Module, kept: bool) {
    let globals = std::mem::take(&mut m.library.globals);
    let names = Names::of(&globals);
    let mut declared = Declared::of(m, &globals);
    if !names.members.is_empty() || !names.calls.is_empty() || !declared.constants.is_empty() {
        for id in 0..m.functions.len() {
            let f = &m.functions[id];
            if f.traits.elsewhere || f.code.len() > MOST_CODE || f.regs > MOST_REGS { continue; }
            if kept { intact(m, &names, &mut declared, id); }
            let f = &m.functions[id];
            // Code that runs once gains nothing.
            let (once, inside, ways) = (m.init.contains(&id), looped(f), Ways::of(f));
            let found: BTreeMap<usize, (Intrinsic, Rules)> = (0..f.code.len()).filter(|&pc| !once || inside[pc]).filter_map(|pc| {
                let rules = m.rules_at(f, pc);
                // Elsewhere a lookup decides what a function gets.
                if rules.has(Rules::FIELD_ROLES) { return None; }
                Some((pc, (names.called(f, &ways, pc)?, rules)))
            }).collect();
            if found.is_empty() { continue; }
            let f = &mut m.functions[id];
            let free = f.regs;
            f.regs += 2;
            replace_with(f, |pc, op, out| match found.get(&pc) {
                Some(&(id, rules)) => write(free, id, rules, op).finish(out),
                None => {
                    out.push(op);
                    vec![]
                }
            });
        }
    }
    let relied = std::mem::take(&mut declared.relied);
    m.relied = relied.into_iter().filter_map(|((space, name), value)| {
        Some((String::from_utf8(space).ok()?, String::from_utf8(name).ok()?, value))
    }).collect();
    drop((names, declared));
    m.library.globals = globals;
}

/// The call `op` with the operation before it. Two registers from `free` are.
fn write(free: Reg, id: Intrinsic, rules: Rules, op: Op) -> Sequence {
    let Op::Call { callee, .. } = op else { unreachable!("another operation than was found") };
    either(Some(Op::RunsNative { dst: free, callee, id, on: None }), free, free + 1, id, rules, op)
}

/// The library function `id` in place of the call `op` when `test` holds, which `ask` finds out unless it is known.
fn either(ask: Option<Op>, test: Reg, unused: Reg, id: Intrinsic, rules: Rules, op: Op) -> Sequence {
    let mut s = Sequence::default();
    let Op::Call { args, results: Results::To { first, count }, .. } = &op else { unreachable!("another operation than was found") };
    let (usual, over) = (s.label(), s.label());
    if let Some(ask) = ask { s.op(ask); }
    s.branch(Op::Branch { test, when: false, to: 0 }, usual);
    s.op(operation(if *count == 0 { unused } else { *first }, id, args.regs.clone(), rules, &|_| Type::Any));
    s.jump(over);
    s.bind(usual);
    s.op(op.clone());
    s.bind(over);
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{Args, Builder};

    fn changed(inside: bool, code: impl FnOnce(&mut Builder)) -> Vec<Op> { changed_with(false, inside, code) }

    fn changed_with(kept: bool, inside: bool, code: impl FnOnce(&mut Builder)) -> Vec<Op> { relies(kept, inside, code).0 }

    fn relies(kept: bool, inside: bool, code: impl FnOnce(&mut Builder)) -> (Vec<Op>, Vec<(String, String, Const)>) {
        let mut b = Builder::new("f", 1);
        code(&mut b);
        let mut m = Module { rules: Rules::DOUBLE_NUMBERS, functions: vec![b.finish().unwrap()], init: if inside { vec![] } else { vec![0] }, ..Module::default() };
        let native = |name: &str, id| (name.to_string(), Global::Value(Const::Native(id)));
        m.library.globals = vec![
            ("math".into(), Global::Library(vec![native("floor", Intrinsic::Floor), native("same", Intrinsic::Floor), ("ROOT".into(), Global::Value(Const::Num(1.5)))])),
            ("number".into(), Global::Callable {
                call: Intrinsic::NumberOf, construct: None,
                fields: vec![native("whole", Intrinsic::IsInteger), native("same", Intrinsic::Ceil), native("sorted", Intrinsic::ListSorted)],
            }),
        ];
        m.library.hooks = vec![(Hook::Call, "run".into())];
        module(&mut m, kept);
        crate::ir::verify::module(&m).unwrap_or_else(|why| panic!("{why}\n{m}"));
        assert_eq!(m.library.globals.len(), 2);
        assert!(kept || m.relied.is_empty());
        (m.functions.remove(0).code.into_iter().map(|i| i.op).collect(), m.relied)
    }

    #[test]
    fn a_constant_of_the_library_needs_no_lookups_either() {
        let root = |b: &mut Builder| {
            let (on, v) = (b.reg(), b.reg());
            b.get_global(on, "math");
            b.get_field(v, on, "ROOT");
            v
        };
        let (ops, relied) = relies(true, true, |b| {
            let v = root(b);
            let out = floor(b, v);
            root(b);
            b.ret([v, out]);
        });
        assert_eq!(count(&ops, |op| matches!(op, Op::Const { value: Const::Num(n), .. } if *n == 1.5)), 2, "{ops:?}");
        // The first read can give anything, which the function converts.
        assert_eq!(asked(&ops), 2);
        let member = |name: &str, value| ("math".to_string(), name.to_string(), value);
        assert_eq!(relied, vec![member("ROOT", Const::Num(1.5)), member("floor", Const::Native(Intrinsic::Floor))]);
        // Something else reads the namespace, or the member is no constant.
        assert_eq!(asked(&changed_with(true, true, |b| { let v = root(b); b.ret([v, v - 1]); })), 0);
        assert_eq!(asked(&changed_with(true, true, |b| { let on = b.reg(); b.get_global(on, "math"); b.get_field(on, on, "floor"); b.ret([on]); })), 0);
    }

    #[test]
    fn a_call_of_a_namespace_needs_no_lookup() {
        let with = |space: &'static str, change: &dyn Fn(&mut Builder)| relies(true, true, |b| {
            change(b);
            let (f, x, out) = (b.reg(), b.reg(), b.reg());
            b.get_global(f, space);
            b.emit(Op::Truth { dst: x, src: 0, negate: true });
            b.emit(Op::Call { callee: f, receiver: None, args: Args::one(x), results: Results::one(out) });
            b.ret([out]);
        });
        let (ops, relied) = with("number", &|_| {});
        assert_eq!(relied, vec![("number".to_string(), "run".to_string(), Const::Native(Intrinsic::NumberOf))]);
        let ask = ops.iter().position(|op| matches!(op, Op::Intact { .. })).unwrap();
        // The lookup stays where it was, and what comes after it happens in either way.
        assert!(matches!(ops[ask + 1..ask + 4], [Op::Branch { when: true, to, .. }, Op::GetGlobal { .. }, Op::Truth { .. }] if to == ask + 3), "{ops:?}");
        assert_eq!(count(&ops, |op| matches!(op, Op::Library { id: Intrinsic::NumberOf, .. } | Op::Call { .. })), 2);
        assert_eq!(asked(&with("math", &|_| {}).0), 0);
        assert_eq!(asked(&with("number", &|b| b.set_global("number", 0)).0), 0);
        // Something else has the function, too.
        assert_eq!(asked(&changed_with(true, true, |b| { let f = b.reg(); b.get_global(f, "number"); b.call(f + 1, f, [0]); b.ret([f]); })), 0);
    }

    #[test]
    fn an_argument_can_be_a_condition() {
        // `number(a && b)`, where `more` adds something behind the test of `a`.
        let with = |more: &dyn Fn(&mut Builder, super::super::Label)| asked(&changed_with(true, true, |b| {
            let (f, x, out) = (b.reg(), b.reg(), b.reg());
            let (join, end) = (b.label(), b.label());
            b.branch(0, true, end);
            b.get_global(f, "number");
            b.copy(x, 0);
            b.branch(x, false, join);
            more(b, end);
            b.emit(Op::Truth { dst: x, src: x, negate: true });
            b.bind(join);
            b.call(f, f, [x]);
            b.copy(out, f);
            b.bind(end);
            b.ret([out]);
        }));
        assert_eq!(with(&|_, _| {}), 1);
        // The way out does not get to the call.
        assert_eq!(with(&|b, end| b.jump(end)), 0);
        // Something else can have been looked up.
        assert_eq!(with(&|b, _| b.get_global(1, "math")), 0);
    }

    #[test]
    fn what_the_program_assigns_itself_is_not_relied_on() {
        let with = |change: &dyn Fn(&mut Builder)| relies(true, true, |b| { change(b); let out = floor(b, 0); b.ret([out]); });
        let store = |space: &'static str, name: &'static str| move |b: &mut Builder| { let t = b.reg(); b.get_global(t, space); b.set_field(t, name, 0); };
        let cases: [(&dyn Fn(&mut Builder), usize); 7] = [
            // The object can be that of the globals.
            (&|b: &mut Builder| b.set_field(0, "math", 0), 0), (&|b: &mut Builder| b.set_field(0, "floor", 0), 1),
            (&store("math", "other"), 1), (&store("number", "floor"), 1), (&store("math", "floor"), 0),
            (&|b: &mut Builder| b.set_global("math", 0), 0), (&|b: &mut Builder| b.set_global("other", 0), 1),
        ];
        for (change, relied) in cases {
            let (ops, found) = with(change);
            assert_eq!((asked(&ops), found.len()), (relied, relied), "{ops:?}");
            // The call tests what it finds then.
            assert_eq!(count(&ops, |op| matches!(op, Op::RunsNative { .. })), 1 - relied);
        }
    }

    fn call(b: &mut Builder, space: Option<&str>, name: &str) {
        let (on, f, out) = (b.reg(), b.reg(), b.reg());
        match space { Some(space) => b.get_global(on, space), None => b.copy(on, 0) }
        b.emit(Op::GetField { dst: f, on, name: Const::text(name), called: true });
        b.emit(Op::Call { callee: f, receiver: Some(on), args: Args::one(0), results: Results::one(out) });
        b.ret([out]);
    }

    fn runs(ops: &[Op]) -> Option<Intrinsic> {
        let at = ops.iter().position(|op| matches!(op, Op::RunsNative { on: None, .. }))?;
        let Op::RunsNative { id, .. } = ops[at] else { return None };
        // Anything else that was found is still called.
        assert!(matches!(ops[at + 1], Op::Branch { when: false, .. }) && ops.iter().any(|op| matches!(op, Op::Call { .. })));
        assert!(ops.iter().any(|op| matches!(op, Op::Library { id: run, args, .. } if *run == id && args == &[0])), "{ops:?}");
        Some(id)
    }

    #[test]
    fn a_call_that_is_written_like_a_library_function_tests_for_it() {
        assert_eq!(runs(&changed(true, |b| call(b, Some("number"), "whole"))), Some(Intrinsic::IsInteger));
        assert_eq!(runs(&changed(true, |b| call(b, Some("number"), "same"))), Some(Intrinsic::Ceil));
        assert_eq!(runs(&changed(true, |b| call(b, Some("math"), "same"))), Some(Intrinsic::Floor));
        // From a variable the name alone has to tell.
        assert_eq!(runs(&changed(true, |b| call(b, None, "whole"))), Some(Intrinsic::IsInteger));
        assert_eq!(runs(&changed(true, |b| call(b, None, "same"))), None);
    }

    #[test]
    fn other_names_functions_that_need_a_call_and_code_that_runs_once_keep_their_calls() {
        assert_eq!(runs(&changed(true, |b| call(b, Some("math"), "whole"))), None);
        assert_eq!(runs(&changed(true, |b| call(b, Some("other"), "floor"))), None);
        assert_eq!(runs(&changed(true, |b| call(b, Some("number"), "sorted"))), None);
        assert_eq!(runs(&changed(false, |b| call(b, Some("number"), "whole"))), None);
    }

    /// `out = math.floor(arg)` with registers of its own.
    fn floor(b: &mut Builder, arg: Reg) -> Reg {
        let (on, f, out) = (b.reg(), b.reg(), b.reg());
        b.get_global(on, "math");
        b.emit(Op::GetField { dst: f, on, name: Const::text("floor"), called: true });
        b.emit(Op::Call { callee: f, receiver: Some(on), args: Args::one(arg), results: Results::one(out) });
        out
    }

    fn count(ops: &[Op], what: fn(&Op) -> bool) -> usize { ops.iter().filter(|op| what(op)).count() }
    fn asked(ops: &[Op]) -> usize { count(ops, |op| matches!(op, Op::Intact { .. })) }

    #[test]
    fn a_library_that_is_as_declared_needs_no_lookups() {
        let ops = changed_with(true, true, |b| { let out = floor(b, 0); b.ret([out]); });
        assert_eq!((asked(&ops), count(&ops, |op| matches!(op, Op::RunsNative { .. }))), (1, 0));
        let at = |what: fn(&Op) -> bool| ops.iter().position(what).unwrap();
        let ask = at(|op| matches!(op, Op::Intact { .. }));
        let Op::Branch { when: true, to, .. } = ops[ask + 1] else { panic!("{ops:?}") };
        // Both lookups are passed by, and come one after the other.
        let global = at(|op| matches!(op, Op::GetGlobal { .. }));
        assert!(ask < global && matches!(ops[global + 1], Op::GetField { .. }) && to == global + 2, "{ops:?}");
        // Then the same answer decides what is done. The call is still there.
        assert!(matches!((&ops[ask], &ops[to]), (Op::Intact { dst, steps: false }, Op::Branch { test, when: false, .. }) if dst == test), "{ops:?}");
        assert_eq!((count(&ops, |op| matches!(op, Op::Library { .. })), count(&ops, |op| matches!(op, Op::Call { .. }))), (1, 1));
    }

    #[test]
    fn an_answer_is_used_again_until_other_code_can_run() {
        let two = |between: &dyn Fn(&mut Builder), number: bool| asked(&changed_with(true, true, |b| {
            let x = b.reg();
            if number { b.constant(x, Const::Num(1.5)); } else { b.copy(x, 0); }
            let first = floor(b, x);
            between(b);
            floor(b, x);
            b.ret([first]);
        }));
        assert_eq!(two(&|_| {}, true), 1);
        assert_eq!(two(&|b| { let t = b.reg(); b.copy(t, 0); }, true), 1);
        // The first one converts what it gets, which can be an object with a function for that.
        assert_eq!(two(&|_| {}, false), 2);
        // Another member is replaced, a field is read that can have a function behind it, or another way leads here.
        assert_eq!(two(&|b| { let t = b.reg(); b.get_global(t, "math"); b.set_field(t, "other", 0); }, true), 2);
        assert_eq!(two(&|b| { let t = b.reg(); b.get_field(t, 0, "x"); }, true), 2);
        assert_eq!(two(&|b| { let on = b.label(); b.branch(0, true, on); b.bind(on); }, true), 2);
    }

    #[test]
    fn another_way_out_keeps_what_was_looked_up() {
        // The way out calls what was found, or reads the namespace, or needs neither.
        let with = |constant: bool, needs: Option<Reg>| changed_with(true, true, |b| {
            let (on, found, out) = (b.reg(), b.reg(), b.reg());
            let other = b.label();
            b.get_global(on, "math");
            if constant { b.branch_nil(0, true, other); }
            b.emit(Op::GetField { dst: found, on, name: Const::text(if constant { "ROOT" } else { "floor" }), called: !constant });
            if !constant {
                b.branch(0, true, other);
                b.emit(Op::Call { callee: found, receiver: Some(on), args: Args::one(0), results: Results::one(out) });
            }
            b.ret([if constant { found } else { out }]);
            b.bind(other);
            b.ret([needs.map_or(0, |r| on + r)]);
        });
        for (constant, needs, asks) in [(false, None, 1), (false, Some(0), 0), (false, Some(1), 0), (true, None, 1), (true, Some(0), 0)] {
            let ops = with(constant, needs);
            assert_eq!(asked(&ops), asks, "{constant} {needs:?} {ops:?}");
        }
    }

    #[test]
    fn every_turn_of_a_loop_asks_again() {
        let ops = changed_with(true, false, |b| {
            let x = b.reg();
            b.constant(x, Const::Num(1.5));
            let head = b.here();
            floor(b, x);
            let t = b.reg();
            b.get_global(t, "math");
            b.set_field(t, "other", 0);
            b.jump(head);
        });
        let ask = ops.iter().position(|op| matches!(op, Op::Intact { .. })).unwrap();
        assert!(ops.iter().any(|op| matches!(op, Op::Jump { to } if *to <= ask)), "{ops:?}");
    }

    #[test]
    fn lookups_that_something_else_reads_stay() {
        for kept in [0, 1] {
            let ops = changed_with(true, true, |b| {
                let out = floor(b, 0);
                // The namespace, or the function.
                b.set_global("log", out - 2 + kept);
                b.ret([out]);
            });
            assert_eq!(asked(&ops), 0, "{ops:?}");
            assert_eq!(count(&ops, |op| matches!(op, Op::RunsNative { .. })), 1);
        }
    }
}
