//! Calls and functions agree on the arguments, so that nothing has to be made for those that are missing or
//! left over.
//!
//! - A call that is known to run one function and gives fewer arguments than it has parameters passes the
//!   constant defaults, or nil, itself.
//! - A list of the arguments after the parameters is not made where the function only reads its length and
//!   elements at known positions.
use super::live::Ends;
use super::{fit, infer, opt, Compare, Const, Function, Inst, Intrinsic, Module, Op, Reg, Results, Rules};
use crate::aot_abi::{dynamic as abi, ZERO_BASED};
use std::collections::BTreeSet;

/// Arguments that a call gets at most.
const MOST_MISSING: usize = 8;
/// The last position of a list that is read without it.
const LAST_ITEM: i64 = 7;
/// Instructions looked at for the constant in a register.
const MOST_BEFORE: usize = 8;

pub(super) fn module(m: &mut Module) {
    complete(m);
    let lengths: Vec<Vec<u8>> = m.library.properties.iter()
        .filter(|(kind, _, id)| *kind == abi::ON_LIST && *id == Intrinsic::Length)
        .map(|(_, name, _)| name.as_bytes().to_vec()).collect();
    let base = m.rules;
    for f in &mut m.functions { rest(f, &lengths, base); }
}

/// Whether a call can give the function nil and its defaults for missing arguments without a difference
/// that the function can see.
fn completes(f: &Function) -> bool {
    let t = &f.traits;
    f.defaults.iter().any(Option::is_some) && f.only_named == 0
        && !(t.marks_missing || t.collects_named || t.defaults_captured || t.named_defaults_captured || t.elsewhere)
        && !f.code.iter().any(|i| matches!(i.op, Op::ArgCount { .. }))
}

fn complete(m: &mut Module) {
    let takes: Vec<bool> = m.functions.iter().map(completes).collect();
    if !takes.contains(&true) { return; }
    let types = infer::module(m);
    for (id, types) in types.iter().enumerate() {
        let f = &m.functions[id];
        let mut missing: Vec<(usize, Vec<Const>)> = vec![];
        for (pc, i) in f.code.iter().enumerate() {
            let Op::Call { receiver, args, .. } = &i.op else { continue };
            let Some(callee) = types.callee(pc).filter(|&c| takes[c]) else { continue };
            let target = &m.functions[callee];
            let passes = target.traits.method;
            if args.open || passes && receiver.is_none() || m.rules_at(f, pc).has(Rules::CHECKED_ARITY) { continue; }
            let given = args.regs.len() + usize::from(passes);
            if given >= target.params || target.params - given > MOST_MISSING { continue; }
            let values: Vec<Const> = (given..target.params).map(|p| target.defaults.get(p).cloned().flatten().unwrap_or(Const::Nil)).collect();
            if values.iter().all(opt::known_const) { missing.push((pc, values)); }
        }
        if missing.is_empty() { continue; }
        let f = &mut m.functions[id];
        let free = f.regs;
        f.regs += missing.iter().map(|(_, values)| values.len()).max().unwrap_or(0);
        let mut missing = missing.into_iter().peekable();
        replace(f, |pc, op, out| {
            let mut op = op;
            if let Some((_, values)) = missing.next_if(|(at, _)| *at == pc) {
                if let Op::Call { args, .. } = &mut op { args.regs.extend(free..free + values.len()); }
                out.extend(values.into_iter().enumerate().map(|(i, value)| Op::Const { dst: free + i, value }));
            }
            out.push(op);
        });
    }
}

/// Write every operation as those that `each` gives. The target of a branch among them is where it goes, from
/// the first of these: `each` returns the branches with such targets, by their place among these.
fn replace_with(f: &mut Function, mut each: impl FnMut(usize, Op, &mut Vec<Op>) -> Vec<(usize, usize)>) {
    let mut places = Vec::with_capacity(f.code.len() + 1);
    let mut code: Vec<Inst> = Vec::with_capacity(f.code.len());
    let (mut ops, mut inner) = (vec![], vec![]);
    for (pc, Inst { op, at, rules }) in std::mem::take(&mut f.code).into_iter().enumerate() {
        let first = code.len();
        places.push(first);
        inner.extend(each(pc, op, &mut ops).into_iter().map(|(branch, to)| (first + branch, first + to)));
        code.extend(ops.drain(..).map(|op| Inst { op, at, rules }));
    }
    places.push(code.len());
    f.code = code;
    fit::moved(f, &places);
    for (branch, to) in inner { if let Some(target) = f.code[branch].op.target_mut() { *target = to; } }
}

fn replace(f: &mut Function, mut each: impl FnMut(usize, Op, &mut Vec<Op>)) {
    replace_with(f, |pc, op, out| {
        each(pc, op, out);
        vec![]
    });
}

/// The constant that `r` holds before `pc`, from the instructions that led there without a jump.
fn literal<'a>(f: &'a Function, entered: &BTreeSet<usize>, pc: usize, r: Reg) -> Option<&'a Const> {
    for at in (0..pc).rev().take(MOST_BEFORE) {
        if entered.contains(&(at + 1)) { return None; }
        let op = &f.code[at].op;
        if let Op::Const { dst, value } = op { if *dst == r { return Some(value); } }
        let mut written = op.ends();
        op.visit(&mut |w, writes| written |= writes && w == r);
        if written { return None; }
    }
    None
}

/// What a read of the list becomes.
#[derive(Clone, Copy)]
enum Read { Count, Item(usize) }

fn rest(f: &mut Function, lengths: &[Vec<u8>], base: Rules) {
    if !f.traits.variadic || f.traits.generator || f.traits.asynchronous { return; }
    let mut made = f.code.iter().enumerate().filter_map(|(pc, i)| match i.op {
        Op::RestList { dst, tuple } => Some((pc, dst, tuple)),
        _ => None,
    });
    let (Some((at, dst, tuple)), None) = (made.next(), made.next()) else { return };
    let ends = Ends::of(f);
    // The registers that the function knows the list by.
    let (list, last) = match f.code.get(at + 1).map(|i| &i.op) {
        Some(&Op::Copy { dst: to, src }) if src == dst && to != dst && ends.ends(at + 1, dst) => (vec![to], at + 1),
        Some(&Op::Copy { dst: to, src }) if src == dst && to != dst => (vec![dst, to], at + 1),
        _ => (vec![dst], at),
    };
    // Every read comes after the only write, and no debugger shows the list.
    if list.iter().any(|&r| !ends.free_at(0, r)) || f.locals.iter().any(|l| list.contains(&l.reg)) { return; }
    let mut entered: BTreeSet<usize> = f.frame_handler.iter().map(|h| h.at).collect();
    for i in &f.code {
        entered.extend(i.op.target());
        if let Op::Enter { handler, .. } = i.op { entered.insert(handler); }
    }
    if last != at && entered.contains(&last) { return; }
    let own = f.rules.unwrap_or(base);
    let mut reads = std::collections::BTreeMap::new();
    for (pc, i) in f.code.iter().enumerate() {
        let (mut read, mut written) = (false, false);
        i.op.visit(&mut |r, writes| if list.contains(&r) { if writes { written = true; } else { read = true; } });
        if written && pc != at && pc != last { return; }
        if !read || pc == last { continue; }
        let rules = i.rules.unwrap_or(own);
        let what = match &i.op {
            Op::Length { src, .. } if list.contains(src) => Read::Count,
            Op::GetField { on, name: Const::Text(name), called: false, .. } if list.contains(on) && !tuple && lengths.contains(name) => Read::Count,
            Op::GetIndex { on, key, .. } if list.contains(on) && !list.contains(key) && rules.index() == ZERO_BASED => {
                let position = match literal(f, &entered, pc, *key) {
                    Some(Const::Int(n)) => *n,
                    Some(Const::Int32(n)) => i64::from(*n),
                    Some(Const::Num(n)) if *n >= 0.0 && *n <= LAST_ITEM as f64 && n.fract() == 0.0 => *n as i64,
                    _ => return,
                };
                if !(0..=LAST_ITEM).contains(&position) { return; }
                Read::Item(position as usize)
            }
            _ => return,
        };
        reads.insert(pc, (what, rules));
    }
    let free = f.regs;
    let (count, limit, whole, items) = (free, free + 1, free + 2, free + 3);
    if let Some(most) = reads.values().filter_map(|r| match r.0 { Read::Item(k) => Some(k), Read::Count => None }).max() {
        f.regs = items + most + 1;
    }
    replace_with(f, |pc, op, out| {
        if pc == at || pc == last {
            out.push(Op::Nop);
            return vec![];
        }
        match (reads.get(&pc), op) {
            (Some((Read::Count, _)), Op::Length { dst, .. } | Op::GetField { dst, .. }) => out.push(Op::RestCount { dst }),
            (Some(&(Read::Item(k), rules)), Op::GetIndex { dst, key, .. }) => {
                let limits = if rules.has(Rules::DOUBLE_NUMBERS) { Const::Num(k as f64) } else { Const::Int(k as i64) };
                out.extend([
                    Op::RestCount { dst: count },
                    Op::Const { dst: limit, value: limits },
                    Op::BranchCompare { op: Compare::Gt, lhs: count, rhs: limit, when: false, to: 0 },
                    Op::Varargs { results: Results::To { first: items, count: k + 1 } },
                    Op::Copy { dst, src: items + k },
                    Op::Jump { to: 0 },
                    // What a list lacks can still be found elsewhere.
                    Op::RestList { dst: whole, tuple },
                    Op::GetIndex { dst, on: whole, key },
                ]);
                return vec![(2, 6), (5, 8)];
            }
            (_, op) => out.push(op),
        }
        vec![]
    });
}
