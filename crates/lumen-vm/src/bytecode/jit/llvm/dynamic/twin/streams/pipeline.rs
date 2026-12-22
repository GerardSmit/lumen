//! Prove the semantics of a single-pass generator immediately consumed
//! by a numeric fold. Follow normal control flow for exhaustion, a kept
//! element and a rejected element. At the backedge every live value must
//! be invariant except the consumer's one reduction variable.
use super::*;
use ir::{Args, Arith};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Symbol {
    Arg(usize),
    Nil,
    Number(u64),
    Seed(Reg, u64),
    Iterator,
    Has,
    Item(usize),
    Update(Reg, Arith),
}

#[derive(Default)]
struct Path {
    source: Option<usize>,
    /// Pipelines can filter once and apply any number of numeric maps.
    calls: Vec<usize>,
    filter: Option<usize>,
    yielded: bool,
    fold: Option<(Reg, Arith)>,
    returned: Option<Symbol>,
}

fn one(args: &Args) -> Option<Reg> {
    if args.open { return None; }
    match args.regs.as_slice() { [r] => Some(*r), _ => None }
}

fn trace(m: &ir::Module, f: &Unit, ends: &ir::live::Ends, more: bool, test: bool) -> Option<Path> {
    use Symbol::*;
    let offset = usize::from(f.traits.method);
    let mut regs = (offset..f.params).map(|r| (r, Arg(r - offset))).collect::<BTreeMap<_, _>>();
    let mut header = None;
    let mut invariant = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut path = Path::default();
    let mut current = 0;
    let mut pc = 0;
    loop {
        if header == Some(pc) {
            if !more { return None; }
            for (&r, &previous) in &invariant {
                if ends.free_at(pc, r) { continue; }
                let expected = match path.fold {
                    Some((acc, op)) if acc == r => Update(r, op),
                    _ => previous,
                };
                if regs.get(&r) != Some(&expected) { return None; }
            }
            return Some(path);
        }
        if !seen.insert(pc) { return None; }
        let rules = m.rules_at(f, pc);
        let mut next = pc + 1;
        match &f.code.get(pc)?.op {
            Op::Nop | Op::Line { .. } | Op::Reached | Op::Leave | Op::Enter { cleanup: true, .. } => {}
            Op::CheckSet { src, .. } if regs.contains_key(src) => {}
            Op::Jump { to } => next = *to,
            Op::Const { dst, value } => {
                let v = match value { Const::Nil => Nil, Const::Num(x) => Number(x.to_bits()), _ => return None };
                regs.insert(*dst, v);
            }
            Op::Clear { first, count } => {
                for r in *first..first + count { regs.insert(r, Nil); }
            }
            Op::Release { src } => { regs.insert(*src, Nil); }
            Op::Copy { dst, src } => { regs.insert(*dst, *regs.get(src)?); }
            Op::Iterate { dst, src, over } if path.source.is_none() => {
                if !rules.has(Rules::DOUBLE_NUMBERS) || !rules.item_values(*over as u32) { return None; }
                let Arg(source) = *regs.get(src)? else { return None };
                path.source = Some(source);
                regs.insert(*dst, Iterator);
            }
            Op::Next { dst, iterator, has } if header.is_none() && regs.get(iterator) == Some(&Iterator) => {
                header = Some(pc);
                for (&r, sym) in &mut regs {
                    if let Number(bits) = *sym { *sym = Seed(r, bits); }
                }
                invariant = regs.clone();
                if more { regs.insert(*dst, Item(0)); } else { regs.remove(dst); }
                regs.insert(*has, Has);
            }
            Op::Branch { test: cond, when, to } => {
                let take = match *regs.get(cond)? {
                    Has => more,
                    Item(index) if index == current && path.filter.is_none() && !path.yielded => {
                        path.filter = Some(index.checked_sub(1)?);
                        // Filter consumes its predicate result. Subsequent
                        // maps must still read the predicate's input.
                        current -= 1;
                        test
                    }
                    _ => return None,
                };
                if take == *when { next = *to; }
            }
            Op::Call { callee, args, results: Results::To { first, count: 1 }, .. }
                if f.traits.generator && more && !path.yielded && !rules.has(Rules::FIELD_ROLES) => {
                let Arg(which) = *regs.get(callee)? else { return None };
                if *regs.get(&one(args)?)? != Item(current) { return None; }
                path.calls.push(which);
                current = path.calls.len();
                regs.insert(*first, Item(current));
            }
            Op::Yield { values, results: Results::To { first, count } } if f.traits.generator && !path.yielded => {
                if *regs.get(&one(values)?)? != Item(current) { return None; }
                path.yielded = true;
                for r in *first..first + count { regs.remove(&r); }
            }
            Op::Binary { dst, op: op @ (Arith::Add | Arith::Sub | Arith::Mul), lhs, rhs: Operand::Reg(rhs), .. }
                if !f.traits.generator && path.fold.is_none() => {
                let Seed(acc, _) = *regs.get(lhs)? else { return None };
                if *regs.get(rhs)? != Item(0) { return None; }
                path.fold = Some((acc, *op));
                regs.insert(*dst, Update(acc, *op));
            }
            Op::Return { values } if !more && header.is_some() => {
                if !values.regs.is_empty() || values.open { path.returned = Some(*regs.get(&one(values)?)?); }
                return Some(path);
            }
            _ => return None,
        }
        pc = next;
    }
}

fn reduction(m: &ir::Module, f: &Unit) -> Option<(f64, Bin)> {
    if !ordinary(f) || f.traits.generator || f.params != 1 + usize::from(f.traits.method) { return None; }
    let ends = ir::live::Ends::of(f);
    let exit = trace(m, f, &ends, false, false)?;
    let Symbol::Seed(r, bits) = exit.returned? else { return None };
    let body = trace(m, f, &ends, true, false)?;
    let (acc, op) = body.fold?;
    if acc != r || body.source != Some(0) || body.filter.is_some() { return None; }
    let op = match op { Arith::Add => Bin::Fadd, Arith::Sub => Bin::Fsub, Arith::Mul => Bin::Fmul, _ => return None };
    Some((f64::from_bits(bits), op))
}

/// A fresh generator must be the sole argument of the consuming call.
/// Nothing can observe it, change a captured value, or enter from another
/// edge between the two sites. The real generator stays intact on a miss.
fn consumer(a: &Analysis<'_>, u: u32, at: usize, flow: &Known, ends: &ir::live::Ends) -> Option<(usize, u32)> {
    let f = a.unit(u);
    let Op::Call { callee, .. } = f.code[at].op else { return None };
    let mut aliases = BTreeSet::from([callee]);
    for pc in at + 1..f.code.len() {
        match &f.code[pc].op {
            Op::Nop | Op::Line { .. } => {}
            Op::Release { src } => { aliases.remove(src); }
            Op::Const { dst, value: Const::Nil } => { aliases.remove(dst); }
            Op::Clear { first, count } => {
                for r in *first..first + count { aliases.remove(&r); }
            }
            Op::Copy { dst, src } => {
                if aliases.contains(src) { aliases.insert(*dst); } else { aliases.remove(dst); }
            }
            Op::Call { callee, args, receiver, results } if aliases.contains(&one(args)?) => {
                if aliases.contains(callee) || receiver.is_some_and(|r| aliases.contains(&r))
                    || *results != Results::one(*callee) || aliases.iter().any(|&r| !ends.ends(pc, r))
                    || a.ir.rules_at(f, pc).has(Rules::FIELD_ROLES) { return None; }
                let unit = function(flow.states.get(&pc)?, *callee)?;
                if a.unit(unit).traits.method && receiver.is_none() { return None; }
                let inside = |to| at < to && to <= pc;
                if f.frame_handler.is_some() || f.code.iter().any(|i| i.op.target().is_some_and(inside)
                    || matches!(i.op, Op::Enter { handler, .. } if inside(handler))) { return None; }
                if a.flows[u as usize].nodes.iter().any(|&((state, index), _)| (at..=pc).contains(&index)
                    && !a.flows[u as usize].handlers(state).is_empty()) { return None; }
                return Some((pc, unit));
            }
            _ => return None,
        }
    }
    None
}

pub(super) fn discover(
    a: &Analysis<'_>, u: u32, pc: usize, flow: &Known, ends: &ir::live::Ends, unit: u32, args: &Args,
) -> Option<Candidate> {
    let f = a.unit(unit);
    if !ordinary(f) || f.params != args.regs.len() + usize::from(f.traits.method)
        || (f.traits.method && matches!(a.unit(u).code[pc].op, Op::Call { receiver: None, .. })) { return None; }
    let consumer = consumer(a, u, pc, flow, ends)?;
    let (seed, op) = reduction(a.ir, a.unit(consumer.1))?;
    let ends = ir::live::Ends::of(f);
    let exit = trace(a.ir, f, &ends, false, false)?;
    if !matches!(exit.returned, None | Some(Symbol::Nil)) { return None; }
    let yes = trace(a.ir, f, &ends, true, true)?;
    let (path, keep) = if let Some(filter) = yes.filter {
        let no = trace(a.ir, f, &ends, true, false)?;
        let (pass, skip, keep) = if yes.yielded { (yes, no, true) } else { (no, yes, false) };
        if skip.yielded || skip.filter != Some(filter) || skip.calls != pass.calls.get(..=filter)? { return None; }
        (pass, keep)
    } else { (yes, true) };
    if !path.yielded { return None; }
    let on = *args.regs.get(path.source?)? as u32;
    let mut steps = Vec::new();
    for (i, &parameter) in path.calls.iter().enumerate() {
        let result = if path.filter == Some(i) { Kind::Bool } else { Kind::Num };
        steps.push(callback(a, &flow.states[&pc], *args.regs.get(parameter)?, 1, result, keep, false)?);
    }
    Some(Candidate { on, op: Operation::Produce { unit, seed, op }, steps, consumer: Some(consumer) })
}

#[cfg(test)]
mod tests {
    use ir::Over;
    use super::*;

    fn module(f: Unit) -> ir::Module {
        ir::Module { functions: vec![f], init: vec![0], rules: Rules::DOUBLE_NUMBERS, ..Default::default() }
    }

    #[test]
    fn loop_proofs_follow_the_value_and_reject_extra_effects() {
        let mut b = ir::Builder::new("debit", 1);
        let (acc, it, flag, value, tmp) = (b.reg(), b.reg(), b.reg(), b.reg(), b.reg());
        b.constant(acc, Const::Num(13.5));
        b.emit(Op::Iterate { dst: it, src: 0, over: Over::Values });
        let (head, end) = (b.here(), b.label());
        b.emit(Op::Next { dst: value, iterator: it, has: flag });
        b.branch(flag, false, end);
        b.binary(tmp, Arith::Sub, acc, value);
        b.copy(acc, tmp);
        b.jump(head);
        b.bind(end);
        b.ret([acc]);
        let mut m = module(b.finish().unwrap());
        assert_eq!(reduction(&m, &m.functions[0]), Some((13.5, Bin::Fsub)));
        let copy = m.functions[0].code.iter().position(|i| matches!(i.op, Op::Copy { .. })).unwrap();
        m.functions[0].code[copy].op = Op::Copy { dst: acc, src: value };
        assert!(reduction(&m, &m.functions[0]).is_none());
        m.functions[0].code[copy].op = Op::SetGlobal { name: Const::text("observable"), src: tmp };
        assert!(reduction(&m, &m.functions[0]).is_none());
    }

    #[test]
    fn generator_proof_distinguishes_filter_input_from_projected_output() {
        let mut b = ir::Builder::new("select", 3);
        b.function().traits.generator = true;
        let (it, value, flag, result) = (b.reg(), b.reg(), b.reg(), b.reg());
        b.emit(Op::Iterate { dst: it, src: 1, over: Over::Default });
        let (head, end) = (b.here(), b.label());
        b.emit(Op::Next { dst: value, iterator: it, has: flag });
        b.branch(flag, false, end);
        b.call(result, 2, [value]);
        b.branch(result, true, head);
        b.call(result, 0, [value]);
        b.emit(Op::Yield { values: Args::one(result), results: Results::NONE });
        b.jump(head);
        b.bind(end);
        b.ret(Args::none());
        let mut m = module(b.finish().unwrap());
        let check = |m: &ir::Module, test| {
            let f = &m.functions[0];
            trace(m, f, &ir::live::Ends::of(f), true, test)
        };
        let pass = check(&m, false).unwrap();
        assert_eq!((pass.source, pass.calls, pass.filter, pass.yielded), (Some(1), vec![2, 0], Some(0), true));
        assert!(!check(&m, true).unwrap().yielded);
        let output = m.functions[0].code.iter_mut().find(|i| matches!(i.op, Op::Yield { .. })).unwrap();
        output.op = Op::Yield { values: Args::one(value), results: Results::NONE };
        assert!(check(&m, false).is_none());
    }
}
