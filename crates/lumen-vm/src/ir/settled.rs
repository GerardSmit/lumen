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

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Place { Capture(FuncId, usize), Register(FuncId, Reg) }

#[derive(Default)]
struct Variables {
    places: BTreeMap<Place, usize>,
    parents: Vec<usize>,
    held: Vec<Held>,
    /// What the places of one variable are read and made as: a value, a cell.
    uses: Vec<[bool; 2]>,
    /// Something besides reads and stores happens to the variable, or a read of it that can find it unset.
    strange: Vec<bool>,
}

impl Variables {
    fn of(&mut self, p: Place) -> usize {
        let next = self.parents.len();
        let at = *self.places.entry(p).or_insert(next);
        if at == next { self.parents.push(next); self.held.push(Held::Nothing); self.uses.push([false; 2]); self.strange.push(false); }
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
            self.strange[a] |= self.strange[b];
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

    fn estrange(&mut self, p: Place) {
        let at = self.of(p);
        self.strange[at] = true;
    }

    /// The variable can hold anything, put there by who knows whom.
    fn lose(&mut self, p: Place) {
        self.hold(p, Held::Any);
        self.estrange(p);
    }
}

/// The functions that captured variables hold: `functions[f][i]` for the capture `i` of the function `f`.
#[derive(Default, Clone, Debug)]
pub struct Settled {
    functions: Vec<Vec<Option<FuncId>>>,
    registers: BTreeMap<(FuncId, Reg), FuncId>,
    /// The cells that only the operations on cells touch, by a number for all places of one variable.
    cells: BTreeMap<Place, usize>,
    /// By function: whether [`Op::Closure`] makes all closures of it.
    closed: Vec<bool>,
}

impl Settled {
    /// The function that the capture `index` of `f` holds once it is set.
    pub fn capture(&self, f: FuncId, index: usize) -> Option<FuncId> { *self.functions.get(f)?.get(index)? }

    /// The function that the cell in the register `r` of `f` holds once it is set, or the register itself where
    /// closures capture its value.
    pub fn register(&self, f: FuncId, r: Reg) -> Option<FuncId> { self.registers.get(&(f, r)).copied() }

    /// The number of the variable whose cell the register `r` of `f` holds, when all that is ever stored in
    /// it is stored by [`Op::NewCell`], [`Op::SetCell`] and [`Op::SetCapturedCell`] of cells with this number,
    /// and every read of it fails while it is unset.
    pub(super) fn cell(&self, f: FuncId, r: Reg) -> Option<usize> { self.cells.get(&Place::Register(f, r)).copied() }

    /// [`Settled::cell`] for the cell that the capture `index` of `f` is.
    pub(super) fn captured_cell(&self, f: FuncId, index: usize) -> Option<usize> { self.cells.get(&Place::Capture(f, index)).copied() }

    /// Whether the captures of `f` are only what the operations that make its closures give them.
    pub(super) fn closed(&self, f: FuncId) -> bool { self.closed.get(f) == Some(&true) }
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
            if captured.contains_key(&h) { all.lose(Place::Register(id, h)); }
        }
        for (&r, _) in captured.iter().filter(|(&r, _)| r < super::live::inputs(f)) { all.lose(Place::Register(id, r)); }
        for (pc, i) in f.code.iter().enumerate() {
            let cell = |r: &Reg| captured.get(r) == Some(&true);
            match &i.op {
                Op::Closure { dst, function, captures } => {
                    if captured.get(dst) == Some(&false) { all.hold(Place::Register(id, *dst), Held::One(*function)); }
                    if cell(dst) { all.lose(Place::Register(id, *dst)); }
                    for (index, c) in captures.iter().enumerate() {
                        let from = match c { Capture::Reg(r) => Place::Register(id, *r), Capture::Outer(i) => Place::Capture(id, *i) };
                        all.same(Place::Capture(*function, index), from);
                    }
                }
                Op::NewCell { dst, src } => {
                    if cell(dst) { all.hold(Place::Register(id, *dst), stored(f, &jumped, pc, *src)); }
                    if captured.contains_key(src) && cell(src) { all.lose(Place::Register(id, *src)); }
                }
                Op::SetCell { cell: to, src } => {
                    if captured.contains_key(to) {
                        let what = if cell(to) { stored(f, &jumped, pc, *src) } else { Held::Any };
                        all.hold(Place::Register(id, *to), what);
                    }
                    if cell(src) { all.lose(Place::Register(id, *src)); }
                }
                Op::GetCell { dst, cell: from, unset } => {
                    if captured.contains_key(from) && !cell(from) { all.lose(Place::Register(id, *from)); }
                    if captured.contains_key(dst) { all.lose(Place::Register(id, *dst)); }
                    if *unset && cell(from) { all.estrange(Place::Register(id, *from)); }
                }
                Op::SetCapturedCell { index, src } => {
                    all.uses(Place::Capture(id, *index), true);
                    all.hold(Place::Capture(id, *index), stored(f, &jumped, pc, *src));
                    if cell(src) { all.lose(Place::Register(id, *src)); }
                }
                Op::GetCapturedCell { dst, index } | Op::GetCapture { dst, index } => {
                    all.uses(Place::Capture(id, *index), matches!(i.op, Op::GetCapturedCell { .. }));
                    if captured.contains_key(dst) { all.lose(Place::Register(id, *dst)); }
                }
                Op::Copy { dst, src } if captured.get(dst) == Some(&false) && !cell(src) => {
                    all.hold(Place::Register(id, *dst), stored(f, &jumped, pc, *src));
                }
                Op::Const { dst, value: Const::Nil | Const::Hole } if captured.get(dst) == Some(&false) => {}
                Op::Clear { .. } => {}
                op => op.visit(&mut |r, written| if let Some(&cell) = captured.get(&r) {
                    // A cell is no value to read, and what else is written is not known.
                    if written || cell { all.lose(Place::Register(id, r)); }
                }),
            }
        }
    }
    let mut out = Settled {
        functions: m.functions.iter().map(|f| vec![None; f.captures]).collect(), closed: vec![true; m.functions.len()], ..Settled::default()
    };
    for id in open {
        out.closed[id] = false;
        for i in 0..m.functions[id].captures { all.lose(Place::Capture(id, i)); }
    }
    for p in all.places.keys().copied().collect::<Vec<_>>() {
        let at = all.of(p);
        if all.uses[at] == [false, true] && !all.strange[at] { out.cells.insert(p, at); }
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
