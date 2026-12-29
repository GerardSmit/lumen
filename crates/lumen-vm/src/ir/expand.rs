//! Operations that get some of their values out of lists ([`Op::CallList`], [`Op::ConstructList`], [`Op::NewList`],
//! [`Op::InitializeList`]).
use super::fit::moved;
use super::live::{entered, Ends};
use super::{Args, Function, Inst, Intrinsic, Op, Part, Reg};
#[cfg(feature = "aot-dynamic-lowering")]
use super::Results;
use crate::aot_abi::dynamic as abi;
use std::collections::{BTreeMap, BTreeSet};

#[cfg(feature = "aot-dynamic-lowering")]
pub(crate) mod in_place;

/// The most values that one operation puts into a list.
const RUN: usize = 16;

/// Write them for bytecode, where all the arguments of a call are in one list: the first [`Op::Expand`] of the call
/// starts it and the others add to it, each where the values are asked for. A call whose arguments cannot be put
/// together this way keeps its parts.
pub(super) fn in_lists(f: &mut Function) {
    if f.code.iter().any(|i| matches!(i.op, Op::Expand { .. } | Op::CallList { .. } | Op::ConstructList { .. } | Op::NewList { .. })) { joined(f, true); }
}

/// Write each [`Op::NewList`] whose parts are only made for it as one list that grows.
#[cfg(feature = "aot-dynamic-lowering")]
pub(crate) fn new_lists(m: &mut super::Module) {
    for f in &mut m.functions { if f.code.iter().any(|i| matches!(i.op, Op::NewList { .. })) { joined(f, false); } }
}

fn joined(f: &mut Function, calls: bool) {
    // What stands before an operation, or in the place of an `Expand`.
    let mut added: BTreeMap<usize, Vec<Op>> = BTreeMap::new();
    let mut lists: BTreeMap<usize, Reg> = BTreeMap::new();
    let (entered, mut ends) = (entered(f), None);
    let mut regs = f.regs;
    for pc in 0..f.code.len() {
        let (parts, call) = match &f.code[pc].op {
            Op::CallList { parts, .. } | Op::ConstructList { parts, .. } if calls => (parts, true),
            Op::NewList { parts, .. } => (parts, false),
            _ => continue,
        };
        match parts[..] {
            // The list that an `Expand` made for it alone is new enough.
            [Part::All(list)] if call || together(f, pc, parts, &entered).is_some() && ends.get_or_insert_with(|| Ends::of(f)).ends(pc, list) => { lists.insert(pc, list); }
            _ if parts.iter().all(|p| matches!(p, Part::One(_))) => {
                let mut ops = vec![];
                filled(&mut ops, regs, true, parts);
                lists.insert(pc, regs);
                added.insert(pc, ops);
                regs += 1;
            }
            _ => {
                let Some(places) = together(f, pc, parts, &entered) else { continue };
                let Op::Expand { dst: list, .. } = f.code[places[0]].op else { continue };
                // Another operation gets the same parts.
                let shared = |at: usize| {
                    let mut read = false;
                    f.code[at].op.visit(&mut |r, written| read |= !written && parts.contains(&Part::All(r)));
                    read
                };
                if !calls && (places[0] + 1..pc).any(shared) { continue; }
                let mut rest = &parts[..];
                for &at in &places {
                    let (ones, more) = rest.split_at(rest.iter().position(|p| matches!(p, Part::All(_))).unwrap_or(rest.len()));
                    rest = &more[1..];
                    let Op::Expand { src, .. } = f.code[at].op else { continue };
                    let mut ops = vec![];
                    filled(&mut ops, list, at == places[0], ones);
                    ops.push(Op::Extend { to: list, from: src });
                    added.insert(at, ops);
                }
                let mut ops = vec![];
                filled(&mut ops, list, false, rest);
                lists.insert(pc, list);
                added.insert(pc, ops);
            }
        }
    }
    f.regs = regs;
    let mut places = Vec::with_capacity(f.code.len() + 1);
    let mut code = Vec::with_capacity(f.code.len() + added.len());
    for (pc, Inst { op, at, rules }) in std::mem::take(&mut f.code).into_iter().enumerate() {
        places.push(code.len());
        let before = added.remove(&pc);
        let mut ops = before.clone().unwrap_or_default();
        match (op, lists.get(&pc)) {
            (Op::Expand { dst, src }, _) if calls || before.is_some() => if before.is_none() { ops.extend([Op::New { dst, kind: abi::LIST, items: vec![] }, Op::Extend { to: dst, from: src }]); },
            (Op::CallList { dst, callee, receiver: Some(receiver), names: None, .. }, Some(&list)) => ops.push(Op::library(dst, Intrinsic::ApplyWithReceiver, [callee, receiver, list])),
            (Op::CallList { dst, callee, receiver, names, .. }, Some(&list)) => ops.push(Op::CallList { dst, callee, receiver, parts: vec![Part::All(list)], names }),
            (Op::ConstructList { dst, class, .. }, Some(&list)) => ops.push(Op::library(dst, Intrinsic::ConstructList, [class, list])),
            (Op::NewList { dst, .. }, Some(&list)) => ops.push(Op::Copy { dst, src: list }),
            (op, _) => ops.push(op),
        }
        code.extend(ops.into_iter().map(|op| Inst { op, at, rules }));
    }
    places.push(code.len());
    f.code = code;
    moved(f, &places);
}

/// The parts of the arguments or values of `op`, where some of them can be in lists.
#[cfg(feature = "aot-dynamic-lowering")]
pub(crate) fn parts(op: &Op) -> Option<&[Part]> {
    match op {
        Op::CallList { parts, .. } | Op::ConstructList { parts, .. } | Op::NewList { parts, .. } | Op::InitializeList { parts, .. } => Some(parts),
        _ => None,
    }
}

/// `op` with the values in `taken` in the place of the elements of `list`. Where no list is left it is the ordinary
/// operation. None when these are more parts than it can have.
#[cfg(feature = "aot-dynamic-lowering")]
pub(crate) fn spread(op: &Op, list: Reg, taken: &[Reg]) -> Option<Op> {
    let mut all = Vec::with_capacity(taken.len());
    for &part in parts(op)? {
        if part == Part::All(list) { all.extend(taken.iter().map(|&r| Part::One(r))); } else { all.push(part); }
    }
    let ones: Option<Vec<Reg>> = all.iter().map(|p| if let Part::One(r) = *p { Some(r) } else { None }).collect();
    let named = matches!(op, Op::CallList { names: Some(_), .. });
    if (named || ones.is_none()) && all.len() > Part::MOST { return None; }
    Some(match (op.clone(), ones) {
        (Op::CallList { dst, callee, receiver, names: None, .. }, Some(args)) => Op::Call { callee, receiver, args: args.into(), results: Results::one(dst) },
        (Op::ConstructList { dst, class, .. }, Some(args)) => Op::Construct { dst, class, args },
        (Op::NewList { dst, .. }, Some(items)) => Op::New { dst, kind: abi::LIST, items },
        (Op::InitializeList { ran, class, member, object, target, .. }, Some(args)) => Op::Initialize { ran, class, member, object, target, args },
        (mut op, _) => {
            if let Op::CallList { parts, .. } | Op::ConstructList { parts, .. } | Op::NewList { parts, .. } | Op::InitializeList { parts, .. } = &mut op { *parts = all; }
            op
        }
    })
}

/// Put values into a list, which is a new one or gets them at its end.
fn filled(ops: &mut Vec<Op>, list: Reg, new: bool, ones: &[Part]) {
    let regs: Vec<Reg> = ones.iter().map(Part::reg).collect();
    let mut runs = regs.chunks(RUN);
    if new { ops.push(Op::New { dst: list, kind: abi::LIST, items: runs.next().unwrap_or_default().to_vec() }); }
    ops.extend(runs.map(|run| Op::Append { to: list, items: Args::from(run.to_vec()) }));
}

/// The operations that make the lists of the call at `pc`, in the order of its parts, when control passes each of
/// them once on every way to the call and the values between the lists are the same there as they are for the call.
fn together(f: &Function, pc: usize, parts: &[Part], entered: &BTreeSet<usize>) -> Option<Vec<usize>> {
    let made: Vec<Reg> = parts.iter().filter_map(|p| if let Part::All(r) = p { Some(*r) } else { None }).collect();
    let mut places: Vec<usize> = Vec::with_capacity(made.len());
    for &r in &made {
        let from = places.last().map_or(0, |&at| at + 1);
        let at = (from..pc).rev().find(|&at| matches!(f.code[at].op, Op::Expand { dst, .. } if dst == r))?;
        places.push(at);
    }
    let first = places[0];
    let written = |r: Reg, from: usize| f.code[from..pc].iter().any(|i| i.op.writes(r));
    if made.iter().zip(&places).any(|(&r, &at)| written(r, at + 1)) { return None; }
    let mut lists = 0;
    for part in parts {
        match *part {
            Part::All(_) => lists += 1,
            Part::One(r) => if places.get(lists).is_some_and(|&at| written(r, at)) { return None; },
        }
    }
    let inside = |at: usize| at > first && at <= pc;
    if entered.range(first + 1..=pc).next().is_none() { return Some(places); }
    if f.frame_handler.as_ref().is_some_and(|h| inside(h.at)) { return None; }
    for (at, i) in f.code.iter().enumerate() {
        let handler = if let Op::Enter { handler, .. } = i.op { Some(handler) } else { None };
        for to in i.op.target().into_iter().chain(handler).filter(|&to| inside(to)) {
            if at < first || at >= pc { return None; }
            // A jump passes over an operation on the way ahead, and brings it back on the way back.
            let over = if at < to { at + 1..to } else { to..at + 1 };
            if places.iter().any(|p| over.contains(p)) { return None; }
        }
    }
    Some(places)
}
