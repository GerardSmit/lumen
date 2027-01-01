//! Changes to the IR that the bytecode needs or that make the interpreter faster.
use super::assign::fixed_end;
use super::live;
use super::rewrite::{clobbers, regs_mut, runs, Edit, Work, ADDED};
use super::Asks;
use crate::ir::expand;
use crate::ir::fit::moved;
use crate::ir::{splice, successors, Args, Compare, Const, Function, Inst, Intrinsic, Op, Over, Reg, Results};
use crate::aot_abi::dynamic as abi;
use std::collections::{BTreeMap, BTreeSet};

/// Services that are ordinary functions are called like any other, with nil for a receiver where the
/// interpreter's calls have one (`receives`).
pub(super) fn services(f: &mut Function, calls: &dyn Fn(Intrinsic) -> bool, receives: bool) {
    expand::in_lists(f);
    if f.code.iter().any(|i| matches!(i.op, Op::NewInstance { .. })) {
        splice::replace(f, |_, op, out| match op {
            Op::NewInstance { dst, proto, items } => {
                out.push(Op::NewObject { dst, kind: abi::OBJECT, proto });
                out.extend(items.chunks_exact(2).map(|pair| Op::Define { on: dst, key: pair[0], src: pair[1], enumerable: true }));
            }
            op => out.push(op),
        });
    }
    // Bytecode has no such call and does not tell functions apart.
    for i in &mut f.code {
        match i.op {
            Op::Initialize { ran: dst, .. } | Op::InitializeList { ran: dst, .. } | Op::IsClosure { dst, .. } | Op::StepsPlainly { dst, .. } | Op::RunsBound { dst, .. } | Op::HasAccessor { dst, .. } | Op::Intact { dst, .. } => i.op = Op::Const { dst, value: Const::Bool(false) },
            Op::Instance { dst, init, .. } if dst + 1 == init => i.op = Op::Clear { first: dst, count: 2 },
            Op::GuardInstance { other, .. } | Op::GetInherited { other, .. } => i.op = Op::Jump { to: other },
            Op::CaptureOf { dst, .. } | Op::FindAccessor { dst, .. } | Op::FindInitializer { dst, .. } => i.op = Op::Const { dst, value: Const::Nil },
            _ => {}
        }
    }
    let most = f.code.iter().filter_map(|i| if let Op::Library { id, args, .. } = &i.op { calls(*id).then_some(args.len()) } else { None }).max();
    let Some(most) = most else { return };
    let callee = f.regs + usize::from(receives);
    f.regs = callee + 1 + if receives { most } else { 0 };
    let mut places = Vec::with_capacity(f.code.len() + 1);
    let mut code = Vec::with_capacity(f.code.len());
    for Inst { op, at, rules } in std::mem::take(&mut f.code) {
        places.push(code.len());
        match op {
            Op::Library { dst, id, args } if calls(id) && receives => {
                let placed: Vec<Reg> = (callee + 1..=callee + args.len()).collect();
                let (receiver, results) = (Some(callee - 1), Results::To { first: callee, count: 1 });
                let mut ops = vec![Op::Const { dst: callee - 1, value: Const::Nil }, Op::Const { dst: callee, value: Const::Native(id) }];
                ops.extend(placed.iter().zip(args).map(|(&dst, src)| Op::Copy { dst, src }));
                ops.extend([Op::Call { callee, receiver, args: placed.into(), results }, Op::Copy { dst, src: callee }]);
                code.extend(ops.into_iter().map(|op| Inst { op, at, rules }));
            }
            Op::Library { dst, id, args } if calls(id) => {
                code.push(Inst { op: Op::Const { dst: callee, value: Const::Native(id) }, at, rules });
                let results = Results::To { first: dst, count: 1 };
                code.push(Inst { op: Op::Call { callee, receiver: None, args: args.into(), results }, at, rules });
            }
            op => code.push(Inst { op, at, rules }),
        }
    }
    places.push(code.len());
    f.code = code;
    moved(f, &places);
}

/// A jump to a jump goes to the end of the chain, and what nothing reaches any more is dropped.
pub(super) fn thread_jumps(w: &mut Work) {
    let n = w.f.code.len();
    for from in 0..n {
        let Some(first) = w.f.code[from].op.target() else { continue };
        let mut at = first;
        for _ in 0..64 {
            match w.f.code[at].op {
                Op::Jump { to } if to != at => at = to,
                _ => break,
            }
        }
        if at != first { if let Some(to) = w.f.code[from].op.target_mut() { *to = at; } }
    }
    let mut reached = vec![false; n];
    let mut work: Vec<usize> = std::iter::once(0).chain(w.f.frame_handler.map(|h| h.at)).collect();
    while let Some(at) = work.pop() {
        if std::mem::replace(&mut reached[at], true) { continue; }
        let op = &w.f.code[at].op;
        work.extend(successors(at, op));
        if let Op::Enter { handler, .. } = op { work.push(*handler); }
    }
    w.retain(&reached);
}

/// The values a `Yield` resumes with arrive where it yielded from. Others get a window of their own.
pub(super) fn yields(w: &mut Work) {
    let cases: Vec<usize> = w.f.code.iter().enumerate().filter_map(|(at, i)| match &i.op {
        Op::Yield { values, results: Results::To { first, count } }
            if *count > 0 && !values.open && values.regs.first().is_some_and(|f| f != first) => Some(at),
        _ => None,
    }).collect();
    let mut edits = BTreeMap::new();
    for at in cases {
        let Op::Yield { values, results: Results::To { first, count } } = w.f.code[at].op.clone() else { continue };
        let win = w.fresh(values.regs.len().max(count));
        edits.insert(at, Edit {
            before: values.regs.iter().enumerate().map(|(k, &src)| Op::Copy { dst: win + k, src }).collect(),
            op: Op::Yield { values: Args::run(win, values.regs.len()), results: Results::To { first: win, count } },
            after: (0..count).map(|k| Op::Copy { dst: first + k, src: win + k }).collect(),
        });
    }
    w.splice(edits);
}

/// A branch on a comparison that the interpreter has no instruction for tests the result of the comparison.
pub(super) fn compare_first(w: &mut Work, has: &dyn Fn(Compare) -> bool) {
    let cases: Vec<usize> = w.f.code.iter().enumerate()
        .filter_map(|(at, i)| matches!(i.op, Op::BranchCompare { op, .. } if !has(op)).then_some(at)).collect();
    if cases.is_empty() { return; }
    let dst = w.fresh(1);
    let mut edits = BTreeMap::new();
    for at in cases {
        let Op::BranchCompare { op, lhs, rhs, when, to } = w.f.code[at].op else { continue };
        edits.insert(at, Edit { before: vec![Op::Compare { dst, op, lhs, rhs }], op: Op::Branch { test: dst, when, to }, after: vec![] });
    }
    w.splice(edits);
}

/// Where the values that a call or a `Varargs` leaves open start, and which operations take them.
/// A role is `2 * instruction` for taking open values and `2 * instruction + 1` for leaving them.
pub(super) fn open_flows(w: &mut Work) -> Result<(), String> {
    let known = w.f.regs;
    // The places behind the last register count as registers too.
    w.f.regs = w.f.code.iter().filter_map(|i| fixed_end(&i.op)).map(|last| last + 2).fold(w.f.regs, usize::max);
    if !w.f.code.iter().any(|i| { let (takes, leaves) = i.op.open(); takes || leaves }) { return Ok(()); }
    let live = live::analyze(w, &[])?;
    let n = w.f.code.len();
    let keeps = |op: &Op| matches!(op, Op::Nop | Op::Reached | Op::Const { .. } | Op::Copy { .. } | Op::Line { .. } | Op::Leave | Op::Jump { .. });
    let mut pending: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); n];
    let mut seen = vec![false; n];
    seen[0] = true;
    let mut work = vec![0];
    while let Some(at) = work.pop() {
        let op = &w.f.code[at].op;
        let out: BTreeSet<usize> = if op.open().1 {
            BTreeSet::from([at])
        } else if keeps(op) {
            pending[at].clone()
        } else {
            BTreeSet::new()
        };
        let handler = match op { Op::Enter { handler, .. } => Some(*handler), _ => None };
        let targets: Vec<usize> = successors(at, op).chain(handler).collect();
        for to in targets {
            let before = pending[to].len();
            pending[to].extend(out.iter().copied());
            let first = !std::mem::replace(&mut seen[to], true);
            if first || pending[to].len() != before { work.push(to); }
        }
    }
    fn find(parent: &mut [usize], mut x: usize) -> usize {
        while parent[x] != x {
            parent[x] = parent[parent[x]];
            x = parent[x];
        }
        x
    }
    let mut parent: Vec<usize> = (0..2 * n).collect();
    let mut roles = BTreeSet::new();
    for at in 0..n {
        let (takes, leaves) = w.f.code[at].op.open();
        if takes && seen[at] {
            roles.insert(2 * at);
            for &p in &pending[at] {
                roles.insert(2 * p + 1);
                let (a, b) = (find(&mut parent, 2 * at), find(&mut parent, 2 * p + 1));
                parent[a] = b;
            }
        }
        if leaves && seen[at] { roles.insert(2 * at + 1); }
    }
    let mut classes: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for &role in &roles {
        let root = find(&mut parent, role);
        classes.entry(root).or_default().push(role);
    }
    // The registers that get a value while the values an instruction left are open.
    let mut written: BTreeMap<usize, BTreeSet<Reg>> = BTreeMap::new();
    for (i, open) in w.f.code.iter().zip(&pending) {
        if let Op::Const { dst, .. } | Op::Copy { dst, .. } = i.op {
            for &from in open { written.entry(from).or_default().insert(dst); }
        }
    }
    for class in classes.values() {
        // Whether a register holds nothing else while these values are open.
        let free = |r: Reg| r >= known || class.iter().filter(|&role| role % 2 == 1).all(|role| {
            let from = role / 2;
            !live.out(from).has(r) && !written.get(&from).is_some_and(|regs| regs.contains(&r))
        });
        let mut starts: Vec<Reg> = vec![];
        for &role in class {
            let op = &w.f.code[role / 2].op;
            if role % 2 == 0 {
                starts.extend(fixed_end(op).map(|last| last + 1));
            } else {
                match op {
                    Op::Call { callee, .. } => starts.push(*callee),
                    Op::Yield { values, .. } => starts.extend(values.regs.first().copied()),
                    _ => {}
                }
            }
        }
        let anchor = match starts.first() {
            Some(&a) if starts.iter().all(|&s| s == a) && free(a) => a,
            Some(_) => {
                let anchor = w.fresh(1);
                w.apart.insert(anchor);
                anchor
            }
            None => w.fresh(1),
        };
        for &role in class {
            let map = if role % 2 == 0 { &mut w.anchors } else { &mut w.outs };
            map.insert(role / 2, anchor);
        }
    }
    Ok(())
}

/// Give every iterator of the function a pair of registers, itself and its position.
pub(super) fn iterators(w: &mut Work, asks: &Asks) {
    let made: BTreeSet<Reg> = w.f.code.iter().filter_map(|i| match i.op { Op::Iterate { dst, .. } => Some(dst), _ => None }).collect();
    if made.is_empty() { return; }
    let pairs: BTreeMap<Reg, Reg> = made.into_iter().map(|r| (r, w.fresh(2))).collect();
    w.pairs.extend(pairs.values().copied());
    // `Extend` takes other values too: an iterator is what the operation before it left there.
    let mut holds = BTreeSet::new();
    for inst in &mut w.f.code {
        let made = match inst.op { Op::Iterate { dst, .. } => Some(dst), _ => None };
        match &mut inst.op {
            Op::Iterate { dst: r, .. } | Op::Next { iterator: r, .. } | Op::CloseIterator { iterator: r, .. } => {
                if let Some(&to) = pairs.get(r) { *r = to; }
            }
            Op::Extend { from, .. } if holds.contains(from) => *from = pairs[from],
            _ => {}
        }
        inst.op.visit(&mut |r, written| if written { holds.remove(&r); });
        holds.extend(made);
    }
    ask(w, asks);
}

/// Behind each start of a loop and each step that the language may leave to the loop, the code that
/// calls the iterator. A start leaves no position then, and a step does not tell whether there is a value.
fn ask(w: &mut Work, asks: &Asks) {
    let mut added = BTreeMap::new();
    for at in 0..w.f.code.len() {
        let code = match w.f.code[at].op {
            Op::Iterate { dst, over: Over::Default, .. } if w.pairs.contains(&dst) => start(w, asks, at, dst),
            Op::Next { dst, iterator, has } if w.pairs.contains(&iterator) => {
                let test = match w.f.code.get(at + 1).map(|i| &i.op) {
                    Some(&Op::Branch { test, when: false, to }) if test == has => Some(to),
                    _ => None,
                };
                if test.is_some() { w.f.code[at + 1].op = Op::Nop; }
                next(w, asks, at, (dst, iterator, has), test)
            }
            _ => continue,
        };
        added.insert(at, code);
    }
    w.add(added);
}

fn start(w: &mut Work, asks: &Asks, at: usize, iterator: Reg) -> Vec<Op> {
    let (position, ready) = (iterator + 1, at + 1);
    let receiver = w.fresh(2);
    let (callee, next, is) = (receiver + 1, w.fresh(1), w.fresh(1));
    vec![
        Op::BranchNil { test: position, when: false, empty: false, to: ready },
        Op::GetField { dst: callee, on: iterator, name: asks.iterator.clone(), called: true },
        Op::IsKind { dst: is, src: callee, kinds: asks.functions, negate: false },
        Op::Branch { test: is, when: true, to: ADDED + 5 },
        Op::Fail { code: asks.fails[0] },
        Op::Copy { dst: receiver, src: iterator },
        Op::Call { callee, receiver: Some(receiver), args: Args::default(), results: Results::To { first: callee, count: 1 } },
        Op::IsKind { dst: is, src: callee, kinds: asks.objects, negate: false },
        Op::Branch { test: is, when: true, to: ADDED + 10 },
        Op::Fail { code: asks.fails[1] },
        Op::GetField { dst: next, on: callee, name: asks.next.clone(), called: false },
        Op::Copy { dst: iterator, src: callee },
        Op::IsKind { dst: is, src: next, kinds: asks.functions, negate: false },
        Op::Branch { test: is, when: false, to: ready },
        Op::Copy { dst: position, src: next },
    ]
}

/// `out`: where the loop goes on without a value.
fn next(w: &mut Work, asks: &Asks, at: usize, (dst, iterator, has): (Reg, Reg, Reg), out: Option<usize>) -> Vec<Op> {
    let position = iterator + 1;
    let receiver = w.fresh(2);
    let (callee, kept, is) = (receiver + 1, w.fresh(1), w.fresh(1));
    let mut code = vec![];
    if out.is_some() { code.push(Op::Branch { test: has, when: true, to: at + 1 }); }
    let out = out.unwrap_or(at + 1);
    code.push(Op::BranchNil { test: has, when: false, empty: false, to: out });
    let first = ADDED + code.len();
    code.extend([
        Op::Copy { dst: kept, src: position },
        // An iterator that fails or ends is not closed any more.
        Op::Const { dst: position, value: Const::Bool(true) },
        Op::Copy { dst: receiver, src: iterator },
        Op::Copy { dst: callee, src: kept },
        Op::Call { callee, receiver: Some(receiver), args: Args::default(), results: Results::To { first: callee, count: 1 } },
        Op::IsKind { dst: is, src: callee, kinds: asks.objects, negate: false },
        Op::Branch { test: is, when: true, to: first + 8 },
        Op::Fail { code: asks.fails[2] },
        Op::GetField { dst: is, on: callee, name: asks.done.clone(), called: false },
        Op::Branch { test: is, when: false, to: first + 13 },
        Op::Const { dst: has, value: Const::Bool(false) },
        Op::Const { dst, value: Const::Nil },
        Op::Jump { to: out },
        Op::GetField { dst, on: callee, name: asks.value.clone(), called: false },
        Op::Copy { dst: position, src: kept },
        Op::Const { dst: has, value: Const::Bool(true) },
    ]);
    code
}

/// Move the open values that cannot start behind the fixed ones where those are.
pub(super) fn place_open(w: &mut Work) -> Result<(), String> {
    let apart = std::mem::take(&mut w.apart);
    rebuild_open(w, apart)
}

/// Give open values, the operations that leave them and those that take them registers of their own.
/// A call that takes some and leaves others ties them together: `f(a, g(b, ...))` needs
/// `f a g b ...` behind each other.
fn rebuild_open(w: &mut Work, from: impl IntoIterator<Item = Reg>) -> Result<(), String> {
    let mut users: BTreeMap<Reg, BTreeSet<usize>> = BTreeMap::new();
    for (&at, &start) in w.anchors.iter().chain(&w.outs) { users.entry(start).or_default().insert(at); }
    let mut edits = BTreeMap::new();
    let first = w.f.regs;
    for from in from {
        // Moving some also moves the ones they are tied to.
        if users.contains_key(&from) { move_open(w, from, &mut users, &mut edits)?; }
    }
    w.splice(edits);
    in_place(w, first);
    Ok(())
}

/// [`rebuild_open`] for the open values that start in `from`. `users` has the operations that take or leave
/// values by where those start.
fn move_open(w: &mut Work, from: Reg, users: &mut BTreeMap<Reg, BTreeSet<usize>>, edits: &mut BTreeMap<usize, Edit>) -> Result<(), String> {
    // How many registers a call has before the open values it takes, from where it leaves its own.
    let gap = |op: &Op| match op {
        Op::Call { args, .. } => 1 + args.regs.len() as isize,
        Op::Yield { values, .. } => values.regs.len() as isize,
        _ => 0,
    };
    let mut starts: BTreeMap<Reg, isize> = BTreeMap::from([(from, 0)]);
    let mut ats = BTreeSet::new();
    let mut work = vec![from];
    while let Some(start) = work.pop() {
        for at in users.remove(&start).unwrap_or_default() {
            ats.insert(at);
            let (Some(&takes), Some(&leaves)) = (w.anchors.get(&at), w.outs.get(&at)) else { continue };
            let gap = gap(&w.f.code[at].op);
            match (starts.get(&takes).copied(), starts.get(&leaves).copied()) {
                (Some(t), None) => { starts.insert(leaves, t - gap); work.push(leaves); }
                (None, Some(l)) => { starts.insert(takes, l + gap); work.push(takes); }
                (Some(t), Some(l)) if t != l + gap => {
                    return Err(format!("line {}, at {at}: open values that would have to start in different registers", w.f.code[at].at.line));
                }
                _ => {}
            }
        }
    }
    // Where the first fixed operand of each operation goes.
    let mut firsts: BTreeMap<usize, (isize, isize)> = BTreeMap::new();
    for (map, takes) in [(&w.anchors, true), (&w.outs, false)] {
        for &at in &ats {
            let Some(&start) = map.get(&at).and_then(|anchor| starts.get(anchor)) else { continue };
            let op = &w.f.code[at].op;
            let (lead, count) = match op {
                Op::Call { callee: _, receiver, args, .. } => (isize::from(receiver.is_some()), 1 + args.regs.len() as isize),
                Op::TailCall { receiver, args, .. } => (isize::from(receiver.is_some()), 1 + args.regs.len() as isize),
                Op::Return { values: a } | Op::Append { items: a, .. } | Op::SetRun { items: a, .. } | Op::Yield { values: a, .. } => (0, a.regs.len() as isize),
                _ => (0, 0),
            };
            // Results arrive from the first fixed operand on, and there may be more of them.
            let back = match op { Op::Call { results: Results::To { count, .. }, .. } | Op::Yield { results: Results::To { count, .. }, .. } => *count as isize, _ => 0 };
            let first = if takes { start - count } else { start };
            firsts.insert(at, (first - lead, first + count.max(back)));
        }
    }
    let low = firsts.values().map(|f| f.0).chain(starts.values().copied()).min().unwrap_or(0);
    let high = firsts.values().map(|f| f.1).chain(starts.values().map(|s| s + 1)).max().unwrap_or(1);
    let base = w.fresh((high - low) as usize);
    let place = |n: isize| base + (n - low) as usize;
    for map in [&mut w.anchors, &mut w.outs] {
        for at in &ats {
            if let Some(a) = map.get_mut(at) { if let Some(&start) = starts.get(a) { *a = place(start); } }
        }
    }
    w.own.extend(starts.values().map(|&s| place(s)));
    for (at, (first, _)) in firsts {
        let mut next = place(first);
        let mut before = vec![];
        let mut op = w.f.code[at].op.clone();
        let mut take = |r: &mut Reg| {
            if *r != next { before.push(Op::Copy { dst: next, src: *r }); }
            *r = next;
            next += 1;
        };
        let mut back = None;
        match &mut op {
            Op::Call { callee, receiver, args, results } => {
                receiver.iter_mut().for_each(&mut take);
                take(callee);
                args.regs.iter_mut().for_each(&mut take);
                if let Results::To { first, count } = results { back = Some((std::mem::replace(first, *callee), *callee, *count)); }
            }
            Op::TailCall { callee, receiver, args } => {
                receiver.iter_mut().for_each(&mut take);
                take(callee);
                args.regs.iter_mut().for_each(&mut take);
            }
            Op::Yield { values, results } => {
                values.regs.iter_mut().for_each(&mut take);
                let at = values.regs.first().copied().or_else(|| w.anchors.get(&at).copied());
                if let (Results::To { first, count }, Some(at)) = (results, at) { back = Some((std::mem::replace(first, at), at, *count)); }
            }
            Op::Return { values: a } | Op::Append { items: a, .. } | Op::SetRun { items: a, .. } => a.regs.iter_mut().for_each(&mut take),
            _ => {}
        }
        let after = back.map_or_else(Vec::new, |(to, from, count)| (0..count).map(|k| Op::Copy { dst: to + k, src: from + k }).collect());
        edits.insert(at, Edit { before, op, after });
    }
    Ok(())
}

/// A call without open values.
fn plain_call(op: &Op) -> bool { matches!(op, Op::Call { args, results, .. } if !args.open && *results != Results::Open) }

/// The start of open values that the operation passes on, and that can still move.
fn loose(w: &Work, at: usize) -> Option<Reg> {
    w.anchors.get(&at).or_else(|| w.outs.get(&at)).copied().filter(|a| !w.own.contains(a))
}

/// Whether the operation is a call without open values that has no window of its own yet.
fn unplaced(w: &Work, at: usize) -> bool {
    let op = &w.f.code[at].op;
    plain_call(op) && !matches!(op, Op::Call { callee, .. } if w.windows.contains(callee))
}

/// Whether an operation can be given a window of its own.
pub(super) fn movable(w: &Work, at: usize) -> bool { unplaced(w, at) || loose(w, at).is_some() }

/// A call whose callee and arguments cannot stay where they are gets a window of its own. An
/// operation gets one only once, so asking again and again comes to an end.
pub(super) fn rebuild_calls(w: &mut Work, bad: &[usize]) -> Result<(), String> {
    let calls: Vec<usize> = bad.iter().copied().filter(|&at| unplaced(w, at)).collect();
    if calls.is_empty() {
        if let Some(anchor) = bad.iter().find_map(|&at| loose(w, at)) { return rebuild_open(w, [anchor]); }
        let Some(&at) = bad.first() else { return Err("no operation to give other registers".into()) };
        let inst = &w.f.code[at];
        return Err(format!("line {}, at {at}: {:?} needs registers that no place in the frame can give it", inst.at.line, inst.op));
    }
    let mut edits = BTreeMap::new();
    let start = w.f.regs;
    for at in calls {
        let Op::Call { callee, receiver, args, results } = w.f.code[at].op.clone() else { continue };
        let lead = usize::from(receiver.is_some());
        let back = match results { Results::To { count, .. } => count, Results::Open => 0 };
        let win = w.fresh(lead + (1 + args.regs.len()).max(back));
        let callee_at = win + lead;
        w.windows.insert(callee_at);
        let mut before: Vec<Op> = receiver.iter().map(|&src| Op::Copy { dst: win, src }).collect();
        before.push(Op::Copy { dst: callee_at, src: callee });
        before.extend(args.regs.iter().enumerate().map(|(k, &src)| Op::Copy { dst: callee_at + 1 + k, src }));
        let (results, after) = match results {
            Results::To { first, count } if count > 0 => (
                Results::To { first: callee_at, count },
                (0..count).map(|k| Op::Copy { dst: first + k, src: callee_at + k }).collect::<Vec<Op>>(),
            ),
            other => (other, vec![]),
        };
        let op = Op::Call { callee: callee_at, receiver: receiver.map(|_| win), args: Args::run(callee_at + 1, args.regs.len()), results };
        edits.insert(at, Edit { before, op, after });
    }
    w.splice(edits);
    in_place(w, start);
    Ok(())
}

/// Where the code names every register, and what ties it to its place.
struct Spans {
    first: Vec<usize>,
    last: Vec<usize>,
    /// The register must be next to others, or below what is alive.
    tied: Vec<bool>,
    /// Something other than the operations says where the register is.
    fixed: Vec<bool>,
    /// By instruction where control arrives from elsewhere: the first and the last that it comes from.
    jumps: BTreeMap<usize, (usize, usize)>,
}

impl Spans {
    fn of(w: &Work) -> Self {
        let (n, regs) = (w.f.code.len(), w.f.regs);
        let mut s = Spans { first: vec![usize::MAX; regs], last: vec![0; regs], tied: vec![false; regs], fixed: vec![false; regs], jumps: BTreeMap::new() };
        let mut jump = |to: usize, from: usize, until: usize| {
            let j = s.jumps.entry(to).or_insert((from, until));
            *j = (j.0.min(from), j.1.max(until));
        };
        s.fixed[..w.f.params].fill(true);
        let named = w.f.locals.iter().map(|l| l.reg).chain(w.anchors.values().chain(w.outs.values()).copied());
        let named = named.chain(w.own.iter().chain(&w.apart).copied()).chain(w.pairs.iter().flat_map(|&r| [r, r + 1]));
        for r in named.chain(w.f.frame_handler.map(|h| h.value)) { if let Some(fixed) = s.fixed.get_mut(r) { *fixed = true; } }
        for &r in &w.windows { s.tied[r] = true; }
        if let Some(h) = w.f.frame_handler { jump(h.at, 0, n); }
        for (at, inst) in w.f.code.iter().enumerate() {
            inst.op.visit(&mut |r, _| {
                s.first[r] = s.first[r].min(at);
                s.last[r] = at;
            });
            for (first, len) in runs(&inst.op) { s.tied[first..first + len].fill(true); }
            for r in clobbers(&inst.op) { s.fixed[r] = true; }
            match inst.op {
                Op::Call { callee, .. } | Op::TailCall { callee, .. } | Op::CallList { callee, .. } => s.tied[callee] = true,
                Op::Construct { class, .. } | Op::ConstructList { class, .. } => s.tied[class] = true,
                Op::Clear { first, count } => s.fixed[first..first + count].fill(true),
                Op::Enter { value, handler, .. } => {
                    s.fixed[value] = true;
                    jump(handler, 0, n);
                }
                _ => {}
            }
            if let Some(to) = inst.op.target() { jump(to, at, at); }
        }
        s
    }

    /// Whether control gets to the instructions behind `from` up to `to` only through `from`.
    fn closed(&self, from: usize, to: usize) -> bool {
        self.jumps.range(from + 1..=to).all(|(_, &(low, high))| low >= from && high <= to)
    }

    /// Whether `r` holds one value or several between the first instruction that names it and the last,
    /// and nothing anywhere else.
    fn passing(&self, w: &Work, r: Reg) -> bool {
        let (first, last) = (self.first[r], self.last[r]);
        if self.fixed[r] || first >= last { return false; }
        let (mut reads, mut writes) = (false, false);
        w.f.code[first].op.visit(&mut |x, written| if x == r { if written { writes = true } else { reads = true } });
        writes && !reads && self.closed(first, last)
    }
}

/// Compute a value where an operation needs it, next to its other operands, instead of in a register that
/// is then copied there, if nothing else reads it. Only for operands in registers from `start` on.
pub(super) fn in_place(w: &mut Work, start: Reg) {
    if !w.in_place || start >= w.f.regs { return; }
    let spans = Spans::of(w);
    let rename = |w: &mut Work, names: &mut [Reg], at: usize, dst: Reg, src: Reg| {
        names[src] = dst;
        w.earlier.insert(dst, (w.origin[at], w.sources[src]));
    };
    let copy = |w: &Work, at: usize| match w.f.code.get(at)?.op {
        Op::Copy { dst, src } if dst >= start && dst != src && spans.tied[dst] && spans.first[dst] == at && spans.last[src] == at && !spans.fixed[src] && spans.passing(w, dst) => Some((dst, src)),
        _ => None,
    };
    let mut names: Vec<Reg> = (0..w.f.regs).collect();
    let mut keep = vec![true; w.f.code.len()];
    let mut behind: BTreeMap<usize, Vec<Op>> = BTreeMap::new();
    let mut last: Option<(usize, Reg, Reg)> = None;
    w.sources.resize(w.f.regs, Reg::MAX);
    for at in 0..w.f.code.len() {
        let Some((dst, src)) = copy(w, at) else { continue };
        let first = spans.first[src];
        let method = |r: Reg| matches!(w.f.code[spans.first[r]].op, Op::Method { dst, .. } if dst == r);
        if !spans.tied[src] {
            if spans.passing(w, src) {
                rename(w, &mut names, at, dst, src);
                keep[at] = false;
            }
            continue;
        }
        // A method and the object it is called on arrive next to each other, and may leave together.
        if let Some((before, to, from)) = last.replace((at, dst, src)) {
            if (before + 1, to + 1, from + 1) == (at, dst, src) && method(from) && spans.first[src] == spans.first[from] && [from, src].iter().all(|&r| spans.passing(w, r) && alone(w, r, &spans)) {
                rename(w, &mut names, at, to, from);
                rename(w, &mut names, at, dst, src);
                (keep[before], keep[at]) = (false, false);
                if let Some(ops) = behind.get_mut(&spans.first[from]) {
                    ops.retain(|op| !matches!(op, Op::Copy { src, .. } if *src == from));
                }
                continue;
            }
        }
        // What stays where an operation leaves it, such as the result of a call, makes room right behind it.
        let made = (first..at).rev().find_map(|k| {
            let (mut named, mut written) = (false, false);
            w.f.code[k].op.visit(&mut |r, writes| if r == src { named = true; written |= writes; });
            named.then_some((k, written))
        });
        let Some((made, true)) = made else { continue };
        let op = &w.f.code[made].op;
        if keep[made] && made + 1 < at && op.target().is_none() && !op.ends() && spans.closed(made, at) {
            behind.entry(made).or_default().push(Op::Copy { dst, src });
            keep[at] = false;
        }
    }
    if keep.iter().all(|&k| k) { return; }
    for inst in &mut w.f.code { regs_mut(&mut inst.op, &mut |r| *r = names[*r]); }
    let mut place = 0;
    let places: Vec<usize> = keep.iter().map(|&k| { place += usize::from(k); place }).collect();
    w.retain(&keep);
    w.add(behind.into_iter().filter(|b| !b.1.is_empty()).map(|(at, ops)| (places[at] - 1, ops)).collect());
}

/// Whether no other operation than the one that makes `r` needs it next to others.
fn alone(w: &Work, r: Reg, spans: &Spans) -> bool {
    w.f.code[spans.first[r] + 1..=spans.last[r]].iter().all(|i| runs(&i.op).iter().all(|&(first, len)| !(first..first + len).contains(&r)))
}

/// Make the register count of the work cover everything the operations name.
pub(super) fn cover(w: &mut Work) {
    let mut top = w.anchors.values().chain(w.outs.values()).map(|&r| r + 1).fold(w.f.regs, usize::max);
    for inst in &w.f.code {
        inst.op.visit(&mut |r, _| top = top.max(r + 1));
        for (first, len) in runs(&inst.op) { top = top.max(first + len); }
        top = top.max(clobbers(&inst.op).end);
    }
    w.f.regs = top;
}
