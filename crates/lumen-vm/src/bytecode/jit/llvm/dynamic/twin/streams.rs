//! Hoist closure checks and cell reads out of a dense list or typed-view scan.
//! A callback has to pass the same analysis as a standalone numeric call.
//! Only effect-free, acyclic call graphs are eligible, so any
//! failed guard can repeat the original call from the beginning.
use super::*;
use ir::Reg;

mod pipeline;

#[derive(Clone, Debug)]
pub(in super::super) struct Callback {
    pub reg: u32,
    pub unit: u32,
    pub id: u32,
    pub arity: usize,
    pub item: Kind,
    pub captures: Vec<Input>,
    pub children: Vec<ChildGuard>,
    pub library: Vec<LibraryGuard>,
    pub result: Kind,
}

#[derive(Clone, Debug)]
pub(in super::super) enum Operation {
    Method(Intrinsic),
    /// The generator is never shared, and is consumed by a single fold.
    Produce { unit: u32, seed: f64, op: Bin },
    Consume { unit: u32 },
}

#[derive(Clone, Debug)]
pub(in super::super) struct Stream {
    pub on: u32,
    pub op: Operation,
    /// Numeric results replace the current element. Boolean results
    /// retain it when they equal the desired polarity.
    pub steps: Vec<(Callback, bool)>,
}

struct Request {
    reg: u32,
    key: Key,
    result: Kind,
    keep: bool,
}

pub(super) struct Candidate {
    on: u32,
    op: Operation,
    steps: Vec<Request>,
    consumer: Option<(usize, u32)>,
}

fn function(regs: &Regs, reg: Reg) -> Option<u32> {
    match *regs.get(&(reg as u32))? {
        Kind::Func(u) | Kind::Method(u) => Some(u),
        _ => None,
    }
}

fn ordinary(f: &Unit) -> bool {
    let t = f.traits;
    !t.asynchronous && !t.promise && !t.primed && !t.collects_named && !t.marks_missing
        && !t.defaults_captured && !t.named_defaults_captured && f.only_named == 0 && f.frame_handler.is_none()
}

fn callback(
    a: &Analysis<'_>, regs: &Regs, reg: Reg, arity: usize, result: Kind, keep: bool, method: bool,
) -> Option<Request> {
    let unit = function(regs, reg)?;
    let f = a.unit(unit);
    if !ordinary(f) || f.traits.generator || f.traits.method || f.params != arity { return None; }
    // A producer can be paired with a replaced consumer. Keep that
    // path a leaf. A method can use a checked, finite child graph.
    if f.code.iter().enumerate().any(|(pc, i)| i.op.target().is_some_and(|to| to <= pc)
        || matches!(i.op, Op::Enter { .. } | Op::Closure { .. })
        || !method && matches!(i.op, Op::Call { .. } | Op::GetGlobal { .. })) {
        return None;
    }
    let named = method && arity == 1 && a.named_read(a.ir.function_rules(f))
        && inputs::indexed_by(f, 0);
    let item = if named { Kind::KeyWord } else { Kind::Num };
    let key = Key { unit, project: f.captures != 0 || !a.statics[unit as usize].is_empty(), args: vec![Some(item); arity] };
    Some(Request { reg: reg as u32, key, result, keep })
}

/// A hint from the language library, never the proof. The emitted guard
/// checks the full native method word and the actual receiver.
fn method(m: &ir::Module, f: &Unit, pc: usize, mut reg: Reg) -> Option<Intrinsic> {
    for i in f.code[..pc].iter().rev() {
        let mut writes = false;
        i.op.visit(&mut |r, w| writes |= w && r == reg);
        if !writes { continue; }
        match &i.op {
            Op::Copy { src, .. } => reg = *src,
            Op::GetField { name: Const::Text(key), called: true, .. } => {
                let lists = m.rules_at(f, pc).has(Rules::LIVE_CALLBACK_ITEMS);
                return m.library.methods.iter().find(|(kind, name, _)|
                    (*kind == abi::ON_TYPED || lists && *kind == abi::ON_LIST) && name.as_bytes() == key.as_slice()
                ).map(|&(_, _, id)| id);
            }
            _ => break,
        }
    }
    None
}

fn discover(a: &Analysis<'_>, u: u32, pc: usize, flow: &Known, ends: &ir::live::Ends) -> Option<Candidate> {
    let f = a.unit(u);
    let Op::Call { callee, args, receiver, results } = &f.code[pc].op else { return None };
    let rules = a.ir.rules_at(f, pc);
    if args.open || args.regs.is_empty() || args.regs.len() > MAX_ARGS || *results != Results::one(*callee)
        || !rules.has(Rules::DOUBLE_NUMBERS) || rules.has(Rules::FIELD_ROLES)
        || !args.regs.iter().enumerate().all(|(i, &arg)| arg == callee + 1 + i) { return None; }
    let regs = flow.states.get(&pc)?;
    if let Some(unit) = function(regs, *callee).filter(|&unit| a.unit(unit).traits.generator) {
        if !a.packed { return None; }
        return pipeline::discover(a, u, pc, flow, ends, unit, args);
    }
    let on = (*receiver)?;
    if on + 1 != *callee { return None; }
    let id = method(a.ir, f, pc, *callee)?;
    let (arity, result) = match id {
        Intrinsic::ListReduce | Intrinsic::ListReduceRight if args.regs.len() == 2 => (2, Kind::Num),
        Intrinsic::ListSome | Intrinsic::ListEvery | Intrinsic::ListFind | Intrinsic::ListFindLast
            if args.regs.len() == 1 => (1, Kind::Bool),
        _ => return None,
    };
    let step = callback(a, regs, args.regs[0], arity, result, true, true)?;
    // List callbacks also receive the index and collection. This scan
    // passes just its fixed prefix, so leave a variadic callback to
    // the library. Generator pipelines use their own exact call arity.
    if a.unit(step.key.unit).traits.variadic { return None; }
    Some(Candidate { on: on as u32, op: Operation::Method(id), steps: vec![step], consumer: None })
}

pub(super) fn candidates(a: &mut Analysis<'_>, u: u32, flow: &Known, ends: &ir::live::Ends) -> Vec<(usize, Candidate)> {
    let mut list = Vec::new();
    for &pc in flow.states.keys() {
        let Some(site) = discover(a, u, pc, flow, ends) else { continue };
        for step in &site.steps { a.demand(&step.key); }
        list.push((pc, site));
    }
    list
}

/// Never speculate through recursion or an unbounded loop. A failed
/// later guard must always be able to retry the original library call.
fn finite(
    m: &ir::Module, twins: &[(Key, Outcome)], checks: &[Dependencies], root: usize,
) -> bool {
    let (mut done, mut active) = (BTreeSet::new(), BTreeSet::new());
    let mut stack = vec![(root, false)];
    while let Some((n, leaving)) = stack.pop() {
        if leaving {
            active.remove(&n);
            done.insert(n);
            continue;
        }
        if done.contains(&n) { continue; }
        if !active.insert(n) || checks[n].staged.is_some() || checks[n].logs_stores { return false; }
        let f = &m.functions[twins[n].0.unit as usize];
        if f.code.iter().enumerate().any(|(pc, i)| i.op.target().is_some_and(|to| to <= pc)) {
            return false;
        }
        stack.push((n, true));
        stack.extend(checks[n].callees.iter().map(|&c| (c, false)));
    }
    true
}

pub(super) fn resolve(
    build: &mut Build<'_>, candidates: Vec<(usize, Candidate)>, index: &BTreeMap<Key, usize>,
    twins: &[(Key, Outcome)], checks: &[Dependencies], values: &[BTreeSet<u32>],
) -> BTreeMap<usize, Stream> {
    let mut resolve = |r: Request| {
        let n = *index.get(&r.key)?;
        if twins[n].1 != Outcome::Returns(r.result) || !finite(build.ir, twins, checks, n) { return None; }
        let captures = checks[n].inputs.iter().map(|read| match *read {
            inputs::Read::Capture { child, index, by_value, kind }
                if kind == Kind::Num || kind.borrowed() => Some(Input::Capture { child, index, by_value, kind }),
            _ => None,
        }).collect::<Option<Vec<_>>>()?;
        let (children, library) = guards(build, n, checks, values)?;
        Some((Callback {
            reg: r.reg, unit: r.key.unit, arity: r.key.args.len(), id: TWIN + n as u32, result: r.result,
            item: r.key.args.last().copied().flatten()?, captures, children, library,
        }, r.keep))
    };
    let mut sites = BTreeMap::new();
    for (pc, candidate) in candidates {
        let Some(steps) = candidate.steps.into_iter().map(&mut resolve).collect::<Option<Vec<_>>>() else { continue };
        if !matches!(candidate.op, Operation::Method(_))
            && steps.iter().any(|(cb, _)| !cb.children.is_empty() || !cb.library.is_empty()
                || cb.captures.iter().any(|c| c.kind().borrowed())) { continue; }
        if std::env::var_os("LUMEN_VM_JIT_LOG").is_some() {
            eprintln!("[llvm] callback scan {:?} at {pc} for {:?}", candidate.op,
                steps.iter().map(|s| s.0.unit).collect::<Vec<_>>());
        }
        if let Some((at, unit)) = candidate.consumer {
            sites.insert(at, Stream { on: 0, op: Operation::Consume { unit }, steps: Vec::new() });
        }
        sites.insert(pc, Stream { on: candidate.on, op: candidate.op, steps });
    }
    sites
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_finite_graph_can_repeat_a_scan_after_a_miss() {
        let mut f = ir::Builder::new("passthrough", 1);
        f.ret([0]);
        let mut m = ir::Module { functions: vec![f.finish().unwrap(); 4], ..Default::default() };
        let twins: Vec<_> = (0..4).map(|unit| (
            Key { unit, args: vec![Some(Kind::Num)], project: false }, Outcome::Returns(Kind::Num),
        )).collect();
        let mut checks: Vec<_> = (0..4).map(|_| Dependencies::default()).collect();
        checks[0].callees.extend([1, 2]);
        checks[1].callees.insert(3);
        checks[2].callees.insert(3);
        assert!(finite(&m, &twins, &checks, 0));
        checks[3].callees.insert(1);
        assert!(!finite(&m, &twins, &checks, 0));
        checks[3].callees.clear();
        m.functions[3].code[0].op = Op::Jump { to: 0 };
        assert!(!finite(&m, &twins, &checks, 0));
        checks[0].callees.clear();
        assert!(finite(&m, &twins, &checks, 0));
    }
}
