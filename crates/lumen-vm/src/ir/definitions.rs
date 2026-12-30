//! Puts functions of the library in place of their calls, where these are given a function that is known.
//!
//! A library function runs what it is given from native code, where no pass can see that call. A language can bring
//! functions of its own that do the same as those of its library ([`Library::definitions`]). A call of a declared name
//! gets a test whether that function is what it found ([`Op::RunsNative`]), and behind it the body of the definition,
//! in which later passes know the function as well as in any other loop. When the test fails, the call happens as it
//! was written.
use super::settled::{self, Settled};
use super::splice::{keeps, replace_with, Sequence, Straight};
use super::{inline, opt, prune, Const, FuncId, Function, Global, Intrinsic, Kinds, Library, Module, Op, Reg, Results, Rules};
use crate::aot_abi::dynamic as abi;
use std::collections::{BTreeMap, BTreeSet};

/// Functions of more instructions, and those with more registers, keep their calls.
const MOST_CODE: usize = 20_000;
const MOST_REGS: usize = 8_000;

pub(crate) fn module(m: &mut Module) -> Result<(), String> {
    let definitions: BTreeMap<u32, FuncId> = std::mem::take(&mut m.library.definitions).into_iter().map(|(id, f)| (id as u32, f)).collect();
    if definitions.is_empty() { return Ok(()); }
    let settled = settled::module(m);
    let called = definitions.values().map(|&g| (g, called(m, &settled, g, &mut BTreeSet::new()))).collect();
    let mut any = false;
    for id in 0..m.functions.len() {
        let f = &m.functions[id];
        if f.traits.elsewhere || f.code.len() > MOST_CODE || f.regs > MOST_REGS { continue; }
        let straight = Straight::of(f);
        let mut found: BTreeMap<usize, Site> = (0..f.code.len())
            .filter_map(|pc| Some((pc, site(m, &definitions, &called, &settled, &straight, id, pc)?))).collect();
        if found.is_empty() { continue; }
        any = true;
        let f = &mut m.functions[id];
        let (test, made) = (f.regs, f.regs + 1);
        f.regs += 2;
        replace_with(f, |pc, op, out| match found.remove(&pc) {
            Some(s) => s.write(test, made, op).finish(out),
            None => {
                out.push(op);
                vec![]
            }
        });
        // A failure leaves a function that does the same.
        let _ = opt::function(m, id, true);
    }
    if any { inline::in_place(m); }
    prune::module(m);
    super::verify::module(m).map_err(|why| format!("after running definitions in place: {why}"))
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

/// The arguments of definitions that they call, without the receiver.
type Called = BTreeMap<FuncId, BTreeSet<usize>>;

/// The arguments of `g` that it calls itself or by passing them on to a function that is known.
fn called(m: &Module, settled: &Settled, g: FuncId, seen: &mut BTreeSet<FuncId>) -> BTreeSet<usize> {
    let mut out = BTreeSet::new();
    if !seen.insert(g) { return out; }
    let f = &m.functions[g];
    let straight = Straight::of(f);
    let param = |pc: usize, r: Reg| Some(straight.back(f, pc, r)).filter(|(at, r)| at.is_none() && *r < f.params)
        .and_then(|(_, r)| r.checked_sub(usize::from(f.traits.method)));
    for (pc, i) in f.code.iter().enumerate() {
        let (Op::Call { callee, args, .. } | Op::TailCall { callee, args, .. }) = &i.op else { continue };
        out.extend(param(pc, *callee));
        let Some((h, ..)) = function(settled, &straight, g, f, pc, *callee) else { continue };
        for at in called(m, settled, h, seen) { out.extend(args.regs.get(at).and_then(|&r| param(pc, r))); }
    }
    out
}

/// A call that gets definitions.
struct Site {
    /// What it can run, and the definition of each.
    ways: Vec<(Intrinsic, FuncId)>,
    callee: Reg,
    /// What the method is looked up on.
    on: Option<Reg>,
    receiver: Reg,
    args: Vec<Reg>,
    /// Those of the arguments that hold a function only when their variable is set.
    unsure: Vec<Reg>,
    results: Results,
}

/// How a call passes the receiver of a definition.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Passes { Method, FirstArgument, Nothing }

/// What a call of `name` can run, as a method or as a member of a namespace.
fn named(library: &Library, name: &[u8], definitions: &BTreeMap<u32, FuncId>) -> (Vec<(Intrinsic, FuncId)>, Passes) {
    let mut ways: Vec<(Intrinsic, FuncId)> = vec![];
    for (kind, declared, id) in &library.methods {
        if !matches!(*kind, abi::ON_LIST | abi::ON_MAP | abi::ON_SET) || declared.as_bytes() != name || ways.iter().any(|w| w.0 == *id) { continue; }
        if let Some(&g) = definitions.get(&(*id as u32)) { ways.push((*id, g)); }
    }
    if !ways.is_empty() { return (ways, Passes::Method); }
    let member = definitions.iter().find(|&(&id, _)| Global::any_intrinsic(&library.globals, |n, found| found as u32 == id && n.as_bytes() == name));
    let Some((id, g)) = member.and_then(|(&id, &g)| Some((Intrinsic::from_id(id)?, g))) else { return (vec![], Passes::Nothing) };
    (vec![(id, g)], if library.methods.iter().any(|m| m.2 == id) { Passes::FirstArgument } else { Passes::Nothing })
}

fn site(m: &Module, definitions: &BTreeMap<u32, FuncId>, called: &Called, settled: &Settled, straight: &Straight, id: FuncId, pc: usize) -> Option<Site> {
    let f = &m.functions[id];
    let Op::Call { callee, receiver: Some(receiver), args, results: results @ Results::To { count: 0 | 1, .. } } = &f.code[pc].op else { return None };
    if args.open || args.regs.is_empty() || m.rules_at(f, pc).has(Rules::FIELD_ROLES) { return None; }
    let (at, _) = straight.origin(f, pc, *callee)?;
    let Op::GetField { name: Const::Text(name), called: true, .. } = &f.code[at].op else { return None };
    let (ways, passes) = named(&m.library, name, definitions);
    if ways.is_empty() { return None; }
    let (mut args, mut unsure, mut any) = (args.regs.clone(), vec![], false);
    let on = if passes == Passes::FirstArgument { args.remove(0) } else { *receiver };
    for (at, r) in args.iter_mut().enumerate() {
        let Some((g, holds, direct)) = function(settled, straight, id, f, pc, *r) else { continue };
        let t = &m.functions[g].traits;
        // What a call of these does is not in their code.
        any |= ways.iter().any(|(_, g)| called.get(g).is_some_and(|c| c.contains(&at))) && !(t.generator || t.asynchronous || t.promise || t.elsewhere);
        *r = holds;
        if !direct { unsure.push(holds); }
    }
    any.then_some(Site { ways, callee: *callee, on: (passes == Passes::Method).then_some(on), receiver: on, args, unsure, results: *results })
}

impl Site {
    fn write(&self, test: Reg, made: Reg, op: Op) -> Sequence {
        let known = self.unsure.iter().map(|&src| Op::IsKind { dst: test, src, kinds: Kinds::of(&[abi::ON_FUNCTION]), negate: false }).collect();
        let ways = self.ways.iter().map(|&(id, function)| Way {
            test: Op::RunsNative { dst: test, callee: self.callee, id, on: self.on }, function,
            receiver: Some(self.receiver), args: self.args.clone(), results: self.results,
        }).collect();
        instead(known, test, made, ways, op)
    }
}

/// A call of `function` in place of another one when `test` holds.
pub(super) struct Way {
    pub test: Op,
    pub function: FuncId,
    pub receiver: Option<Reg>,
    pub args: Vec<Reg>,
    pub results: Results,
}

/// The first of the ways whose test holds, or `op`, a call. That also happens when one of `needed` does not hold. All
/// tests go to `test`, and `made` gets the closures.
///
/// The calls of the ways come last, because they can write over the register of the callee, and others look back from
/// the call for where that came from.
pub(super) fn instead(needed: Vec<Op>, test: Reg, made: Reg, ways: Vec<Way>, op: Op) -> Sequence {
    let mut s = Sequence::default();
    let (call, done) = (s.label(), s.label());
    for op in needed {
        s.op(op);
        s.branch(Op::Branch { test, when: false, to: 0 }, call);
    }
    let mut runs = vec![];
    for way in ways {
        let run = s.label();
        s.op(way.test);
        s.branch(Op::Branch { test, when: true, to: 0 }, run);
        runs.push((run, way.function, way.receiver, way.args, way.results));
    }
    s.bind(call);
    s.op(op);
    s.jump(done);
    for (run, function, receiver, args, results) in runs {
        s.bind(run);
        s.op(Op::Closure { dst: made, function, captures: vec![] });
        s.op(Op::Call { callee: made, receiver, args: args.into(), results });
        s.jump(done);
    }
    s.bind(done);
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{Args, Builder, Capture};
    use Intrinsic as I;

    /// Calls `on.name(function 1, 5)`, where `change` can change that function and `hold` says how it is held.
    fn program(name: &str, change: fn(&mut Function), hold: fn(&mut Builder, Reg)) -> Module {
        let mut given = Builder::new("given", 1);
        given.ret([0]);
        change(given.function());
        let mut b = Builder::new("main", 0);
        let (on, callee, f, extra) = (b.reg(), b.reg(), b.reg(), b.reg());
        b.get_global(on, "input");
        hold(&mut b, f);
        b.constant(extra, Const::Int(5));
        b.emit(Op::GetField { dst: callee, on, name: Const::text(name), called: true });
        // The result goes where the callee was.
        b.emit(Op::Call { callee, receiver: Some(on), args: [f, extra].into(), results: Results::one(callee) });
        b.ret([callee]);
        let definition = |name: &str| {
            let mut b = Builder::new(name, 2);
            let (this, out) = (b.reg(), b.reg());
            b.function().traits.method = true;
            b.function().traits.in_place = true;
            // The receiver comes before the function.
            b.emit(Op::Length { dst: out, src: 0 });
            b.emit(Op::Call { callee: 1, receiver: None, args: Args::one(this), results: Results::one(out) });
            b.ret([out]);
            b.finish().unwrap()
        };
        let functions = vec![b.finish().unwrap(), given.finish().unwrap(), definition("each of a list"), definition("each of a map"), definition("from")];
        let mut m = Module { functions, init: vec![0], ..Module::default() };
        m.library.methods = vec![
            (abi::ON_LIST, "each".into(), I::ListForEach), (abi::ON_MAP, "each".into(), I::MapForEach), (abi::ON_SET, "each".into(), I::MapForEach),
            (abi::ON_LIST, "map".into(), I::ListMap),
        ];
        m.library.globals = vec![("list".into(), Global::Library(vec![("from".into(), Global::Value(Const::Native(I::ListFrom)))]))];
        m.library.definitions = vec![(I::ListForEach, 2), (I::MapForEach, 3), (I::ListFrom, 4)];
        m
    }

    fn closure(b: &mut Builder, dst: Reg) { b.emit(Op::Closure { dst, function: 1, captures: vec![] }); }

    /// The library functions that the first function asks for, with whether that is as a method.
    fn asked(m: &Module) -> Vec<(Intrinsic, bool)> {
        m.functions[0].code.iter().filter_map(|i| match i.op { Op::RunsNative { id, on, .. } => Some((id, on.is_some())), _ => None }).collect()
    }

    fn count(m: &Module, of: fn(&Op) -> bool) -> usize { m.functions[0].code.iter().filter(|i| of(&i.op)).count() }

    #[test]
    fn a_call_of_a_known_function_gets_the_body_of_each_definition() {
        let mut m = program("each", |_| {}, closure);
        module(&mut m).unwrap();
        // One definition stands for the methods of maps and of sets.
        assert_eq!(asked(&m), [(I::ListForEach, true), (I::MapForEach, true)], "{m}");
        assert_eq!(count(&m, |op| matches!(op, Op::Length { .. })), 2, "{m}");
        // The call itself comes before what writes over its callee.
        let (mut called, mut written) = (None, None);
        for (pc, i) in m.functions[0].code.iter().enumerate() {
            if let Op::Call { receiver: Some(_), callee, .. } = i.op { called = called.or(Some((pc, callee))); }
            if matches!(i.op, Op::Length { .. }) { written = written.or(Some(pc)); }
        }
        assert!(called.unwrap().0 < written.unwrap(), "{m}");
        assert!(m.library.definitions.is_empty() && m.functions.len() == 2, "{m}");
    }

    #[test]
    fn a_member_of_a_namespace_is_asked_for_by_itself() {
        let mut m = program("from", |_| {}, closure);
        module(&mut m).unwrap();
        assert_eq!(asked(&m), [(I::ListFrom, false)], "{m}");
    }

    #[test]
    fn a_method_that_is_a_member_of_a_namespace_takes_its_first_argument_for_the_receiver() {
        let mut m = program("every", |_| {}, closure);
        let Global::Library(members) = &mut m.library.globals[0].1 else { panic!("a namespace") };
        members.push(("every".into(), Global::Value(Const::Native(I::ListForEach))));
        let pc = m.functions[0].code.iter().position(|i| matches!(i.op, Op::Call { .. })).unwrap();
        let (f, extra) = (2, 3);
        let Op::Call { args, .. } = &mut m.functions[0].code[pc].op else { unreachable!() };
        *args = [extra, f].into();
        let definitions = m.library.definitions.iter().map(|&(id, g)| (id as u32, g)).collect();
        let called = BTreeMap::from([(2, BTreeSet::from([0]))]);
        let site = site(&m, &definitions, &called, &settled::module(&m), &Straight::of(&m.functions[0]), 0, pc).unwrap();
        assert_eq!((site.on, site.receiver, site.args.as_slice()), (None, extra, &[f][..]));
        assert_eq!(site.ways, [(I::ListForEach, 2)]);
    }

    #[test]
    fn calls_without_a_definition_or_a_known_function_stay() {
        type Case = (&'static str, fn(&mut Function), fn(&mut Builder, Reg));
        let cases: [Case; 5] = [
            ("map", |_| {}, closure), ("other", |_| {}, closure), ("each", |_| {}, |b, dst| b.get_global(dst, "unknown")),
            ("each", |f| f.traits.generator = true, closure), ("each", |f| f.traits.asynchronous = true, closure),
        ];
        for (at, (name, change, hold)) in cases.into_iter().enumerate() {
            let mut m = program(name, change, hold);
            let before = m.functions[0].code.len();
            module(&mut m).unwrap();
            assert_eq!((asked(&m), m.functions[0].code.len()), (vec![], before), "{at}: {m}");
        }
    }

    #[test]
    fn a_function_that_the_definition_does_not_call_changes_nothing() {
        let mut m = program("each", |_| {}, closure);
        let pc = m.functions[0].code.iter().position(|i| matches!(i.op, Op::Call { .. })).unwrap();
        let Op::Call { args, .. } = &mut m.functions[0].code[pc].op else { unreachable!() };
        args.regs.reverse();
        module(&mut m).unwrap();
        assert_eq!(asked(&m), [], "{m}");
    }

    #[test]
    fn a_variable_that_can_be_unset_is_tested_first() {
        let mut m = program("each", |_| {}, |b, dst| {
            let cell = b.reg();
            b.constant(dst, Const::Hole);
            b.emit(Op::NewCell { dst: cell, src: dst });
            b.emit(Op::Closure { dst, function: 1, captures: vec![] });
            b.emit(Op::SetCell { cell, src: dst });
            b.emit(Op::Closure { dst, function: 2, captures: vec![Capture::Reg(cell)] });
            b.set_global("kept", dst);
            b.emit(Op::GetCell { dst, cell, unset: false });
        });
        m.functions[2].captures = 1;
        module(&mut m).unwrap();
        let tested = m.functions[0].code.iter().position(|i| matches!(i.op, Op::IsKind { .. }));
        let asked = m.functions[0].code.iter().position(|i| matches!(i.op, Op::RunsNative { .. }));
        assert!(tested.is_some() && tested < asked, "{m}");
    }
}
