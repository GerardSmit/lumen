//! Copy immutable bindings into the closure's own upvalue slots.
//! The closure itself is fresh and may escape. Copying an object keeps
//! its identity and mutations visible. No managed frame addresses escape.
use crate::ir::{self, Capture, Compare, Const, FuncId, Function, Intrinsic, Module, Op, Reg, Rules};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
struct Slots {
    sites: usize,
    exposed: BTreeSet<usize>,
    direct: BTreeSet<usize>,
}

/// Only a closed managed program can rule out other ways to construct
/// the child or to inspect its upvalues. Run after checking all indexes
/// and before inferring types, deciding ownership or planning twins.
pub(super) fn promote(m: &mut Module) {
    // All callers must normalize an omitted or HOLE argument to NIL.
    // The calling operation may select rules other than the callee's.
    if m.rule_sets().iter().any(|r| r.has(Rules::HOLE_PARAMETERS))
        || m.mentions_intrinsic(|id| id == Intrinsic::FunctionParts) { return; }

    let mut slots: Vec<_> = m.functions.iter().map(|_| Slots::default()).collect();
    for &u in m.init.iter().chain(m.exports.iter().map(|e| &e.1)) { slots[u].sites += 1; }
    let mut forwarded = Vec::new();
    for (u, f) in m.functions.iter().enumerate() {
        // A separate construction with no upvalues, or default tuples
        // read by argument binding, would also observe this layout.
        if f.traits.defaults_captured || f.traits.named_defaults_captured { slots[u].sites += 1; }
        for inst in &f.code {
            match &inst.op {
                Op::Closure { function, captures, .. } => {
                    slots[*function].sites += 1;
                    for (child, c) in captures.iter().enumerate() {
                        if let Capture::Outer(i) = c { forwarded.push(((u, *i), (*function, child))); }
                    }
                }
                Op::GetCapture { index, .. } | Op::SetCapturedCell { index, .. } => {
                    slots[u].exposed.insert(*index);
                }
                Op::CaptureOf { function, index, .. } => {
                    slots[*function].exposed.insert(*index);
                }
                _ => {}
            }
        }
    }
    // Forwarding an outer binding observes no identity by itself. A
    // raw read, write or second construction anywhere below it does.
    // Propagate these exclusions back before changing any register.
    let mut parents = BTreeMap::new();
    let mut children = BTreeMap::<_, Vec<_>>::new();
    let mut exposed = Vec::new();
    for (from, to) in forwarded {
        if slots[to.0].sites != 1 || slots[to.0].exposed.contains(&to.1) { exposed.push(from); }
        parents.insert(to, from);
        children.entry(from).or_default().push(to);
    }
    while let Some(at) = exposed.pop() {
        if slots[at.0].exposed.insert(at.1) {
            if let Some(&next) = parents.get(&at) { exposed.push(next); }
        }
    }
    for f in &mut m.functions { creator(f, &mut slots); }
    // A selected root and all its forwarding descendants must use
    // the same representation, including through a pass-through parent.
    let mut work: Vec<_> = slots.iter().enumerate()
        .flat_map(|(u, s)| s.direct.iter().map(move |&i| (u, i))).collect();
    while let Some(at) = work.pop() {
        for &next in children.get(&at).into_iter().flatten() {
            if slots[next.0].direct.insert(next.1) { work.push(next); }
        }
    }
    for (f, s) in m.functions.iter_mut().zip(slots) {
        if s.direct.is_empty() { continue; }
        for inst in &mut f.code {
            if let Op::GetCapturedCell { dst, index } = inst.op {
                if s.direct.contains(&index) { inst.op = Op::GetCapture { dst, index }; }
            }
        }
        for index in s.direct {
            if let Some(c) = f.captured.get_mut(index) { c.cell = false; }
        }
    }
}

struct LocalCell {
    birth: usize,
    /// An empty local can receive one initializer before publication.
    empty: bool,
    checks: Vec<usize>,
    users: Vec<(FuncId, usize)>,
}

/// A non-parameter source may itself contain the uninitialized marker.
/// When the first operation after the definition is a checked read,
/// retain that exact check. No closure observes the raw marker and
/// reading it still fails at the original instruction, before its copy.
fn checked_init(
    f: &Function, pc: usize, cell: Reg, src: Reg, params: &BTreeSet<Reg>, targets: &BTreeSet<usize>,
) -> Option<Option<usize>> {
    if params.contains(&src) { return Some(None); }
    // A successful closure construction always produces a reference.
    // A jump directly to the assignment could supply a different word.
    if pc > 0 && !targets.contains(&pc)
        && matches!(f.code[pc - 1].op, Op::Closure { dst, .. } if dst == src) {
        return Some(None);
    }
    if f.regs >= u16::MAX as usize { return None; }
    match f.code.get(pc + 1)?.op {
        Op::GetCell { cell: from, dst, unset: false } if from == cell && dst != cell => Some(Some(pc + 1)),
        _ => None,
    }
}

/// A cell read raises MISSING_NAME, unlike a named CheckSet. Use the
/// ordinary strict tag test and failure instruction so handlers, type
/// inference and all lowerings see the same control flow.
fn retain_checks(f: &mut Function, checks: &BTreeSet<usize>) {
    if checks.is_empty() { return; }
    let hole = f.regs;
    f.regs += 1;
    let mut places = Vec::with_capacity(f.code.len() + 1);
    let mut code = Vec::with_capacity(f.code.len() + 3 * checks.len());
    for (pc, inst) in std::mem::take(&mut f.code).into_iter().enumerate() {
        places.push(code.len());
        if checks.contains(&pc) {
            let Op::Copy { src, .. } = inst.op else { unreachable!() };
            let at = |op| ir::Inst { op, at: inst.at, rules: inst.rules };
            code.push(at(Op::Const { dst: hole, value: Const::Hole }));
            code.push(at(Op::BranchCompare { op: Compare::Strict, lhs: src, rhs: hole, when: false, to: pc }));
            code.push(at(Op::Fail { code: crate::aot_abi::dynamic::MISSING_NAME }));
        }
        code.push(inst);
    }
    places.push(code.len());
    f.code = code;
    ir::fit::moved(f, &places);
    // Existing jumps must enter before the check. Only its own success
    // branch skips the failure and continues at the original read.
    for &pc in checks {
        let start = places[pc];
        *f.code[start + 1].op.target_mut().unwrap() = start + 3;
    }
}

fn creator(f: &mut Function, slots: &mut [Slots]) {
    let traits = f.traits;
    if traits.generator || traits.asynchronous || traits.marks_missing || traits.collects_named
        || traits.defaults_captured || traits.named_defaults_captured || f.frame_handler.is_some()
        || f.defaults.iter().any(Option::is_some) { return; }

    if !f.code.iter().any(|i| matches!(i.op, Op::NewCell { .. })) { return; }
    // A parameter remains present if every assignment to it also
    // produces a present value. A checked default loaded from a cell
    // is one such assignment. Unknown stores invalidate this proof.
    let mut params: BTreeSet<_> = (0..f.params).collect();
    let mut loops = Vec::new();
    let mut targets = BTreeSet::new();
    for (pc, i) in f.code.iter().enumerate() {
        if matches!(i.op, Op::Enter { .. }) { return; }
        if let Some(to) = i.op.target() {
            if to <= pc { loops.push(to..=pc); }
            targets.insert(to);
        }
        if !matches!(i.op, Op::GetCapturedCell { .. } | Op::GetCell { unset: false, .. }) {
            i.op.visit(&mut |r, write| if write { params.remove(&r); });
        }
    }

    let mut cells: BTreeMap<Reg, LocalCell> = BTreeMap::new();
    let mut forward = 0;
    for (pc, inst) in f.code.iter().enumerate() {
        if let Some(to) = inst.op.target() { forward = forward.max(to); }
        match &inst.op {
            Op::NewCell { dst, src } => {
                cells.remove(src);
                cells.remove(dst);
                // No entry skips this definition or re-enters it. The
                // same physical register can have earlier unrelated uses.
                if *dst < f.params || *dst == *src || forward > pc || loops.iter().any(|l| l.contains(&pc)) { continue; }
                let constant = pc.checked_sub(1).filter(|_| !targets.contains(&pc)).and_then(|prev| {
                    match &f.code[prev].op {
                        Op::Const { dst, value } if *dst == *src && !matches!(value, Const::Hole) => Some(value),
                        _ => None,
                    }
                });
                let empty = matches!(constant, Some(Const::Nil));
                let check = if constant.is_some() { None } else {
                    let Some(check) = checked_init(f, pc, *dst, *src, &params, &targets) else { continue };
                    check
                };
                cells.insert(*dst, LocalCell { birth: pc, empty, checks: check.into_iter().collect(), users: Vec::new() });
            }
            Op::SetCell { cell, src } => {
                cells.remove(src);
                let Some(c) = cells.get_mut(cell) else { continue };
                if !c.empty || !c.users.is_empty() || loops.iter().any(|l| l.contains(&pc)) {
                    cells.remove(cell);
                    continue;
                }
                let Some(check) = checked_init(f, pc, *cell, *src, &params, &targets) else {
                    cells.remove(cell);
                    continue;
                };
                c.empty = false;
                c.checks.extend(check);
            }
            Op::GetCell { dst, .. } => { cells.remove(dst); }
            Op::Closure { dst, function, captures } => {
                cells.remove(dst);
                let child = &slots[*function];
                for (i, c) in captures.iter().enumerate() {
                    let Capture::Reg(r) = c else { continue };
                    if child.sites != 1 || child.exposed.contains(&i) { cells.remove(r); }
                    else if let Some(c) = cells.get_mut(r) { c.users.push((*function, i)); }
                }
            }
            // Reject aliases, releases, unknown writes and raw reads.
            op => op.visit(&mut |r, _| { cells.remove(&r); }),
        }
    }
    cells.retain(|_, c| !c.users.is_empty());
    if cells.is_empty() { return; }
    let mut checks = BTreeSet::new();
    for c in cells.values() {
        for &(u, i) in &c.users { slots[u].direct.insert(i); }
        checks.extend(c.checks.iter().copied());
    }
    for (pc, inst) in f.code.iter_mut().enumerate() {
        let active = |r| cells.get(&r).is_some_and(|c| c.birth <= pc);
        match inst.op {
            Op::NewCell { dst, src } if active(dst) => inst.op = Op::Copy { dst, src },
            Op::SetCell { cell, src } if active(cell) => inst.op = Op::Copy { dst: cell, src },
            Op::GetCell { dst, cell, .. } if active(cell) => inst.op = Op::Copy { dst, src: cell },
            _ => {}
        }
    }
    retain_checks(f, &checks);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{Builder, Global};

    fn sample() -> Module {
        let mut f = Builder::new("factory", 1);
        let (cell, read, child) = (f.reg(), f.reg(), f.reg());
        f.emit(Op::NewCell { dst: cell, src: 0 });
        f.emit(Op::GetCell { dst: read, cell, unset: false });
        f.emit(Op::Closure { dst: child, function: 1, captures: vec![Capture::Reg(cell)] });
        f.ret([child]);

        let mut g = Builder::new("read", 0);
        g.function().captures = 1;
        let dst = g.reg();
        g.emit(Op::GetCapturedCell { dst, index: 0 });
        g.ret([dst]);
        Module { functions: vec![f.finish().unwrap(), g.finish().unwrap()], init: vec![0], ..Default::default() }
    }

    fn unchanged(mut m: Module) {
        let before = format!("{m}");
        promote(&mut m);
        assert_eq!(format!("{m}"), before);
    }

    #[test]
    fn escaped_readers_keep_their_own_snapshot_and_fresh_closure() {
        let mut m = sample();
        let other = m.functions[1].clone();
        m.functions.push(other);
        let code = &mut m.functions[0].code;
        let mut sibling = code[2].clone();
        sibling.op = Op::Closure { dst: 2, function: 2, captures: vec![Capture::Reg(1)] };
        code.insert(3, sibling);
        code[4].op = Op::Return { values: [2, 3].into() };
        promote(&mut m);
        let code = &m.functions[0].code;
        assert_eq!(code[0].op, Op::Copy { dst: 1, src: 0 });
        assert_eq!(code[1].op, Op::Copy { dst: 2, src: 1 });
        for i in [1, 2] {
            assert!(matches!(code[i + 1].op, Op::Closure { function, .. } if function == i));
            assert_eq!(m.functions[i].code[0].op, Op::GetCapture { dst: 0, index: 0 });
        }
    }

    #[test]
    fn keep_cells_for_aliases_writes_reentry_and_alternate_sites() {
        for op in [
            Op::Copy { dst: 2, src: 1 }, Op::SetCell { cell: 1, src: 0 },
            Op::Clear { first: 1, count: 2 }, Op::Jump { to: 0 },
        ] {
            let mut m = sample();
            m.functions[0].code[1].op = op;
            unchanged(m);
        }
        for op in [
            Op::SetCapturedCell { index: 0, src: 0 },
            Op::GetCapture { dst: 0, index: 0 },
        ] {
            let mut m = sample();
            let leaf = m.functions[1].clone();
            m.functions.push(leaf);
            m.functions[1].code[0].op = op;
            unchanged(m);
        }
        let mut m = sample();
        m.exports.push(("also".into(), 1));
        unchanged(m);
        let mut m = sample();
        let second = m.functions[0].clone();
        m.functions.push(second);
        unchanged(m);
    }

    #[test]
    fn outer_forwards_through_unique_constructors_only_to_checked_readers() {
        let mut m = sample();
        let leaf = m.functions[1].clone();
        m.functions.push(leaf);
        m.functions[1].code[0].op = Op::Closure { dst: 0, function: 2, captures: vec![Capture::Outer(0)] };
        for op in [Op::SetCapturedCell { index: 0, src: 0 }, Op::GetCapture { dst: 0, index: 0 }] {
            let mut exposed = m.clone();
            exposed.functions[2].code[0].op = op;
            unchanged(exposed);
        }
        let mut other = m.clone();
        other.exports.push(("leaf".into(), 2));
        unchanged(other);
        promote(&mut m);
        assert!(matches!(m.functions[0].code[0].op, Op::Copy { .. }));
        assert_eq!(m.functions[2].code[0].op, Op::GetCapture { dst: 0, index: 0 });
    }

    #[test]
    fn a_fresh_closure_initializer_must_dominate_the_assignment() {
        let mut m = local(Const::Hole, false, false);
        let mut leaf = Builder::new("leaf", 1);
        leaf.ret([0]);
        m.functions.push(leaf.finish().unwrap());
        let code = &mut m.functions[0].code;
        let dst = match code[2].op { Op::Const { dst, .. } => dst, _ => unreachable!() };
        code[2].op = Op::Closure { dst, function: 2, captures: vec![] };
        let mut bypass = m.clone();
        let code = &mut bypass.functions[0].code;
        let mut skip = code[2].clone();
        skip.op = Op::Branch { test: 0, when: true, to: 4 };
        code.insert(2, skip);
        unchanged(bypass);
        promote(&mut m);
        assert!(matches!(m.functions[0].code[1].op, Op::Copy { .. }));
        assert!(matches!(m.functions[1].code[0].op, Op::GetCapture { .. }));
    }

    fn local(value: Const, checked: bool, late: bool) -> Module {
        let mut m = sample();
        let mut f = Builder::new("factory", 1);
        let (initial, cell, item, read, child) = (f.reg(), f.reg(), f.reg(), f.reg(), f.reg());
        f.constant(initial, Const::Nil);
        f.emit(Op::NewCell { dst: cell, src: initial });
        f.constant(item, value);
        f.emit(Op::SetCell { cell, src: item });
        f.emit(Op::GetCell { dst: read, cell, unset: !checked });
        f.emit(Op::Closure { dst: child, function: 1, captures: vec![Capture::Reg(cell)] });
        if late { f.emit(Op::SetCell { cell, src: 0 }); }
        f.ret([child]);
        m.functions[0] = f.finish().unwrap();
        m
    }

    #[test]
    fn initialized_local_keeps_a_dynamic_missing_name_check_before_the_first_read() {
        let mut m = local(Const::Hole, true, false);
        promote(&mut m);
        let f = &m.functions[0];
        let hole = f.regs - 1;
        assert_eq!(f.code[1].op, Op::Copy { dst: 2, src: 1 });
        assert_eq!(f.code[3].op, Op::Copy { dst: 2, src: 3 });
        assert_eq!(f.code[4].op, Op::Const { dst: hole, value: Const::Hole });
        assert_eq!(f.code[5].op, Op::BranchCompare {
            op: Compare::Strict, lhs: 2, rhs: hole, when: false, to: 7,
        });
        assert_eq!(f.code[6].op, Op::Fail { code: crate::aot_abi::dynamic::MISSING_NAME });
        assert_eq!(f.code[7].op, Op::Copy { dst: 4, src: 2 });
        assert!(matches!(m.functions[1].code[0].op, Op::GetCapture { index: 0, .. }));
    }

    #[test]
    fn a_partial_initializer_or_a_store_after_publication_keeps_the_shared_cell() {
        unchanged(local(Const::Hole, false, false));
        unchanged(local(Const::Num(2.0), true, true));
        let mut skip = local(Const::Num(2.0), true, false);
        skip.functions[0].code[0].op = Op::Branch { test: 0, when: true, to: 3 };
        unchanged(skip);
        let mut looped = local(Const::Num(2.0), true, false);
        looped.functions[0].code[6].op = Op::Jump { to: 3 };
        unchanged(looped);
        let mut raw = local(Const::Num(2.0), true, false);
        raw.functions[0].code[4].op = Op::Copy { dst: 4, src: 2 };
        unchanged(raw);
    }

    #[test]
    fn an_existing_target_enters_the_check_and_a_later_jump_stays_past_it() {
        let mut m = local(Const::Num(2.0), true, false);
        m.functions[0].code[2].op = Op::Branch { test: 0, when: false, to: 4 };
        promote(&mut m);
        let f = &m.functions[0];
        assert_eq!(f.code[2].op.target(), Some(4));
        assert_eq!(f.code[5].op.target(), Some(7));
        assert!(matches!(f.code[4].op, Op::Const { value: Const::Hole, .. }));
    }

    #[test]
    fn keep_hole_checks_and_reflective_cell_identity() {
        let mut m = sample();
        m.functions[0].traits.marks_missing = true;
        unchanged(m);
        let mut m = sample();
        m.functions[1].code[0].rules = Some(Rules::HOLE_PARAMETERS);
        unchanged(m);
        let mut m = sample();
        m.functions[0].defaults = vec![Some(Const::Hole)];
        unchanged(m);
        let mut m = sample();
        let reflection = Const::Tuple(vec![Const::Native(Intrinsic::FunctionParts)]);
        m.library.globals.push(("api".into(), Global::Library(vec![("inspect".into(), Global::Value(reflection))])));
        unchanged(m);
        let mut m = sample();
        m.functions[0].code[1].op = Op::library(2, Intrinsic::FunctionParts, [0]);
        unchanged(m);
    }
}
