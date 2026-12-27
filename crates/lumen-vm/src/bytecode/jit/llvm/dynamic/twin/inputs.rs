//! Scalar arguments read through the original field or closure at a
//! numeric call. Nothing here authorizes a guest-visible load. The caller
//! must prove that every read is a present, plain scalar before the twin
//! executes. All projections are local to the outermost numeric call.
use super::{abi, Analysis, Const, Input, Key, Kind, Location, Op, Regs, Unit, MAX_ARGS};
use crate::ir::STATIC;
use std::collections::BTreeMap;

/// Nominate a single numeric cell updated by a leaf. Its existing tag,
/// write permission and address are verified at each outer call. A
/// nested call never receives a writable address. Allow only one
/// capture so no second capture can observe an uncommitted write.
pub(super) fn staged(m: &crate::ir::Module, f: &Unit) -> Option<(Location<Vec<u8>>, Kind)> {
    if f.captures > 1 || f.frame_handler.is_some() || f.traits.generator || f.traits.asynchronous { return None; }
    let mut target = None;
    let mut big = false;
    for inst in &f.code {
        match &inst.op {
            Op::SetGlobal { name: Const::Text(n), .. } if f.captures == 0 => {
                let next = Location::Global(n);
                if target.replace(next).is_some_and(|held| held != next) { return None; }
            }
            Op::SetCapturedCell { index: 0, .. } if f.captures == 1 => {
                target = Some(Location::Capture(0));
            }
            Op::SetCapturedCell { .. } => return None,
            Op::SetStatic { index, .. } if f.captures == 0 => {
                let next = Location::Capture((*index | STATIC) as u32);
                if target.replace(next).is_some_and(|held| held != next) { return None; }
            }
            Op::SetStatic { .. } => return None,
            Op::Const { value: Const::Big { .. }, .. } |
            Op::Binary { rhs: crate::ir::Operand::Const(Const::Big { .. }), .. } => big = true,
            Op::Enter { .. } | Op::SetGlobal { .. } => return None,
            _ => {}
        }
    }
    let name = match target? {
        Location::Global(n) => n.clone(),
        // A static alone is what one capture is: every read is of the word that is written.
        Location::Capture(i) => return (i < STATIC as u32 || statics(f).iter().all(|&n| n == i)).then_some((Location::Capture(i), Kind::Num)),
    };
    let rules = m.function_rules(f);
    let kind = if big && rules.has(abi::Rules::DISTINCT_BIGINTS) { Kind::Big } else { Kind::Num };
    Some((Location::Global(name), kind))
}

/// The statics that a function reads, as captures are numbered.
pub(super) fn statics(f: &Unit) -> std::collections::BTreeSet<u32> {
    f.code.iter().filter_map(|i| match i.op { Op::GetStatic { index, .. } => Some((index | STATIC) as u32), _ => None }).collect()
}

/// Direct loads read the capture word itself. A cell read must
/// instead inspect the current contents of the cell. Keep a single
/// representation per projected slot and reject conflicting uses.
/// The kind of the word remains speculative until checked at runtime.
pub(super) fn values(unit: &Unit) -> std::collections::BTreeSet<u32> {
    let mut direct = std::collections::BTreeSet::new();
    let mut cells = std::collections::BTreeSet::new();
    let mut read_cell = false;
    for inst in &unit.code {
        match inst.op {
            Op::GetCapture { index, .. } => { direct.insert(index as u32); }
            Op::GetCapturedCell { index, .. } | Op::SetCapturedCell { index, .. } => {
                cells.insert(index as u32);
            }
            Op::GetCell { .. } => read_cell = true,
            _ => {}
        }
    }
    direct.retain(|i| !cells.contains(i)
        && unit.captured.get(*i as usize).map_or(!read_cell, |c| !c.cell));
    direct
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Origin { Parameter, Capture, Closure, Global, Field }

impl Origin {
    fn input(captures: bool) -> Self {
        if captures { Self::Capture } else { Self::Parameter }
    }
}

/// Track possible value origins. This is a linear hint only. The
/// control-flow analysis checks each receiver and its actual kind again.
fn origins(unit: &Unit, source: Origin, mut visit: impl FnMut(usize, &Op, &BTreeMap<usize, u32>)) {
    let initial = if source == Origin::Parameter { unit.params } else { 0 };
    let mut origins: BTreeMap<_, _> = (0..initial).map(|p| (p, p as u32)).collect();
    for (pc, inst) in unit.code.iter().enumerate() {
        visit(pc, &inst.op, &origins);
        let copy = match inst.op {
            Op::Copy { dst, src } => origins.get(&src).map(|&p| (dst, p)),
            Op::GetCapture { dst, index } if source == Origin::Capture => Some((dst, index as u32)),
            Op::GetCapturedCell { .. } | Op::GetStatic { .. } if source == Origin::Capture =>
                inst.op.reads_variable().map(|(dst, index, _)| (dst, index as u32)),
            Op::GetCell { dst, cell, .. } if source == Origin::Capture => origins.get(&cell).map(|&p| (dst, p)),
            Op::Closure { dst, function, .. } if source == Origin::Closure => Some((dst, function as u32)),
            Op::GetGlobal { dst, .. } if source == Origin::Global => Some((dst, pc as u32)),
            Op::GetField { dst, called: true, .. } if source == Origin::Field => Some((dst, pc as u32)),
            _ => None,
        };
        inst.op.visit(&mut |r, writes| if writes { origins.remove(&r); });
        if let Some((r, p)) = copy { origins.insert(r, p); }
    }
}

/// Connect registered namespace reads to calls through copies. This
/// nominates a native id only. A branch, getter or intervening user code
/// can change the value, so the caller still checks the exact word.
pub(super) fn library_calls(a: &Analysis<'_>, u: u32) -> BTreeMap<usize, (u32, super::Dispatch)> {
    let f = a.unit(u);
    let mut fields = BTreeMap::new();
    origins(f, Origin::Global, |pc, op, from| {
        let Op::GetField { on, name: Const::Text(key), called: true, .. } = op else { return };
        let Some(&read) = from.get(on) else { return };
        let Op::GetGlobal { name: Const::Text(name), .. } = &f.code[read as usize].op else { return };
        let Some(namespace) = super::namespace(a.ir, name) else { return };
        if let Some(id) = a.intrinsic(u, pc, namespace, key) { fields.insert(pc as u32, id); }
    });
    let units = a.ir.library.methods.iter().any(|&(kind, _, id)| kind == abi::ON_TEXT && id == abi::Intrinsic::TextUnitAt);
    if fields.is_empty() && !units { return BTreeMap::new(); }
    called(f, Origin::Field).into_iter().filter_map(|(pc, source)| {
        if let Some(&id) = fields.get(&source) { return Some((pc, (id, super::Dispatch::Function))); }
        let Op::GetField { name, called: true, .. } = &f.code[source as usize].op else { return None };
        let id = super::native::declared_method(a.ir, abi::ON_TEXT, name)?;
        (id == abi::Intrinsic::TextUnitAt).then_some((pc, (id as u32, super::Dispatch::TextUnit)))
    }).collect()
}

/// A closure copied into an immutable slot can be a call target even
/// when no cell remains. Follow outer captures without relying on a
/// branch-sensitive proof. Every use still checks the actual closure.
pub(super) fn captured_targets(a: &mut Analysis<'_>) {
    let mut direct = BTreeMap::<_, super::BTreeSet<u32>>::new();
    let mut forwards = BTreeMap::<_, Vec<_>>::new();
    for (u, f) in a.ir.functions.iter().enumerate() {
        origins(f, Origin::Closure, |_, op, from| {
            let Op::Closure { function, captures, .. } = op else { return };
            for (i, c) in captures.iter().enumerate() {
                let key = (*function as u32, i as u32);
                match c {
                    crate::ir::Capture::Reg(r) => if let Some(&target) = from.get(r) {
                        direct.entry(key).or_default().insert(target);
                    },
                    crate::ir::Capture::Outer(parent) => {
                        forwards.entry((u as u32, *parent as u32)).or_default().push(key);
                    }
                }
            }
        });
    }
    let mut pending: Vec<_> = direct.keys().copied().collect();
    while let Some(at) = pending.pop() {
        let options: Vec<_> = direct[&at].iter().take(2).copied().collect();
        for &child in forwards.get(&at).into_iter().flatten() {
            let next = direct.entry(child).or_default();
            if next.len() > 1 { continue; }
            let n = next.len();
            next.extend(options.iter().copied());
            if n != next.len() { pending.push(child); }
        }
    }
    for ((unit, index), targets) in direct {
        if targets.len() != 1 || !a.values[unit as usize].contains(&index) { continue; }
        a.candidates.entry((unit, index)).or_insert(*targets.first().unwrap());
    }
}

/// Passing an item as an index, without arithmetic or conversion in
/// between, can nominate a borrowed key. This does not assume its tag.
pub(super) fn indexed_by(unit: &Unit, parameter: u32) -> bool {
    let mut found = false;
    origins(unit, Origin::Parameter, |_, op, from| {
        if let Op::GetIndex { key, .. } = op { found |= from.get(key) == Some(&parameter); }
    });
    found
}

/// Use the same receiver analysis for parameters and the current
/// contents of a captured cell. The closure keeps the latter alive.
pub(super) fn records(m: &crate::ir::Module, unit: &Unit) -> BTreeMap<u32, Kind> {
    let mut cells = BTreeMap::new();
    if unit.captures != 0 || !statics(unit).is_empty() {
        let mut indexed = std::collections::BTreeSet::new();
        let mut lengths = std::collections::BTreeSet::new();
        let mut stable = values(unit);
        origins(unit, Origin::Capture, |pc, op, from| {
            if let Op::GetStatic { index, once: true, .. } = op { stable.insert((*index | STATIC) as u32); }
            // A captured condition may be boolean, numeric, text or a
            // reference. Read its current tag before applying truth rules.
            if let Op::Branch { test, .. } | Op::Truth { src: test, .. } = op {
                if let Some(&index) = from.get(test) { cells.insert(index, Kind::Borrowed); }
            }
            if let Op::GetField { on, called: false, .. } | Op::GetIndex { on, .. } = op {
                if let Some(&index) = from.get(on) {
                    let k = if matches!(op, Op::GetIndex { .. }) { Kind::Borrowed } else { Kind::NumericFields };
                    cells.entry(index).or_insert(k);
                    if matches!(op, Op::GetIndex { .. }) { indexed.insert(index); }
                    if super::sequence_length(m, unit, pc) { lengths.insert(index); }
                }
            }
        });
        if !cells.is_empty() { borrow_fields(unit, &mut cells, true); }
        for &index in indexed.intersection(&lengths) {
            if stable.contains(&index) { cells.insert(index, Kind::Sequence(u64::from(index))); }
        }
    }
    cells
}

/// A read-only scalar body can borrow the current global cell for the
/// duration of the call. Distinct loads of one name share its projection.
pub(super) fn indexed_globals(f: &Unit) -> BTreeMap<Vec<u8>, usize> {
    let mut names = BTreeMap::new();
    if !f.code.iter().any(|i| matches!(i.op, Op::GetIndex { .. }))
        || f.code.iter().any(|i| matches!(i.op, Op::SetGlobal { .. } | Op::SetCapturedCell { .. })) {
        return names;
    }
    origins(f, Origin::Global, |_, op, from| {
        let Op::GetIndex { on, .. } = op else { return };
        let Some(&load) = from.get(on) else { return };
        if let Op::GetGlobal { name: Const::Text(name), .. } = &f.code[load as usize].op {
            names.entry(name.clone()).or_insert(load as usize);
        }
    });
    names
}

// Variable projections use the entire u32 space, including static slots.
pub(super) fn global_sequence(pc: usize) -> Kind { Kind::Sequence((1u64 << 32) + pc as u64) }

/// Source parameter, capture or local closure for the callee at an ordinary
/// call site. Only a hint, including across branches or open results.
pub(super) fn called(unit: &Unit, source: Origin) -> BTreeMap<usize, u32> {
    let mut calls = BTreeMap::new();
    origins(unit, source, |pc, op, from| {
        if let Op::Call { callee, .. } = op {
            if let Some(&p) = from.get(callee) { calls.insert(pc, p); }
        }
    });
    calls
}

/// Find closure candidates reaching a cell assignment, including joins
/// with a branch that computes its value dynamically. Restrict the work
/// to cells actually used as callees. Unknown definitions and incomplete
/// walks can never make a binding stable, all uses check identity.
pub(super) fn choices(
    a: &Analysis<'_>, u: u32, stores: &[(usize, u32, super::CellSite)],
    targets: &mut BTreeMap<super::CellSite, super::BTreeSet<u32>>,
) {
    let unit = a.unit(u);
    let mut incoming = vec![Vec::new(); unit.code.len()];
    for (pc, inst) in unit.code.iter().enumerate() {
        for to in super::successors(pc, &inst.op) {
            if let Some(preds) = incoming.get_mut(to) { preds.push(pc); }
        }
    }
    for &(at, src, cell) in stores {
        let mut work = vec![(at, src as usize)];
        let mut seen = super::BTreeSet::new();
        while let Some((at, r)) = work.pop() {
            if seen.len() >= 128 { break; }
            if !seen.insert((at, r)) { continue; }
            for &pc in &incoming[at] {
                let op = &unit.code[pc].op;
                let mut writes = false;
                op.visit(&mut |reg, written| writes |= written && r == reg);
                if !writes { work.push((pc, r)); continue; }
                let candidate = match op {
                    Op::Copy { src, .. } => { work.push((pc, *src)); None }
                    Op::GetCell { cell, .. } => { work.push((pc, *cell)); None }
                    Op::GetCapturedCell { index, .. } | Op::GetCapture { index, .. } =>
                        a.candidates.get(&(u, *index as u32)).copied(),
                    Op::GetStatic { index, .. } => a.candidates.get(&(u, (*index | STATIC) as u32)).copied(),
                    Op::GetGlobal { name: Const::Text(name), .. } => a.globals.get(name).copied(),
                    Op::Closure { function, .. } => Some(*function as u32),
                    _ => None,
                };
                if let Some(target) = candidate { targets.entry(cell).or_default().insert(target); }
            }
        }
    }
}

pub(super) fn parameters(unit: &Unit) -> (BTreeMap<u32, Kind>, [bool; super::MAX_ARGS]) {
    let mut args = BTreeMap::new();
    let mut read = [false; super::MAX_ARGS];
    let mut big = std::collections::BTreeSet::new();
    origins(unit, Origin::Parameter, |_, op, from| {
        use crate::ir::Operand;
        // A hint only. The caller must still check the tag on each entry.
        // Follow copies and arithmetic, including a comparison with an
        // integer computed from constants rather than a literal itself.
        let mut pair = |x: &usize, y: &usize| {
            let other = if big.contains(x) { Some(y) } else if big.contains(y) { Some(x) } else { None };
            if let Some(&p) = other.and_then(|r| from.get(r)) { args.entry(p).or_insert(Kind::Big); }
            other.is_some()
        };
        let limb = match op {
            Op::Const { dst, value: Const::Big { .. } } => Some(*dst),
            Op::Copy { dst, src } | Op::Increment { dst, src, .. } if big.contains(src) => Some(*dst),
            Op::Binary { dst, lhs, rhs: Operand::Const(Const::Big { .. }), .. } => {
                if let Some(&p) = from.get(lhs) { args.entry(p).or_insert(Kind::Big); }
                Some(*dst)
            }
            Op::Binary { dst, lhs, rhs: Operand::Reg(rhs), .. } => pair(lhs, rhs).then_some(*dst),
            Op::Compare { lhs, rhs, .. } | Op::BranchCompare { lhs, rhs, .. } => {
                pair(lhs, rhs);
                None
            }
            Op::GetField { on, called: false, .. } => {
                if let Some(&p) = from.get(on) { args.entry(p).or_insert(Kind::Record(p)); }
                None
            }
            Op::SetIndex { on, .. } | Op::GetIndex { on, .. } => {
                if let Some(&p) = from.get(on) { args.insert(p, Kind::Packed); }
                None
            }
            _ => None,
        };
        op.visit(&mut |r, writes| {
            if writes { big.remove(&r); }
            else if let Some(slot) = read.get_mut(r) { *slot = true; }
        });
        if let Some(dst) = limb { big.insert(dst); }
    });
    if args.values().any(|k| matches!(k, Kind::Record(_))) {
        borrow_fields(unit, &mut args, false);
    }
    (args, read)
}

/// Nominate the map and its identity key, including copies into call
/// arguments. This linear scan supplies no proof. Every accepted path
/// verifies the lookup and both current words independently.
pub(super) fn maps(
    ir: &super::ir::Module, unit: &Unit, hints: &mut BTreeMap<u32, Kind>, captures: bool,
) {
    let mut candidates = std::collections::BTreeSet::new();
    origins(unit, Origin::input(captures), |_, op, from| {
        let carry = match op {
            Op::GetField { dst, on, called: true, name }
                if super::native::declared_method(ir, abi::ON_MAP, name) == Some(super::Intrinsic::MapGet) => {
                    if let Some(&p) = from.get(on) { hints.insert(p, Kind::Borrowed); }
                    Some(*dst)
                }
            Op::Copy { dst, src } if candidates.contains(src) => Some(*dst),
            Op::Call { callee, args, receiver: Some(_), .. } if candidates.contains(callee) => {
                if let [key] = args.regs.as_slice() {
                    if let Some(&p) = from.get(key) { hints.insert(p, Kind::Borrowed); }
                }
                None
            }
            _ => None,
        };
        op.visit(&mut |r, written| if written { candidates.remove(&r); });
        candidates.extend(carry);
    });
}

/// A field may itself be a container, or be compared against a text
/// literal. Nominate a borrowed word instead of projecting a double.
/// This is only a prediction. A missed read, dynamic equality or owner
/// check returns to the ordinary function with every input unchanged.
fn borrow_fields(unit: &Unit, args: &mut BTreeMap<u32, Kind>, captures: bool) {
    let mut fields = BTreeMap::new();
    let mut text = std::collections::BTreeSet::new();
    origins(unit, Origin::input(captures), |_, op, from| {
        let field = match op {
            Op::GetField { dst, on, called: false, .. } => from.get(on).map(|&p| (*dst, p)),
            Op::Copy { dst, src } => fields.get(src).map(|&p| (*dst, p)),
            _ => None,
        };
        let literal = match op {
            Op::Const { dst, value: Const::Text(_) } => Some(*dst),
            Op::Copy { dst, src } if text.contains(src) => Some(*dst),
            _ => None,
        };
        let require = match op {
            Op::GetField { on, .. } | Op::GetIndex { on, .. } => fields.get(on),
            Op::Truth { src, .. } | Op::Branch { test: src, .. } | Op::BranchNil { test: src, .. } => fields.get(src),
            Op::Compare { op: crate::ir::Compare::Strict, lhs, rhs, .. }
            | Op::BranchCompare { op: crate::ir::Compare::Strict, lhs, rhs, .. } => {
                if text.contains(lhs) { fields.get(rhs) }
                else if text.contains(rhs) { fields.get(lhs) }
                else { None }
            }
            _ => None,
        };
        if let Some(&p) = require {
            if matches!(args.get(&p), Some(Kind::Record(_) | Kind::NumericFields)) { args.insert(p, Kind::Borrowed); }
        }
        op.visit(&mut |r, write| if write { fields.remove(&r); text.remove(&r); });
        if let Some((r, p)) = field { fields.insert(r, p); }
        if let Some(r) = literal { text.insert(r); }
    });
}

/// A borrowed view propagates from its use back to the caller. A
/// callable propagates from the argument to its use, including cases
/// where a parameter is forwarded through another function. Neither is
/// a proof. The actual view or retained closure is checked at runtime.
pub(super) fn forward_parameters(a: &mut Analysis<'_>) {
    let mut callers = BTreeMap::<_, Vec<_>>::new();
    let mut callees = BTreeMap::<_, Vec<_>>::new();
    let mut callbacks = Vec::new();
    let mut properties = BTreeMap::<Vec<u8>, Option<u32>>::new();
    let mut work = Vec::new();
    for (i, hints) in a.parameters.iter().enumerate() {
        for (&p, &k) in hints {
            let nomination = match k {
                Kind::Packed if a.packed => k,
                // Resolve the nested field sites inside the callee, using
                // its own instruction numbers and only on the chosen path.
                Kind::Record(_) => Kind::NumericFields,
                Kind::Borrowed => k,
                _ => continue,
            };
            work.push(((i, p), nomination));
        }
    }
    for i in 0..a.facts.len() {
        let unit = a.unit(i as u32);
        if !unit.code.iter().any(|op| matches!(op.op, Op::Call { .. } | Op::New { kind: abi::OBJECT, .. }
            | Op::SetField { .. })) { continue; }
        let Ok(flow) = a.flow(i as u32, None) else { continue };
        origins(unit, Origin::Parameter, |pc, op, from| {
            let Some(regs) = flow.states.get(&pc) else { return };
            // A function can be exported under a different property, or
            // share its name with unrelated local functions. Prefer an
            // observed association. Never treat it as an immutable binding.
            let mut field = |name: &[u8], r: usize| {
                let Some(&(Kind::Func(n) | Kind::Method(n))) = regs.get(&(r as u32)) else { return };
                properties.entry(name.to_vec()).and_modify(|f| {
                    if *f != Some(n) { *f = None; }
                }).or_insert(Some(n));
            };
            match op {
                Op::SetField { name: Const::Text(key), src, .. } => field(key, *src),
                Op::New { kind: abi::OBJECT, items, .. } => for pair in items.chunks_exact(2) {
                    let Some(&Kind::Name(at)) = regs.get(&(pair[0] as u32)) else { continue };
                    if let Op::Const { value: Const::Text(name), .. } = &unit.code[at].op {
                        field(name, pair[1]);
                    }
                },
                _ => {}
            }
            let Op::Call { callee, args, receiver, .. } = op else { return };
            if args.open { return; }
            let Some(&(Kind::Func(child) | Kind::Method(child))) = regs.get(&(*callee as u32)) else { return };
            let child = child as usize;
            let passes = a.facts[child].0 & abi::METHOD_BODY != 0;
            let first = receiver.iter().filter(|_| passes);
            for (p, r) in first.chain(&args.regs).enumerate() {
                if p >= a.facts[child].1 { break; }
                let arg = (child, p as u32);
                if let Some(&param) = from.get(r) {
                    callers.entry(arg).or_default().push((i, param));
                    callees.entry((i, param)).or_default().push(arg);
                }
                if let Some(&(Kind::Func(f) | Kind::Method(f))) = regs.get(&(*r as u32)) {
                    callbacks.push((arg, f));
                }
            }
        });
    }
    for (name, value) in properties {
        if let Some(unit) = value {
            if std::env::var_os("LUMEN_VM_JIT_LOG").is_some() {
                eprintln!("[llvm] property hint {:?} = {unit}", String::from_utf8_lossy(&name));
            }
            a.methods.insert(name, unit);
        }
    }
    // No target, one target, or conflicting targets. Each argument
    // changes at most twice, including in recursive forwarding cycles.
    let mut seen = BTreeMap::new();
    while let Some((at, f)) = callbacks.pop() {
        match seen.entry(at) {
            std::collections::btree_map::Entry::Vacant(slot) => { slot.insert(Some(f)); }
            std::collections::btree_map::Entry::Occupied(mut slot) => {
                if slot.get().is_none_or(|old| old == f) { continue; }
                slot.insert(None);
            }
        }
        callbacks.extend(callees.get(&at).into_iter().flatten().map(|&next| (next, f)));
    }
    for ((i, p), f) in seen {
        if std::env::var_os("LUMEN_VM_JIT_LOG").is_some() { eprintln!("[llvm] callback hint {i}.{p} = {f:?}"); }
        if let Some(f) = f { a.callbacks.entry(i as u32).or_default().insert(p, Kind::Method(f)); }
    }
    while let Some((at, nomination)) = work.pop() {
        for &(i, param) in callers.get(&at).into_iter().flatten() {
            if let std::collections::btree_map::Entry::Vacant(slot) = a.parameters[i].entry(param) {
                slot.insert(nomination);
                work.push(((i, param), nomination));
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Read {
    Global { pc: usize },
    Field { arg: u32, pc: usize },
    Length { arg: u32, pc: usize },
    Capture { child: Option<u32>, index: u32, by_value: bool, kind: Kind },
}

impl Read {
    fn capture(a: &Analysis<'_>, unit: u32, child: Option<u32>, index: u32) -> Self {
        Self::Capture {
            child, index, by_value: a.values[unit as usize].contains(&index), kind: a.captured_input(unit, index),
        }
    }

    pub(super) fn kind(&self) -> Kind {
        match self { Self::Capture { kind, .. } => *kind, Self::Global { pc } => global_sequence(*pc), _ => Kind::Num }
    }

    pub(super) fn bind(self, from: &[u32], site: impl FnOnce(usize) -> u32) -> Input {
        match self {
            Self::Global { pc } => Input::Global { name: site(pc), kind: self.kind() },
            Self::Capture { child, index, by_value, kind } => Input::Capture { child, index, by_value, kind },
            Self::Field { arg, pc } => Input::Field { on: from[arg as usize], site: site(pc) },
            Self::Length { arg, pc } => Input::Length { on: from[arg as usize], site: site(pc) },
        }
    }
}

/// One closure to check before using any of its captures.
/// The parent, when present, is an earlier entry in this same list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Child {
    pub(super) parent: Option<u32>,
    pub(super) index: u32,
    pub(super) caller: u32,
    pub(super) unit: u32,
}

#[derive(Default, Debug, PartialEq, Eq)]
pub(super) struct Inputs {
    pub(super) order: Vec<Read>,
    /// Closure guards in parent-before-child order.
    pub(super) children: Vec<Child>,
    /// Additional scalar arguments, in the callee's capture order.
    pub(super) forwarded: BTreeMap<u32, std::ops::Range<usize>>,
    /// pc to (destination register, scalar argument after the normal arguments).
    pub(super) at: BTreeMap<usize, (u32, usize)>,
}

impl Inputs {
    pub(super) fn of(a: &Analysis<'_>, key: &Key, states: &BTreeMap<usize, Regs>) -> Result<Self, ()> {
        let mut inputs = Self::default();
        if !key.project { return Ok(inputs); }
        let unit = a.unit(key.unit);
        let mut fields = BTreeMap::new();
        let mut globals = BTreeMap::new();
        let mut cells = BTreeMap::new();
        // Read-only environments are shared by outer and nested calls.
        // Keep their signature independent of the order of the first use.
        if !key.args.iter().any(|arg| matches!(arg, Some(Kind::Record(_)))) {
            for index in 0..a.leaf_environment(key.unit) {
                cells.insert(index, inputs.order.len());
                inputs.order.push(Read::capture(a, key.unit, None, index));
            }
        }
        let mut expected = BTreeMap::new();
        let mut children = BTreeMap::new();
        for (&pc, regs) in states {
            let (dst, read) = match &unit.code[pc].op {
                Op::GetGlobal { dst, name: Const::Text(name), .. } => {
                    let Some(&load) = a.indexed_globals[key.unit as usize].get(name) else { continue };
                    let id = *globals.entry(load).or_insert_with(|| {
                        inputs.order.push(Read::Global { pc: load });
                        inputs.order.len() - 1
                    });
                    inputs.at.insert(pc, (*dst as u32, id));
                    continue;
                }
                Op::Call { callee, .. } => {
                    if let Some(target @ Kind::Child { index, .. }) = regs.get(&(*callee as u32)).copied() {
                        let acts = a.acts_at(key.unit, pc);
                        let [super::Act::Call { args, receiver, .. }] = acts.as_slice() else { return Err(()) };
                        let rules = a.ir.rules_at(unit, pc);
                        let (nested, _) = a.nested_key(rules, target, regs, args, *receiver).ok_or(())?;
                        children.entry(index).or_insert_with(Vec::new).push(nested);
                    }
                    continue;
                }
                Op::GetField { dst, on, called: false, name: Const::Text(name) } => {
                    let (arg, read) = match regs.get(&(*on as u32)) {
                        Some(&Kind::Record(arg)) => (arg, Read::Field { arg, pc }),
                        Some(Kind::Packed) => {
                            let mut replaced = false;
                            if *on >= unit.params || key.args.get(*on) != Some(&Some(Kind::Packed)) { return Err(()); }
                            for inst in &unit.code { inst.op.visit(&mut |r, w| replaced |= w && r == *on); }
                            if replaced { return Err(()); }
                            let arg = *on as u32;
                            (arg, Read::Length { arg, pc })
                        }
                        _ => continue,
                    };
                    // Identical immutable reads use the same guarded slot.
                    let rules = a.ir.rules_at(unit, pc);
                    let id = *fields.entry((arg, rules.0, name.as_slice())).or_insert_with(|| {
                        inputs.order.push(read);
                        inputs.order.len() - 1
                    });
                    inputs.at.insert(pc, (*dst as u32, id));
                    continue;
                }
                Op::GetCapture { dst, index } if a.values[key.unit as usize].contains(&(*index as u32)) =>
                    (*dst, *index as u32),
                Op::GetCapturedCell { dst, index } if a.upvalues.get(&(key.unit, *index as u32)) != Some(&key.unit) =>
                    (*dst, *index as u32),
                Op::GetStatic { dst, index, .. } if a.upvalues.get(&(key.unit, (*index | STATIC) as u32)) != Some(&key.unit) =>
                    (*dst, (*index | STATIC) as u32),
                Op::GetCell { dst, cell, .. } => {
                    let Some(&Kind::Outer(index)) = regs.get(&(*cell as u32)) else { continue };
                    (*dst, index)
                }
                _ => continue,
            };
            if read < STATIC as u32 && read as usize >= unit.captures { return Err(()); }
            // Reads of the private accumulator use its current SSA value.
            if matches!(&a.staged[key.unit as usize], Some((Location::Capture(i), _)) if *i == read) {
                continue;
            }
            if let Kind::Child { index, unit } = a.captured_input(key.unit, read) {
                expected.insert(index, unit);
                continue;
            }
            let id = *cells.entry(read).or_insert_with(|| {
                inputs.order.push(Read::capture(a, key.unit, None, read));
                inputs.order.len() - 1
            });
            inputs.at.insert(pc, (dst as u32, id));
        }
        // An uncalled closure still needs an identity proof if a branch
        // inspects it. An absent guard rejects this whole specialization.
        for (index, unit) in expected {
            let calls = children.get(&index).ok_or(())?;
            let next = &calls[0];
            if next.unit != unit { return Err(()); }
            let owner = inputs.children.len() as u32;
            inputs.children.push(Child { parent: None, index, caller: key.unit, unit });
            if !next.project { continue; }
            let start = inputs.order.len();
            // The solver revisits this caller whenever the callee learns
            // another guard or read. A cycle grows past the same limit as
            // any other oversized environment and stays on the slow path.
            if let Some(plan) = a.environments.get(next) {
                for other in &calls[1..] {
                    if other.unit != unit || !other.project { return Err(()); }
                    if let Some(p) = a.environments.get(other) {
                        if p.order != plan.order || p.children != plan.children { return Err(()); }
                    }
                }
                let base = inputs.children.len() as u32;
                let rebase = |parent: Option<u32>| Some(parent.map_or(owner, |i| base + i));
                for child in &plan.children {
                    inputs.children.push(Child { parent: rebase(child.parent), ..*child });
                }
                for &read in &plan.order {
                    // A field projection needs a tagged register of the
                    // outer caller. Only cells can come from this owner.
                    let Read::Capture { child, index, by_value, kind } = read else { return Err(()) };
                    inputs.order.push(Read::Capture { child: rebase(child), index, by_value, kind });
                }
            }
            inputs.forwarded.insert(index, start..inputs.order.len());
            if inputs.order.len() + inputs.children.len() > MAX_ARGS { return Err(()); }
        }
        if inputs.order.len() + inputs.children.len() > MAX_ARGS { return Err(()); }
        Ok(inputs)
    }
}
