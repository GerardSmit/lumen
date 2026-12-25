//! Finds the captured variables that only ever hold one function.
//!
//! A variable is followed through every closure that captures it, by its cell or by its value, and through
//! the captures of those that pass it on. When all that is ever stored in it are closures of one function,
//! a call through it runs that function, whichever closure made it. It may still be unset when it is read:
//! what reads it finds the function or no function at all.
//!
//! This holds for a module that is whole: nothing else makes closures of its functions or looks into them.
use super::{Capture, Const, FuncId, Function, Intrinsic, Module, Op, Reg};
use std::collections::BTreeMap;

/// What is stored in a variable: nothing yet, closures of one function, or anything.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Held { Nothing, One(FuncId), Any }

impl Held {
    fn join(self, other: Self) -> Self {
        match (self, other) {
            (Self::Nothing, x) | (x, Self::Nothing) => x,
            (Self::One(a), Self::One(b)) if a == b => self,
            _ => Self::Any,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Place { Capture(FuncId, usize), Register(FuncId, Reg) }

#[derive(Default)]
struct Variables {
    places: BTreeMap<Place, usize>,
    parents: Vec<usize>,
    held: Vec<Held>,
    /// What the places of one variable are read and made as: a cell, a value.
    uses: Vec<[bool; 2]>,
}

impl Variables {
    fn of(&mut self, p: Place) -> usize {
        let next = self.parents.len();
        let at = *self.places.entry(p).or_insert(next);
        if at == next { self.parents.push(next); self.held.push(Held::Nothing); self.uses.push([false; 2]); }
        self.root(at)
    }

    fn root(&mut self, mut at: usize) -> usize {
        while self.parents[at] != at {
            self.parents[at] = self.parents[self.parents[at]];
            at = self.parents[at];
        }
        at
    }

    fn same(&mut self, a: Place, b: Place) {
        let (a, b) = (self.of(a), self.of(b));
        if a != b {
            self.held[a] = self.held[a].join(self.held[b]);
            for k in 0..2 { self.uses[a][k] |= self.uses[b][k]; }
            self.parents[b] = a;
        }
    }

    fn uses(&mut self, p: Place, cell: bool) {
        let at = self.of(p);
        self.uses[at][usize::from(cell)] = true;
    }

    fn hold(&mut self, p: Place, what: Held) {
        let at = self.of(p);
        self.held[at] = self.held[at].join(what);
    }
}

/// The functions that captured variables hold: `functions[f][i]` for the capture `i` of the function `f`.
#[derive(Default, Clone, Debug)]
pub struct Settled { functions: Vec<Vec<Option<FuncId>>>, registers: BTreeMap<(FuncId, Reg), FuncId> }

impl Settled {
    /// The function that the capture `index` of `f` holds once it is set.
    pub fn capture(&self, f: FuncId, index: usize) -> Option<FuncId> { *self.functions.get(f)?.get(index)? }

    /// The function that the cell in the register `r` of `f` holds once it is set, or the register itself where
    /// closures capture its value.
    pub fn register(&self, f: FuncId, r: Reg) -> Option<FuncId> { self.registers.get(&(f, r)).copied() }
}

/// What `src` holds before `pc`, from the instructions that led there without a jump.
fn stored(f: &Function, jumped: &[bool], pc: usize, mut src: Reg) -> Held {
    let mut at = pc;
    while at > 0 && !jumped[at] {
        at -= 1;
        let op = &f.code[at].op;
        match op {
            Op::Closure { dst, function, .. } if *dst == src => return Held::One(*function),
            Op::Const { dst, value: Const::Nil | Const::Hole } if *dst == src => return Held::Nothing,
            Op::Copy { dst, src: from } if *dst == src => { src = *from; continue; }
            _ => {}
        }
        if op.ends() { return Held::Any; }
        let mut written = false;
        op.visit(&mut |r, writes| written |= writes && r == src);
        if written { return Held::Any; }
    }
    Held::Any
}

pub fn module(m: &Module) -> Settled {
    if m.mentions_intrinsic(|id| id == Intrinsic::FunctionParts) { return Settled::default(); }
    let mut all = Variables::default();
    // Those that something else makes closures of.
    let mut open: Vec<FuncId> = m.init.iter().copied().chain(m.exports.iter().map(|e| e.1)).collect();
    for (id, f) in m.functions.iter().enumerate() {
        if f.traits.elsewhere || f.traits.defaults_captured || f.traits.named_defaults_captured { open.push(id); }
        let mut jumped = vec![false; f.code.len() + 1];
        for i in &f.code {
            if let Some(to) = i.op.target() { jumped[to] = true; }
            if let Op::Enter { handler, .. } = i.op { jumped[handler] = true; }
        }
        if let Some(h) = f.frame_handler { jumped[h.at] = true; }
        // The registers that closures capture, and whether these hold cells.
        let mut captured = BTreeMap::new();
        for i in &f.code {
            if let Op::Closure { captures, .. } = &i.op {
                for c in captures { if let Capture::Reg(r) = c { captured.insert(*r, false); } }
            }
        }
        for i in &f.code { if let Op::NewCell { dst, .. } = i.op { if let Some(cell) = captured.get_mut(&dst) { *cell = true; } } }
        for (&r, &cell) in &captured { all.uses(Place::Register(id, r), cell); }
        for h in f.frame_handler.iter().map(|h| h.value).chain(f.code.iter().filter_map(|i| match i.op { Op::Enter { value, .. } => Some(value), _ => None })) {
            if captured.contains_key(&h) { all.hold(Place::Register(id, h), Held::Any); }
        }
        for (&r, _) in captured.iter().filter(|(&r, _)| r < super::live::inputs(f)) { all.hold(Place::Register(id, r), Held::Any); }
        for (pc, i) in f.code.iter().enumerate() {
            let cell = |r: &Reg| captured.get(r) == Some(&true);
            match &i.op {
                Op::Closure { dst, function, captures } => {
                    if captured.get(dst) == Some(&false) { all.hold(Place::Register(id, *dst), Held::One(*function)); }
                    if cell(dst) { all.hold(Place::Register(id, *dst), Held::Any); }
                    for (index, c) in captures.iter().enumerate() {
                        let from = match c { Capture::Reg(r) => Place::Register(id, *r), Capture::Outer(i) => Place::Capture(id, *i) };
                        all.same(Place::Capture(*function, index), from);
                    }
                }
                Op::NewCell { dst, src } => {
                    if cell(dst) { all.hold(Place::Register(id, *dst), stored(f, &jumped, pc, *src)); }
                    if captured.contains_key(src) && cell(src) { all.hold(Place::Register(id, *src), Held::Any); }
                }
                Op::SetCell { cell: to, src } => {
                    if captured.contains_key(to) {
                        let what = if cell(to) { stored(f, &jumped, pc, *src) } else { Held::Any };
                        all.hold(Place::Register(id, *to), what);
                    }
                    if cell(src) { all.hold(Place::Register(id, *src), Held::Any); }
                }
                Op::GetCell { dst, cell: from, .. } => {
                    if captured.contains_key(from) && !cell(from) { all.hold(Place::Register(id, *from), Held::Any); }
                    if captured.contains_key(dst) { all.hold(Place::Register(id, *dst), Held::Any); }
                }
                Op::SetCapturedCell { index, src } => {
                    all.uses(Place::Capture(id, *index), true);
                    all.hold(Place::Capture(id, *index), stored(f, &jumped, pc, *src));
                }
                Op::GetCapturedCell { dst, index } | Op::GetCapture { dst, index } => {
                    all.uses(Place::Capture(id, *index), matches!(i.op, Op::GetCapturedCell { .. }));
                    if captured.contains_key(dst) { all.hold(Place::Register(id, *dst), Held::Any); }
                }
                Op::Copy { dst, src } if captured.get(dst) == Some(&false) && !cell(src) => {
                    all.hold(Place::Register(id, *dst), stored(f, &jumped, pc, *src));
                }
                Op::Const { dst, value: Const::Nil | Const::Hole } if captured.get(dst) == Some(&false) => {}
                Op::Clear { .. } => {}
                op => op.visit(&mut |r, written| if let Some(&cell) = captured.get(&r) {
                    // A cell is no value to read, and what else is written is not known.
                    if written || cell { all.hold(Place::Register(id, r), Held::Any); }
                }),
            }
        }
    }
    for id in open { for i in 0..m.functions[id].captures { all.hold(Place::Capture(id, i), Held::Any); } }
    let mut out = Settled { functions: m.functions.iter().map(|f| vec![None; f.captures]).collect(), registers: BTreeMap::new() };
    for p in all.places.keys().copied().collect::<Vec<_>>() {
        let at = all.of(p);
        let Held::One(g) = all.held[at] else { continue };
        // Whoever has the cell itself can store in it.
        if all.uses[at] == [true; 2] { continue; }
        match p {
            Place::Capture(f, i) => if let Some(slot) = out.functions[f].get_mut(i) { *slot = Some(g); },
            Place::Register(f, r) => { out.registers.insert((f, r), g); }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::Builder;

    /// `main` makes the cell 1, stores a closure of `helper` in it and one of `user` that captures it; `more`
    /// adds to `main`, and `user` has the code `code`.
    fn program(more: impl FnOnce(&mut Builder), code: impl FnOnce(&mut Builder)) -> Module {
        let mut main = Builder::new("main", 0);
        let (nil, cell, helper, user) = (main.reg(), main.reg(), main.reg(), main.reg());
        main.constant(nil, Const::Nil);
        main.emit(Op::NewCell { dst: cell, src: nil });
        main.emit(Op::Closure { dst: helper, function: 1, captures: vec![] });
        main.emit(Op::SetCell { cell, src: helper });
        main.emit(Op::Closure { dst: user, function: 2, captures: vec![Capture::Reg(cell)] });
        more(&mut main);
        main.ret([user]);
        let mut helper = Builder::new("helper", 1);
        helper.ret([0]);
        let mut user = Builder::new("user", 1);
        user.function().captures = 1;
        code(&mut user);
        user.ret([0]);
        Module { init: vec![0], functions: [main, helper, user].into_iter().map(|b| b.finish().unwrap()).collect(), ..Module::default() }
    }

    fn held(m: &Module) -> Option<FuncId> { module(m).capture(2, 0) }

    #[test]
    fn a_cell_that_gets_one_function_is_settled_for_whoever_captures_it() {
        let m = program(|_| {}, |b| { let f = b.reg(); b.emit(Op::GetCapturedCell { dst: f, index: 0 }); });
        assert_eq!(held(&m), Some(1));
        assert_eq!(module(&m).register(0, 1), Some(1));
    }

    #[test]
    fn another_function_or_value_in_it_unsettles_a_variable() {
        // In the function that made it.
        assert_eq!(held(&program(|b| b.emit(Op::SetCell { cell: 1, src: 3 }), |_| {})), None);
        assert_eq!(held(&program(|b| { let x = b.reg(); b.constant(x, Const::Num(1.0)); b.emit(Op::SetCell { cell: 1, src: x }); }, |_| {})), None);
        // In one that captured it.
        assert_eq!(held(&program(|_| {}, |b| b.emit(Op::SetCapturedCell { index: 0, src: 0 }))), None);
        // Where the cell itself goes elsewhere.
        assert_eq!(held(&program(|b| { let x = b.reg(); b.copy(x, 1); }, |_| {})), None);
        // Another closure of the same function is no other function, nor is taking it away.
        let again = |b: &mut Builder| { let f = b.reg(); b.emit(Op::Closure { dst: f, function: 1, captures: vec![] }); b.emit(Op::SetCell { cell: 1, src: f }); };
        assert_eq!(held(&program(again, |_| {})), Some(1));
        let unset = |b: &mut Builder| { let x = b.reg(); b.constant(x, Const::Nil); b.emit(Op::SetCell { cell: 1, src: x }); };
        assert_eq!(held(&program(unset, |_| {})), Some(1));
    }

    #[test]
    fn what_a_jump_can_go_around_is_not_known() {
        let m = program(|b| {
            let (f, done) = (b.reg(), b.label());
            b.constant(f, Const::Num(1.0));
            b.branch(0, true, done);
            b.emit(Op::Closure { dst: f, function: 1, captures: vec![] });
            b.bind(done);
            b.emit(Op::SetCell { cell: 1, src: f });
        }, |_| {});
        assert_eq!(held(&m), None);
    }

    #[test]
    fn a_function_others_make_closures_of_has_no_settled_captures() {
        let mut m = program(|_| {}, |_| {});
        m.exports.push(("user".into(), 2));
        assert_eq!(held(&m), None);
    }

    #[test]
    fn a_call_through_a_settled_variable_has_a_known_callee_and_result() {
        let m = program(|_| {}, |b| {
            let (f, x) = (b.reg(), b.reg());
            b.constant(x, Const::Num(1.0));
            b.emit(Op::GetCapturedCell { dst: f, index: 0 });
            b.call(f, f, [x]);
        });
        let types = crate::ir::infer::module(&m);
        let at = m.functions[2].code.iter().position(|i| matches!(i.op, Op::Call { .. })).unwrap();
        assert_eq!(types[2].callee(at), Some(1));
        assert_eq!(types[1].result, crate::ir::Type::Num);
    }
}
