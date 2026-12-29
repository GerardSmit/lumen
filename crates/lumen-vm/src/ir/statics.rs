//! Gives the variables of code that runs once a place of their own.
//!
//! A closure finds a captured variable through its captures and the cell there. The body of a program and what it calls
//! once make one cell for each of their variables in a whole run, so that cell need not be found: it becomes a
//! static, a word at a fixed place, and no function captures it. What captured nothing else captures nothing.
//!
//! Every instance of the program has statics of its own. They hold HOLE until something is stored, as a cell does that
//! was made before its variable got a value, and keep what they hold until the program ends.
//!
//! Only variables qualify that nothing but the operations on variables touches (`ir/settled.rs`). Where their
//! function stores one value for good, it also keeps it in a register, which its own reads use from there on.
use super::inline::Holes;
use super::live::{entered, pads, Ends};
use super::settled::{self, Settled};
use super::{specialize::looped, splice::replace, Capture, Flow, FuncId, Function, Module, Op, Reg, Results, Rules};
use std::collections::{BTreeMap, BTreeSet};

/// They are read with the registers of the program, whose number is limited.
const MOST: usize = crate::aot_abi::dynamic::STATICS as usize;

struct Variable {
    index: usize,
    /// The operation that makes its cell does nothing anybody sees.
    unseen: bool,
    /// Nobody finds it without a value.
    full: bool,
    /// It gets one value, and nobody finds anything else in it but a hole.
    once: bool,
    /// In this function, from this instruction on, the register that the cell was made in holds the value. Other
    /// functions can have the cell in a register, too, but never the value.
    kept: Option<(FuncId, Reg, usize)>,
}

impl Variable {
    fn keeps(&self, id: FuncId, cell: Reg, pc: usize) -> bool { self.kept == Some((id, cell, pc)) }
    fn has(&self, id: FuncId, cell: Reg, pc: usize) -> bool { self.kept.is_some_and(|(home, r, at)| (home, r) == (id, cell) && at < pc) }
}

pub(crate) fn module(m: &mut Module) -> Result<(), String> {
    let makes = |f: &Function| f.code.iter().any(|i| matches!(i.op, Op::NewCell { .. }));
    if m.statics != 0 || !m.functions.iter().any(makes) { return Ok(()); }
    let settled = settled::module(m);
    let all = variables(m, &settled);
    if all.is_empty() { return Ok(()); }
    m.statics = all.len();
    // The new number of every capture that stays.
    let places: Vec<Vec<Option<usize>>> = m.functions.iter().enumerate().map(|(id, f)| {
        let mut next = 0;
        (0..f.captures).map(|i| {
            if settled.shared(id, i).is_some_and(|v| all.contains_key(&v)) { return None; }
            next += 1;
            Some(next - 1)
        }).collect()
    }).collect();
    for (id, f) in m.functions.iter_mut().enumerate() { function(f, id, &settled, &all, &places); }
    super::verify::module(m).map_err(|why| format!("after giving variables a place: {why}"))
}

/// The variables that get a place, by their number in `settled`.
fn variables(m: &Module, settled: &Settled) -> BTreeMap<usize, Variable> {
    let once = once(m, settled);
    let runs_once = |id: FuncId, pc: usize| once.get(&id).is_some_and(|again| !again[pc]);
    let mut births: BTreeMap<usize, Vec<(FuncId, Reg, usize)>> = BTreeMap::new();
    let mut stores: BTreeMap<usize, Vec<(FuncId, usize, Reg)>> = BTreeMap::new();
    let mut emptied = BTreeSet::new();
    for (id, f) in m.functions.iter().enumerate() {
        for (pc, i) in f.code.iter().enumerate() {
            let (variable, src) = match i.op {
                Op::NewCell { dst, src } => (settled.shared_register(id, dst), src),
                Op::SetCell { cell, src } => (settled.shared_register(id, cell), src),
                Op::SetCapturedCell { index, src } => (settled.shared(id, index), src),
                _ => continue,
            };
            let Some(variable) = variable else { continue };
            let birth = match i.op { Op::NewCell { dst, .. } => Some(dst), _ => None };
            if let Some(r) = birth { births.entry(variable).or_default().push((id, r, pc)); }
            if !settled.empties(id, pc) { stores.entry(variable).or_default().push((id, pc, src)); }
            else if birth.is_none() { emptied.insert(variable); }
        }
    }
    // A call can pass a hole for a parameter.
    let passes = m.rule_sets().iter().any(|r| r.has(Rules::HOLE_PARAMETERS));
    let mut open: BTreeMap<FuncId, Holes> = BTreeMap::new();
    let mut out = BTreeMap::new();
    for (variable, births) in births {
        let [(home, r, birth)] = births[..] else { continue };
        let f = &m.functions[home];
        if !runs_once(home, birth) || out.len() == MOST { continue; }
        let stores = stores.get(&variable).map_or(&[][..], Vec::as_slice);
        let present = stores.iter().all(|&(id, pc, src)| {
            let g = &m.functions[id];
            !(passes && src < g.params) && !open.entry(id).or_insert_with(|| Holes::of(g)).at(g, pc, src)
        });
        let single = match stores {
            &[(id, pc, _)] if runs_once(id, pc) && !emptied.contains(&variable) => Some((id, pc)),
            _ => None,
        };
        // The store can go through another register with the cell.
        let here = |pc: usize| matches!(f.code[pc].op, Op::NewCell { dst: cell, .. } | Op::SetCell { cell, .. } if cell == r);
        let empty = settled.empties(home, birth);
        let unseen = empty && (settled.filled(home, birth)
            || first(f, birth, r).is_some_and(|pc| runs_once(home, pc) && !settled.empties(home, pc) && follows(f, birth, pc)));
        // One that starts with NIL is not only found without a value, but also with another one.
        let nil = empty && !unseen && settled.cell_register(home, r).is_none();
        out.insert(variable, Variable {
            index: out.len(),
            unseen,
            full: present && (!empty || unseen) && !emptied.contains(&variable),
            once: single.is_some() && !nil,
            kept: single.filter(|&(id, pc)| present && id == home && here(pc) && follows(f, birth, pc) && !cleared(f, r)).map(|(_, pc)| (home, r, pc)),
        });
    }
    out
}

/// The store that is the first to do anything with the cell in `r` after it was made at `birth`.
fn first(f: &Function, birth: usize, r: Reg) -> Option<usize> {
    let touches = |op: &Op| { let mut found = false; op.visit(&mut |x, _| found |= x == r); found };
    let pc = (birth + 1..f.code.len()).find(|&pc| touches(&f.code[pc].op))?;
    matches!(f.code[pc].op, Op::SetCell { cell, src } if cell == r && src != r).then_some(pc)
}

/// Whether control that comes from `birth` to anything behind `pc` ran the instruction there.
fn follows(f: &Function, birth: usize, pc: usize) -> bool {
    pc >= birth && f.frame_handler.is_none() && !f.code[..pc].iter().any(|i| matches!(i.op, Op::Enter { handler, .. } if handler > pc))
        && !f.code[birth..pc].iter().any(|i| i.op.target().is_some_and(|to| to > pc))
}

/// The instructions that can run more than once in one activation.
fn again(f: &Function) -> Vec<bool> {
    let Ok(flow) = Flow::of(f) else { return vec![true; f.code.len()] };
    let mut out = looped(f);
    for (pc, handlers) in pads(f, &flow).iter().enumerate() {
        for &at in handlers.iter().filter(|&&at| at <= pc) { out[at..=pc].fill(true); }
    }
    out
}

/// Whether something but the operations on its variable writes the register. A copy of the cell back to it goes.
fn cleared(f: &Function, r: Reg) -> bool {
    f.code.iter().any(|i| {
        let mut written = false;
        if !matches!(i.op, Op::NewCell { .. } | Op::Copy { .. }) { i.op.visit(&mut |x, writes| written |= writes && x == r); }
        written
    })
}

/// The functions that run at most once: those that start the program, and one whose only closure such a function makes,
/// calls once and leaves to nobody. With each what [`again`] says of it.
pub(super) fn once(m: &Module, settled: &Settled) -> BTreeMap<FuncId, Vec<bool>> {
    let mut made = vec![0; m.functions.len()];
    for i in m.functions.iter().flat_map(|f| &f.code) { if let Op::Closure { function, .. } = i.op { made[function] += 1; } }
    let mut out = BTreeMap::new();
    let mut work: Vec<FuncId> = m.init.iter().copied().filter(|&id| {
        m.init.iter().filter(|&&other| other == id).count() == 1 && made[id] == 0 && !m.exports.iter().any(|e| e.1 == id)
    }).collect();
    while let Some(id) = work.pop() {
        let f = &m.functions[id];
        let again = again(f);
        let mut ends = None;
        for (pc, i) in f.code.iter().enumerate() {
            let Op::Closure { dst, function: g, .. } = i.op else { continue };
            let itself = |i: &super::Inst| matches!(i.op, Op::Running { .. });
            if made[g] != 1 || !settled.sealed(g) || again[pc] || m.functions[g].code.iter().any(itself) { continue; }
            let (ends, enters) = ends.get_or_insert_with(|| (Ends::of(f), entered(f)));
            if called(f, ends, enters, pc, dst) { work.push(g); }
        }
        out.insert(id, again);
    }
    out
}

/// Whether a call takes the closure that the instruction at `made` leaves in `r`, and nothing else ever sees it.
fn called(f: &Function, ends: &Ends, enters: &BTreeSet<usize>, made: usize, r: Reg) -> bool {
    let mut held = BTreeSet::from([r]);
    for (pc, i) in f.code.iter().enumerate().skip(made + 1) {
        if enters.contains(&pc) { return false; }
        match &i.op {
            Op::Copy { dst, src } if held.contains(src) => { held.insert(*dst); }
            Op::Call { callee, receiver, args, results } if held.contains(callee) => {
                let given = args.open || args.regs.iter().chain(receiver).any(|r| held.contains(r));
                let result = |r: Reg| matches!(*results, Results::To { first, count } if (first..first + count).contains(&r));
                // A register that a debugger shows by name does not end, but nothing behind the call reads it.
                let unread = |r: Reg| !f.code[pc + 1..].iter().any(|i| { let mut read = false; i.op.visit(&mut |x, writes| read |= !writes && x == r); read });
                return !given && held.iter().all(|&r| result(r) || ends.ends(pc, r) || unread(r));
            }
            op => {
                let mut read = false;
                op.visit(&mut |r, writes| read |= !writes && held.contains(&r));
                if read || op.ends() || op.target().is_some() || matches!(op, Op::Enter { .. }) { return false; }
                op.visit(&mut |r, writes| if writes { held.remove(&r); });
            }
        }
    }
    false
}

fn function(f: &mut Function, id: FuncId, settled: &Settled, all: &BTreeMap<usize, Variable>, places: &[Vec<Option<usize>>]) {
    let place = |index: usize| places[id].get(index).copied().flatten().unwrap_or(index);
    let register = |r: Reg| settled.shared_register(id, r).and_then(|v| all.get(&v));
    let capture = |g: FuncId, index: usize| settled.shared(g, index).and_then(|v| all.get(&v));
    let read = |v: &Variable, dst: Reg, unset: bool| {
        Op::GetStatic { dst, index: v.index, unset: unset || v.full, once: v.once && (v.full || !unset) }
    };
    let touches = |op: &Op| matches!(op, Op::NewCell { .. } | Op::SetCell { .. } | Op::GetCell { .. } | Op::GetCapturedCell { .. }
        | Op::SetCapturedCell { .. } | Op::GetCapture { .. } | Op::Closure { .. } | Op::CaptureOf { .. });
    if !f.code.iter().any(|i| touches(&i.op)) && places[id].iter().all(Option::is_some) { return; }
    replace(f, |pc, op, out| {
        let op = match op {
            Op::NewCell { dst: r, src } | Op::SetCell { cell: r, src } => {
                let Some(v) = register(r) else { return out.push(op) };
                if matches!(op, Op::NewCell { .. }) && v.unseen { return; }
                let keeps = v.keeps(id, r, pc);
                if keeps { out.push(Op::Copy { dst: r, src }); }
                Op::SetStatic { index: v.index, src: if keeps { r } else { src } }
            }
            Op::GetCell { dst, cell, unset } => match register(cell) {
                Some(v) if v.has(id, cell, pc) => Op::Copy { dst, src: cell },
                Some(v) => read(v, dst, unset),
                None => op,
            },
            // The cell is in several registers, and no longer in any.
            Op::Copy { dst, .. } if register(dst).is_some() => return,
            Op::GetCapturedCell { dst, index } => match capture(id, index) {
                Some(v) => read(v, dst, false),
                None => Op::GetCapturedCell { dst, index: place(index) },
            },
            Op::SetCapturedCell { index, src } => match capture(id, index) {
                Some(v) => Op::SetStatic { index: v.index, src },
                None => Op::SetCapturedCell { index: place(index), src },
            },
            Op::GetCapture { dst, index } => Op::GetCapture { dst, index: place(index) },
            Op::Closure { dst, function, captures } => {
                let stays = captures.into_iter().enumerate().filter(|(i, _)| places[function][*i].is_some());
                let captures = stays.map(|(_, c)| match c { Capture::Outer(i) => Capture::Outer(place(i)), c => c }).collect();
                Op::Closure { dst, function, captures }
            }
            Op::CaptureOf { dst, closure, function, index, cell } => {
                // The reads and stores through this register go to the static themselves.
                if capture(function, index).is_some() { return; }
                Op::CaptureOf { dst, closure, function, index: places[function][index].unwrap_or(index), cell }
            }
            op => op,
        };
        out.push(op);
    });
    let mut at = 0;
    f.captured.retain(|_| { at += 1; places[id].get(at - 1).is_none_or(Option::is_some) });
    f.captures = places[id].iter().flatten().count();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{Args, Builder, Const};

    fn library(b: &mut Builder) {
        let f = b.reg();
        b.get_global(f, "other");
        b.call(f, f, []);
    }

    /// The program is a closure that is called where it is made. `body` writes that function, which makes closures of
    /// function 2, and `reads` what that one does with its one capture.
    fn program(body: impl FnOnce(&mut Builder), reads: impl FnOnce(&mut Builder)) -> Module {
        let mut main = Builder::new("main", 0);
        let (f, callee) = (main.reg(), main.reg());
        main.emit(Op::Closure { dst: f, function: 1, captures: vec![] });
        main.copy(callee, f);
        main.call(callee, callee, []);
        main.ret([]);
        let mut outer = Builder::new("outer", 0);
        body(&mut outer);
        outer.ret([]);
        let mut user = Builder::new("user", 1);
        user.function().captures = 1;
        reads(&mut user);
        user.ret([0]);
        Module { init: vec![0], functions: [main, outer, user].into_iter().map(|b| b.finish().unwrap()).collect(), ..Module::default() }
    }

    fn cell(b: &mut Builder, first: Const) -> (Reg, Reg) {
        let (value, cell) = (b.reg(), b.reg());
        b.constant(value, first);
        b.emit(Op::NewCell { dst: cell, src: value });
        (value, cell)
    }

    fn user(b: &mut Builder, cell: Reg) {
        let f = b.reg();
        b.emit(Op::Closure { dst: f, function: 2, captures: vec![Capture::Reg(cell)] });
        b.set_global("user", f);
    }

    fn set(b: &mut Builder, cell: Reg) {
        let value = b.reg();
        b.get_global(value, "value");
        b.emit(Op::SetCell { cell, src: value });
    }

    fn reads(b: &mut Builder) { b.emit(Op::GetCapturedCell { dst: 0, index: 0 }); }

    fn run(mut m: Module) -> Module {
        m.check().unwrap();
        module(&mut m).unwrap();
        m
    }

    /// How the user reads the variable.
    fn read(m: &Module) -> Op { m.functions[2].code[0].op.clone() }
    fn count(m: &Module, which: impl Fn(&Op) -> bool) -> usize { m.functions.iter().flat_map(|f| &f.code).filter(|i| which(&i.op)).count() }
    fn untouched(m: Module) {
        let m = run(m);
        assert_eq!((m.statics, read(&m)), (0, Op::GetCapturedCell { dst: 0, index: 0 }), "{m}");
        assert_eq!(count(&m, |op| matches!(op, Op::GetStatic { .. } | Op::SetStatic { .. })), 0);
    }

    #[test]
    fn a_variable_that_exists_once_needs_no_capture() {
        let m = run(program(|b| {
            let (_, x) = cell(b, Const::Nil);
            library(b);
            set(b, x);
            user(b, x);
            let y = b.reg();
            b.emit(Op::GetCell { dst: y, cell: x, unset: false });
            b.set_global("y", y);
        }, reads));
        assert_eq!((m.statics, m.functions[2].captures), (1, 0), "{m}");
        assert_eq!(read(&m), Op::GetStatic { dst: 0, index: 0, unset: true, once: true });
        assert!(count(&m, |op| matches!(op, Op::Closure { captures, .. } if !captures.is_empty())) == 0);
        assert!(count(&m, |op| matches!(op, Op::NewCell { .. } | Op::SetCell { .. } | Op::GetCell { .. })) == 0);
        // Its function reads its own register.
        assert_eq!((count(&m, |op| matches!(op, Op::SetStatic { .. })), count(&m, |op| matches!(op, Op::GetStatic { .. }))), (1, 1), "{m}");
        let settled = settled::module(&m);
        assert!(settled.cell(2, super::super::STATIC).is_some_and(|c| !c.hole));
    }

    #[test]
    fn a_function_that_gets_the_cell_out_of_a_closure_reads_the_place() {
        // Function 3 has the body of the user in place: the cell is in a register there, but never its value.
        let mut m = program(|b| {
            let (_, x) = cell(b, Const::Nil);
            library(b);
            set(b, x);
            user(b, x);
            let other = b.reg();
            b.emit(Op::Closure { dst: other, function: 3, captures: vec![] });
            b.set_global("other", other);
        }, reads);
        let mut other = Builder::new("other", 0);
        for _ in 0..20 { other.reg(); }
        let (f, same, x, y, end) = (other.reg(), other.reg(), other.reg(), other.reg(), other.label());
        for _ in 0..20 { other.emit(Op::Nop); }
        other.get_global(f, "user");
        other.emit(Op::IsClosure { dst: same, src: f, function: 2 });
        other.branch(same, false, end);
        other.emit(Op::CaptureOf { dst: x, closure: f, function: 2, index: 0, cell: true });
        other.emit(Op::GetCell { dst: y, cell: x, unset: false });
        other.set_global("y", y);
        other.bind(end);
        other.ret([]);
        m.functions.push(other.finish().unwrap());
        let m = run(m);
        assert_eq!(m.statics, 1, "{m}");
        assert!(m.functions[3].code.iter().any(|i| matches!(i.op, Op::GetStatic { dst, .. } if dst == y)), "{m}");
        assert!(!m.functions[3].code.iter().any(|i| matches!(i.op, Op::Copy { src, .. } if src == x)), "{m}");
    }

    #[test]
    fn a_cell_in_several_registers_is_one_variable() {
        // The store goes by the register of the cell, or by a copy of it.
        for through in [false, true] {
            let m = run(program(|b| {
                let (_, x) = cell(b, Const::Nil);
                let (same, y, z) = (b.reg(), b.reg(), b.reg());
                b.copy(same, x);
                library(b);
                set(b, if through { same } else { x });
                user(b, same);
                b.emit(Op::GetCell { dst: y, cell: same, unset: false });
                b.set_global("y", y);
                b.emit(Op::Release { src: same });
                b.emit(Op::GetCell { dst: z, cell: x, unset: false });
                b.set_global("z", z);
            }, reads));
            assert_eq!((m.statics, m.functions[2].captures), (1, 0), "{m}");
            assert_eq!(count(&m, |op| matches!(op, Op::NewCell { .. } | Op::SetCell { .. } | Op::GetCell { .. })), 0, "{m}");
            // Only the register that the store went by keeps the value.
            assert_eq!(count(&m, |op| matches!(op, Op::GetStatic { .. })), if through { 3 } else { 2 }, "{m}");
        }
        // Whoever gets the cell itself can do anything with it.
        untouched(program(|b| {
            let (_, x) = cell(b, Const::Nil);
            let same = b.reg();
            b.copy(same, x);
            user(b, x);
            b.set_global("same", same);
        }, reads));
    }

    #[test]
    fn a_capture_through_copies_reaches_the_original_cell_and_its_other_copies() {
        for escapes in [false, true] {
            let m = run(program(|b| {
                let (_, x) = cell(b, Const::Hole);
                let (first, last, other) = (b.reg(), b.reg(), b.reg());
                b.copy(first, x);
                b.copy(last, first);
                b.copy(other, x);
                set(b, other);
                user(b, last);
                if escapes { b.set_global("alias", other); }
            }, reads));
            assert_eq!(m.statics, usize::from(!escapes), "{m}");
            assert_eq!(m.functions[2].captures, usize::from(escapes), "{m}");
        }
    }

    #[test]
    fn a_register_that_loses_the_value_does_not_keep_it() {
        let m = run(program(|b| {
            let (_, x) = cell(b, Const::Nil);
            library(b);
            set(b, x);
            user(b, x);
            let y = b.reg();
            b.emit(Op::GetCell { dst: y, cell: x, unset: false });
            b.set_global("y", y);
            b.emit(Op::Release { src: x });
        }, reads));
        assert_eq!((m.statics, count(&m, |op| matches!(op, Op::GetStatic { .. }))), (1, 2), "{m}");
    }

    #[test]
    fn a_read_before_the_value_still_finds_none() {
        for (first, once) in [(Const::Hole, true), (Const::Nil, false)] {
            let m = run(program(|b| {
                let (_, x) = cell(b, first.clone());
                user(b, x);
                library(b);
                set(b, x);
            }, reads));
            assert_eq!(read(&m), Op::GetStatic { dst: 0, index: 0, unset: false, once }, "{m}");
            assert_eq!(count(&m, |op| matches!(op, Op::SetStatic { .. })), 2);
        }
        // A read that may find a hole says nothing of the next one.
        let m = run(program(|b| {
            let (_, x) = cell(b, Const::Hole);
            let y = b.reg();
            b.emit(Op::GetCell { dst: y, cell: x, unset: true });
            b.set_global("y", y);
            user(b, x);
            library(b);
            set(b, x);
        }, reads));
        assert_eq!(count(&m, |op| matches!(op, Op::GetStatic { unset: true, once: false, .. })), 1, "{m}");
    }

    #[test]
    fn a_variable_with_several_values_is_read_every_time() {
        let m = run(program(|b| {
            let (_, x) = cell(b, Const::Num(1.0));
            user(b, x);
            set(b, x);
            let y = b.reg();
            b.emit(Op::GetCell { dst: y, cell: x, unset: false });
            b.set_global("y", y);
        }, |b| {
            reads(b);
            b.emit(Op::SetCapturedCell { index: 0, src: 0 });
        }));
        assert!(matches!(read(&m), Op::GetStatic { once: false, .. }), "{m}");
        assert_eq!((count(&m, |op| matches!(op, Op::SetStatic { .. })), count(&m, |op| matches!(op, Op::GetStatic { .. }))), (3, 2));
    }

    #[test]
    fn a_store_behind_a_closed_handler_or_a_branch() {
        let with = |around: bool| run(program(|b| {
            let (value, x) = cell(b, Const::Nil);
            let (caught, end) = (b.label(), b.label());
            let error = b.reg();
            b.enter(caught, error);
            library(b);
            b.leave();
            b.jump(end);
            b.bind(caught);
            library(b);
            b.bind(end);
            let over = b.label();
            if around { b.branch(value, false, over); }
            set(b, x);
            b.bind(over);
            user(b, x);
        }, reads));
        assert_eq!(read(&with(false)), Op::GetStatic { dst: 0, index: 0, unset: true, once: true });
        assert_eq!(read(&with(true)), Op::GetStatic { dst: 0, index: 0, unset: false, once: false });
    }

    #[test]
    fn variables_with_several_cells_stay_captured() {
        // In a loop.
        untouched(program(|b| {
            let again = b.here();
            let (value, x) = cell(b, Const::Num(1.0));
            user(b, x);
            b.branch(value, true, again);
        }, reads));
        // Made in two places.
        untouched(program(|b| {
            let (value, x) = cell(b, Const::Num(1.0));
            user(b, x);
            b.emit(Op::NewCell { dst: x, src: value });
            user(b, x);
        }, reads));
        // By a function that runs more than once, or that others call.
        for more in [
            |main: &mut Vec<Op>| main.push(Op::Call { callee: 0, receiver: None, args: Args::none(), results: Results::NONE }),
            |main: &mut Vec<Op>| main.push(Op::SetGlobal { name: Const::text("f"), src: 0 }),
        ] {
            let mut m = program(|b| { let (_, x) = cell(b, Const::Num(1.0)); user(b, x); }, reads);
            let mut ops = vec![];
            more(&mut ops);
            let main = &mut m.functions[0].code;
            let at = main.len() - 1;
            let like = main[at].clone();
            for op in ops { main.insert(at, super::super::Inst { op, ..like.clone() }); }
            untouched(m);
        }
        let mut m = program(|b| { let (_, x) = cell(b, Const::Num(1.0)); user(b, x); }, reads);
        m.exports.push(("outer".into(), 1));
        untouched(m);
        // The cell itself goes elsewhere.
        untouched(program(|b| {
            let (_, x) = cell(b, Const::Num(1.0));
            user(b, x);
            b.set_global("cell", x);
        }, reads));
    }

    #[test]
    fn what_a_function_still_captures_moves_up() {
        // `outer` has one variable, `user` another for each call, and `leaf` captures both.
        let mut m = program(|b| { let (_, x) = cell(b, Const::Num(1.0)); user(b, x); }, |b| {
            let (own, leaf) = (b.reg(), b.reg());
            b.emit(Op::NewCell { dst: own, src: 0 });
            b.emit(Op::Closure { dst: leaf, function: 3, captures: vec![Capture::Outer(0), Capture::Reg(own)] });
            b.copy(0, leaf);
        });
        let mut leaf = Builder::new("leaf", 0);
        leaf.function().captures = 2;
        let r = leaf.reg();
        leaf.emit(Op::GetCapturedCell { dst: r, index: 1 });
        leaf.emit(Op::SetCapturedCell { index: 1, src: r });
        leaf.emit(Op::GetCapturedCell { dst: r, index: 0 });
        leaf.ret([r]);
        m.functions.push(leaf.finish().unwrap());
        let m = run(m);
        assert_eq!((m.statics, m.functions[2].captures, m.functions[3].captures), (1, 0, 1), "{m}");
        assert!(m.functions[2].code.iter().any(|i| matches!(&i.op, Op::Closure { captures, .. } if captures[..] == [Capture::Reg(1)])));
        let ops: Vec<_> = m.functions[3].code[..3].iter().map(|i| i.op.clone()).collect();
        assert_eq!(ops, [
            Op::GetCapturedCell { dst: 0, index: 0 }, Op::SetCapturedCell { index: 0, src: 0 }, Op::GetStatic { dst: 0, index: 0, unset: true, once: true },
        ]);
    }
}
