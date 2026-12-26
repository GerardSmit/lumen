//! Finds the captured variables that only ever hold one function or one constant, and all that is stored in the
//! others.
//!
//! A variable is followed through every closure that captures it, by its cell or by its value, and through
//! the captures of those that pass it on. When all that is ever stored in it are closures of one function,
//! a call through it runs that function, whichever closure made it. It may still be unset when it is read:
//! what reads it finds the function or no function at all.
//!
//! A cell that starts empty is never seen empty when its creator fills it before anything else can run: closures
//! that capture it exist by then, but nothing called them. Only then does a read of a variable with one constant
//! give that constant, and only of a cell nobody sees NIL in are the types of what is stored all there is to read.
//!
//! This holds for a module that is whole: nothing else makes closures of its functions or looks into them.
use super::{Capture, Const, FuncId, Function, Intrinsic, Module, Op, Reg, STATIC};
use crate::aot_abi::dynamic as abi;
use std::collections::{BTreeMap, BTreeSet};

/// What is stored in a variable: nothing yet, closures of one function, one constant, or anything.
#[derive(Clone, Debug)]
enum Held { Nothing, One(FuncId), Value(Const), Any }

impl Held {
    fn join(self, other: Self) -> Self {
        match (self, other) {
            (Self::Nothing, x) | (x, Self::Nothing) => x,
            (Self::One(a), Self::One(b)) if a == b => Self::One(a),
            (Self::Value(a), Self::Value(b)) if alike(&a, &b) => Self::Value(a),
            _ => Self::Any,
        }
    }
}

/// Whether two constants are the same value, which 0.0 and -0.0 are not.
fn alike(a: &Const, b: &Const) -> bool {
    match (a, b) {
        (Const::Num(a), Const::Num(b)) => a.to_bits() == b.to_bits(),
        (Const::Float32(a), Const::Float32(b)) => a.to_bits() == b.to_bits(),
        _ => a == b,
    }
}

/// What one operation stores.
enum Stored { Nil, Hole, Value(Held) }

/// How a variable can be without a value.
#[derive(Clone, Copy, Default)]
struct Gaps { nil: bool, hole: bool }

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Place { Capture(FuncId, usize), Register(FuncId, Reg), Static(usize) }

#[derive(Default)]
struct Variables {
    places: BTreeMap<Place, usize>,
    parents: Vec<usize>,
    held: Vec<Held>,
    /// What the places of one variable are read and made as: a cell, a value.
    uses: Vec<[bool; 2]>,
    gaps: Vec<Gaps>,
    /// Something else than the operations on variables can store in it.
    open: Vec<bool>,
}

impl Variables {
    fn of(&mut self, p: Place) -> usize {
        let next = self.parents.len();
        let at = *self.places.entry(p).or_insert(next);
        if at == next {
            self.parents.push(next);
            self.held.push(Held::Nothing);
            self.uses.push([false; 2]);
            self.gaps.push(Gaps::default());
            self.open.push(false);
        }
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
            let other = self.held[b].clone();
            self.join(a, other);
            for k in 0..2 { self.uses[a][k] |= self.uses[b][k]; }
            self.gaps[a].nil |= self.gaps[b].nil;
            self.gaps[a].hole |= self.gaps[b].hole;
            self.open[a] |= self.open[b];
            self.parents[b] = a;
        }
    }

    fn uses(&mut self, p: Place, cell: bool) {
        let at = self.of(p);
        self.uses[at][usize::from(cell)] = true;
    }

    fn join(&mut self, at: usize, what: Held) {
        let old = std::mem::replace(&mut self.held[at], Held::Nothing);
        self.held[at] = old.join(what);
    }

    fn store(&mut self, p: Place, what: Stored) {
        let at = self.of(p);
        match what {
            Stored::Nil => self.gaps[at].nil = true,
            Stored::Hole => self.gaps[at].hole = true,
            Stored::Value(what) => self.join(at, what),
        }
    }

    /// Nothing is known of what the variable holds.
    fn open(&mut self, p: Place) {
        let at = self.of(p);
        self.held[at] = Held::Any;
        self.open[at] = true;
    }
}

/// A cell that only the operations on variables store in and that nobody finds NIL in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    /// Its number, below [`Settled::variables`].
    pub variable: usize,
    /// It can be read while it holds a hole, which is an error for reads that check.
    pub hole: bool,
}

/// What is known of a static, as the methods of [`Settled`] tell it.
#[derive(Default, Clone, Debug)]
struct Fixed { function: Option<FuncId>, constant: Option<Const>, cell: Option<Cell> }

/// What captured variables hold: `functions[f][i]` for the capture `i` of the function `f`. The methods that take the
/// number of a capture also take that of a static, with [`STATIC`], for any function.
#[derive(Default, Clone, Debug)]
pub struct Settled {
    functions: Vec<Vec<Option<FuncId>>>,
    registers: BTreeMap<(FuncId, Reg), FuncId>,
    constants: BTreeMap<(FuncId, usize), Const>,
    cells: BTreeMap<(FuncId, usize), Cell>,
    cell_registers: BTreeMap<(FuncId, Reg), Cell>,
    certain: BTreeSet<(FuncId, usize)>,
    /// The operations that empty a cell.
    empties: BTreeSet<(FuncId, usize)>,
    /// Those that make one which nobody ever sees empty.
    filled: BTreeSet<(FuncId, usize)>,
    /// The variables that only the operations on variables touch, by the places of their cells.
    shared: BTreeMap<Place, usize>,
    statics: Vec<Fixed>,
    /// The functions of which only [`Op::Closure`] makes closures.
    sealed: Vec<bool>,
    /// How many numbers [`Cell::variable`] has.
    pub variables: usize,
}

impl Settled {
    /// The function that the capture `index` of `f` holds once it is set.
    pub fn capture(&self, f: FuncId, index: usize) -> Option<FuncId> {
        if let Some(fixed) = self.fixed(index) { return fixed.function; }
        *self.functions.get(f)?.get(index)?
    }

    fn fixed(&self, index: usize) -> Option<&Fixed> { self.statics.get(index.checked_sub(STATIC)?) }

    /// The variable whose cell the capture `index` of `f` is, or that in the register `r` of `f`, when no operation
    /// but those on variables touches it. It can still be found empty.
    pub fn shared(&self, f: FuncId, index: usize) -> Option<usize> { self.shared.get(&Place::Capture(f, index)).copied() }
    pub fn shared_register(&self, f: FuncId, r: Reg) -> Option<usize> { self.shared.get(&Place::Register(f, r)).copied() }

    /// Whether nobody sees the cell that the operation at `pc` of `f` makes before something is stored in it.
    pub fn filled(&self, f: FuncId, pc: usize) -> bool { self.filled.contains(&(f, pc)) }

    /// The function that the cell in the register `r` of `f` holds once it is set, or the register itself where
    /// closures capture its value.
    pub fn register(&self, f: FuncId, r: Reg) -> Option<FuncId> { self.registers.get(&(f, r)).copied() }

    /// Whether the capture `index` of `f` is a value that was there when the closure was made.
    pub fn certain(&self, f: FuncId, index: usize) -> bool { self.certain.contains(&(f, index)) }

    /// The constant that the capture `index` of `f` holds once it is set.
    pub fn constant(&self, f: FuncId, index: usize) -> Option<&Const> {
        if let Some(fixed) = self.fixed(index) { return fixed.constant.as_ref(); }
        self.constants.get(&(f, index))
    }

    /// The cell that the capture `index` of `f` is, when all that is stored in it is known.
    pub fn cell(&self, f: FuncId, index: usize) -> Option<Cell> {
        if let Some(fixed) = self.fixed(index) { return fixed.cell; }
        self.cells.get(&(f, index)).copied()
    }

    /// The cell in the register `r` of `f`, when closures capture it and all that is stored in it is known.
    pub fn cell_register(&self, f: FuncId, r: Reg) -> Option<Cell> { self.cell_registers.get(&(f, r)).copied() }

    /// Whether the operation at `pc` of `f` leaves a cell without a value instead of storing one.
    pub fn empties(&self, f: FuncId, pc: usize) -> bool { self.empties.contains(&(f, pc)) }

    /// Whether every closure of `f` is made by an operation of the module.
    pub fn sealed(&self, f: FuncId) -> bool { self.sealed.get(f) == Some(&true) }
}

/// The cells that a function fills before anything else can run.
#[derive(Default)]
struct Start {
    /// The operations that make them, empty or not.
    filled: BTreeSet<usize>,
    /// From where on the cell in a register has its value.
    ready: BTreeMap<Reg, usize>,
}

impl Start {
    /// Follow the function from its first instruction to the first that can run other code, that control reaches in
    /// another way too, or that is not known here. An error on the way leaves the function: it has no handler yet,
    /// and nothing else has its closures.
    fn of(f: &Function, jumped: &[bool]) -> Self {
        let mut out = Self::default();
        if f.frame_handler.is_some() { return out; }
        let mut made: BTreeMap<Reg, usize> = BTreeMap::new();
        for (pc, i) in f.code.iter().enumerate() {
            if jumped[pc] { break; }
            match &i.op {
                Op::SetCell { cell, src } => {
                    made.remove(src);
                    if let Some(birth) = made.remove(cell) {
                        if !matches!(stored(f, jumped, pc, *src), Stored::Value(_)) { continue; }
                        out.filled.insert(birth);
                        out.ready.insert(*cell, pc);
                    }
                }
                // A key can have a conversion or a hash of its own.
                Op::New { kind, items, .. } if !matches!(*kind, abi::LIST | abi::TUPLE)
                    && !(*kind == abi::OBJECT && items.iter().step_by(2).all(|&key| {
                        matches!(stored(f, jumped, pc, key), Stored::Value(Held::Value(Const::Text(_))))
                    })) => break,
                // Capturing a cell is no use of it.
                Op::Closure { dst, .. } => {
                    made.remove(dst);
                    out.ready.remove(dst);
                }
                Op::Nop | Op::Reached | Op::Line { .. } | Op::Const { .. } | Op::Copy { .. } | Op::Clear { .. } | Op::NewCell { .. }
                | Op::New { .. } | Op::NewSized { .. } | Op::Literal { .. } | Op::DefineField { .. } | Op::GetCapture { .. } => {
                    i.op.visit(&mut |r, written| {
                        made.remove(&r);
                        if written { out.ready.remove(&r); }
                    });
                    if let Op::NewCell { dst, src } = &i.op {
                        if matches!(stored(f, jumped, pc, *src), Stored::Value(_)) {
                            out.filled.insert(pc);
                            out.ready.insert(*dst, pc);
                        } else {
                            made.insert(*dst, pc);
                        }
                    }
                }
                _ => break,
            }
        }
        out
    }
}

/// Where control can arrive from elsewhere.
fn jumped(f: &Function) -> Vec<bool> {
    let mut jumped = vec![false; f.code.len() + 1];
    for i in &f.code {
        if let Some(to) = i.op.target() { jumped[to] = true; }
        if let Op::Enter { handler, .. } = i.op { jumped[handler] = true; }
    }
    if let Some(h) = f.frame_handler { jumped[h.at] = true; }
    jumped
}

/// Whether `r` surely got a value before `pc`: just before it, or at the start of the function.
fn filled(f: &Function, jumped: &[bool], pc: usize, r: Reg) -> bool {
    let writes = |at: usize| { let mut found = false; f.code[at].op.visit(&mut |x, written| found |= written && x == r); found };
    let empty = |at: usize| matches!(f.code[at].op, Op::Const { value: Const::Nil | Const::Hole, .. } | Op::Clear { .. });
    for at in (0..pc).rev() {
        if jumped[at + 1] || f.code[at].op.ends() { break; }
        if writes(at) { return !empty(at); }
    }
    if (0..f.code.len()).any(|at| writes(at) && empty(at)) { return false; }
    let Some(first) = (0..pc).find(|&at| writes(at)) else { return false };
    !f.code[..first].iter().any(|i| i.op.ends() || i.op.target().is_some_and(|to| to > first) || matches!(i.op, Op::Enter { .. }))
}

/// What `src` holds before `pc`, from the instructions that led there without a jump.
fn stored(f: &Function, jumped: &[bool], pc: usize, mut src: Reg) -> Stored {
    let any = Stored::Value(Held::Any);
    let mut at = pc;
    while at > 0 && !jumped[at] {
        at -= 1;
        let op = &f.code[at].op;
        match op {
            Op::Closure { dst, function, .. } if *dst == src => return Stored::Value(Held::One(*function)),
            Op::Const { dst, value: Const::Nil } if *dst == src => return Stored::Nil,
            Op::Const { dst, value: Const::Hole } if *dst == src => return Stored::Hole,
            Op::Const { dst, value: value @ (Const::Bool(_) | Const::Int(_) | Const::Num(_) | Const::Int32(_) | Const::Float32(_) | Const::Text(_)) }
                if *dst == src => return Stored::Value(Held::Value(value.clone())),
            Op::Copy { dst, src: from } if *dst == src => { src = *from; continue; }
            _ => {}
        }
        if op.ends() { return any; }
        let mut written = false;
        op.visit(&mut |r, writes| written |= writes && r == src);
        if written { return any; }
    }
    any
}

pub fn module(m: &Module) -> Settled {
    if m.mentions_intrinsic(|id| id == Intrinsic::FunctionParts) { return Settled::default(); }
    let mut all = Variables::default();
    let (mut empties, mut never) = (BTreeSet::new(), BTreeSet::new());
    // Those that something else makes closures of.
    let mut open: Vec<FuncId> = m.init.iter().copied().chain(m.exports.iter().map(|e| e.1)).collect();
    for (id, f) in m.functions.iter().enumerate() {
        if f.traits.elsewhere || f.traits.defaults_captured || f.traits.named_defaults_captured { open.push(id); }
        let jumped = jumped(f);
        // The registers that closures capture, and whether these hold cells.
        let mut captured = BTreeMap::new();
        for i in &f.code {
            if let Op::Closure { captures, .. } = &i.op {
                for c in captures { if let Capture::Reg(r) = c { captured.insert(*r, false); } }
            }
        }
        for i in &f.code { if let Op::NewCell { dst, .. } = i.op { if let Some(cell) = captured.get_mut(&dst) { *cell = true; } } }
        // A cell that comes out of a closure is that of its capture.
        for i in &f.code { if let Op::CaptureOf { dst, cell: true, .. } = i.op { captured.insert(dst, true); } }
        for (&r, &cell) in &captured { all.uses(Place::Register(id, r), cell); }
        let start = if captured.values().any(|&cell| cell) { Start::of(f, &jumped) } else { Start::default() };
        never.extend(start.filled.iter().map(|&pc| (id, pc)));
        for h in f.frame_handler.iter().map(|h| h.value).chain(f.code.iter().filter_map(|i| match i.op { Op::Enter { value, .. } => Some(value), _ => None })) {
            if captured.contains_key(&h) { all.open(Place::Register(id, h)); }
        }
        for (&r, _) in captured.iter().filter(|(&r, _)| r < super::live::inputs(f)) { all.open(Place::Register(id, r)); }
        for (pc, i) in f.code.iter().enumerate() {
            let cell = |r: &Reg| captured.get(r) == Some(&true);
            match &i.op {
                Op::Closure { dst, function, captures } => {
                    if captured.get(dst) == Some(&false) { all.store(Place::Register(id, *dst), Stored::Value(Held::One(*function))); }
                    if cell(dst) { all.open(Place::Register(id, *dst)); }
                    for (index, c) in captures.iter().enumerate() {
                        let from = match c { Capture::Reg(r) => Place::Register(id, *r), Capture::Outer(i) => Place::Capture(id, *i) };
                        all.same(Place::Capture(*function, index), from);
                        if let Capture::Reg(r) = c {
                            if captured.get(r) == Some(&false) && !filled(f, &jumped, pc, *r) { all.store(from, Stored::Nil); }
                        }
                    }
                }
                Op::CaptureOf { dst, function, index, cell: true, .. } => all.same(Place::Capture(*function, *index), Place::Register(id, *dst)),
                Op::CaptureOf { dst, function, index, .. } => {
                    all.uses(Place::Capture(*function, *index), false);
                    if captured.contains_key(dst) { all.open(Place::Register(id, *dst)); }
                }
                Op::NewCell { dst, src } => {
                    if cell(dst) {
                        let what = stored(f, &jumped, pc, *src);
                        let empty = !matches!(what, Stored::Value(_));
                        if empty { empties.insert((id, pc)); }
                        if !empty || !start.filled.contains(&pc) { all.store(Place::Register(id, *dst), what); }
                    }
                    if captured.contains_key(src) && cell(src) { all.open(Place::Register(id, *src)); }
                }
                Op::SetCell { cell: to, src } => {
                    if captured.contains_key(to) {
                        if cell(to) {
                            let what = stored(f, &jumped, pc, *src);
                            if !matches!(what, Stored::Value(_)) { empties.insert((id, pc)); }
                            all.store(Place::Register(id, *to), what);
                        } else { all.open(Place::Register(id, *to)); }
                    }
                    if cell(src) { all.open(Place::Register(id, *src)); }
                }
                Op::GetCell { dst, cell: from, .. } => {
                    if captured.contains_key(from) && !cell(from) { all.open(Place::Register(id, *from)); }
                    if captured.contains_key(dst) { all.open(Place::Register(id, *dst)); }
                }
                Op::SetCapturedCell { index, src } => {
                    all.uses(Place::Capture(id, *index), true);
                    let what = stored(f, &jumped, pc, *src);
                    if !matches!(what, Stored::Value(_)) { empties.insert((id, pc)); }
                    all.store(Place::Capture(id, *index), what);
                    if cell(src) { all.open(Place::Register(id, *src)); }
                }
                Op::SetStatic { index, src } => {
                    all.uses(Place::Static(*index), true);
                    let what = stored(f, &jumped, pc, *src);
                    if !matches!(what, Stored::Value(_)) { empties.insert((id, pc)); }
                    all.store(Place::Static(*index), what);
                    if cell(src) { all.open(Place::Register(id, *src)); }
                }
                Op::GetStatic { dst, index, .. } => {
                    all.uses(Place::Static(*index), true);
                    if captured.contains_key(dst) { all.open(Place::Register(id, *dst)); }
                }
                Op::GetCapturedCell { dst, index } | Op::GetCapture { dst, index } => {
                    all.uses(Place::Capture(id, *index), matches!(i.op, Op::GetCapturedCell { .. }));
                    if captured.contains_key(dst) { all.open(Place::Register(id, *dst)); }
                }
                Op::Copy { dst, src } if captured.get(dst) == Some(&false) && !cell(src) => {
                    all.store(Place::Register(id, *dst), stored(f, &jumped, pc, *src));
                }
                Op::Const { dst, value: Const::Nil | Const::Hole } if captured.get(dst) == Some(&false) => {}
                Op::Const { dst, .. } if captured.get(dst) == Some(&false) => {
                    all.store(Place::Register(id, *dst), stored(f, &jumped, pc + 1, *dst));
                }
                Op::Clear { .. } => {}
                op => op.visit(&mut |r, written| if let Some(&cell) = captured.get(&r) {
                    // A cell is no value to read, and what else is written is not known.
                    if written || cell { all.open(Place::Register(id, r)); }
                }),
            }
        }
    }
    let mut sealed = vec![true; m.functions.len()];
    for id in open {
        sealed[id] = false;
        for i in 0..m.functions[id].captures { all.open(Place::Capture(id, i)); }
    }
    let mut out = Settled {
        functions: m.functions.iter().map(|f| vec![None; f.captures]).collect(), empties, filled: never, sealed, statics: vec![Fixed::default(); m.statics], variables: all.parents.len(), ..Settled::default()
    };
    for p in all.places.keys().copied().collect::<Vec<_>>() {
        let at = all.of(p);
        // Whoever has the cell itself can store in it.
        if all.uses[at] == [true; 2] { continue; }
        if all.uses[at] == [false, true] && !all.open[at] { out.shared.insert(p, at); }
        if all.uses[at] == [false, true] && !all.open[at] && !all.gaps[at].nil {
            let cell = Cell { variable: at, hole: all.gaps[at].hole };
            match p {
                Place::Capture(f, i) => { out.cells.insert((f, i), cell); }
                Place::Register(f, r) => { out.cell_registers.insert((f, r), cell); }
                Place::Static(i) => if let Some(fixed) = out.statics.get_mut(i) { fixed.cell = Some(cell); },
            }
        }
        if all.uses[at] == [true, false] && !all.open[at] && !all.gaps[at].nil && !all.gaps[at].hole {
            if let Place::Capture(f, i) = p { out.certain.insert((f, i)); }
        }
        match (&all.held[at], p) {
            (Held::One(g), Place::Capture(f, i)) => if let Some(slot) = out.functions[f].get_mut(i) { *slot = Some(*g); },
            (Held::One(g), Place::Register(f, r)) => { out.registers.insert((f, r), *g); }
            (Held::Value(c), Place::Capture(f, i)) => { out.constants.insert((f, i), c.clone()); }
            (Held::One(g), Place::Static(i)) => if let Some(fixed) = out.statics.get_mut(i) { fixed.function = Some(*g); },
            (Held::Value(c), Place::Static(i)) => if let Some(fixed) = out.statics.get_mut(i) { fixed.constant = Some(c.clone()); },
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod function_tests {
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
    fn a_value_is_certain_when_every_closure_was_made_after_it() {
        let of = |late: bool, around: bool| {
            let mut main = Builder::new("main", 1);
            let (f, user, done) = (main.reg(), main.reg(), main.label());
            if around { main.branch(0, true, done); }
            if !late { main.emit(Op::Closure { dst: f, function: 1, captures: vec![] }); }
            main.bind(done);
            main.emit(Op::Closure { dst: user, function: 2, captures: vec![Capture::Reg(f)] });
            if late { main.emit(Op::Closure { dst: f, function: 1, captures: vec![] }); }
            main.ret([user]);
            let mut helper = Builder::new("helper", 1);
            helper.ret([0]);
            let mut user = Builder::new("user", 1);
            user.function().captures = 1;
            let g = user.reg();
            user.emit(Op::GetCapture { dst: g, index: 0 });
            user.ret([g]);
            let m = Module { init: vec![0], functions: [main, helper, user].into_iter().map(|b| b.finish().unwrap()).collect(), ..Module::default() };
            (module(&m).capture(2, 0), module(&m).certain(2, 0))
        };
        assert_eq!([of(false, false), of(true, false), of(false, true)], [(Some(1), true), (Some(1), false), (Some(1), false)]);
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

/// Write the constant where a cell is read that never holds anything else and is never seen empty.
pub(super) fn constants(m: &mut Module) {
    let settled = module(m);
    let always = |c: Option<Cell>| c.is_some_and(|c| !c.hole);
    let mut registers: BTreeMap<usize, Const> = BTreeMap::new();
    for (&(f, i), value) in &settled.constants {
        if let Some(cell) = settled.cell(f, i).filter(|c| !c.hole) { registers.insert(cell.variable, value.clone()); }
    }
    if registers.is_empty() { return; }
    for (id, f) in m.functions.iter_mut().enumerate() {
        let mut found = Vec::new();
        let mut start = None;
        for (pc, i) in f.code.iter().enumerate() {
            match i.op {
                Op::GetCapturedCell { dst, index } if always(settled.cell(id, index)) => {
                    if let Some(value) = settled.constant(id, index) { found.push((pc, dst, value.clone())); }
                }
                // The creator reads its own cell: only where it surely filled it.
                Op::GetCell { dst, cell, .. } => {
                    let Some(value) = settled.cell_register(id, cell).filter(|c| !c.hole).and_then(|c| registers.get(&c.variable)) else { continue };
                    let start = start.get_or_insert_with(|| Start::of(f, &jumped(f)));
                    if start.ready.get(&cell).is_some_and(|&at| at < pc) { found.push((pc, dst, value.clone())); }
                }
                _ => {}
            }
        }
        for (pc, dst, value) in found { f.code[pc].op = Op::Const { dst, value }; }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{Arith, Builder};

    /// A function that makes a cell of `first`, a closure that captures it, and runs `then` on the cell and a
    /// register of its own. The closure reads the cell.
    fn sample(first: Const, then: impl FnOnce(&mut Builder, Reg, Reg)) -> Module {
        let mut b = Builder::new("outer", 0);
        let (value, cell, child) = (b.reg(), b.reg(), b.reg());
        b.constant(value, first);
        b.emit(Op::NewCell { dst: cell, src: value });
        b.emit(Op::Closure { dst: child, function: 1, captures: vec![Capture::Reg(cell)] });
        then(&mut b, cell, value);
        b.ret([child]);
        let mut read = Builder::new("read", 0);
        read.function().captures = 1;
        let dst = read.reg();
        read.emit(Op::GetCapturedCell { dst, index: 0 });
        read.ret([dst]);
        Module { functions: vec![b.finish().unwrap(), read.finish().unwrap()], init: vec![0], ..Module::default() }
    }

    fn set(b: &mut Builder, cell: Reg, value: Reg, to: Const) {
        b.constant(value, to);
        b.emit(Op::SetCell { cell, src: value });
    }

    fn becomes(mut m: Module) -> Option<Const> {
        constants(&mut m);
        match &m.functions[1].code[0].op { Op::Const { value, .. } => Some(value.clone()), _ => None }
    }

    #[test]
    fn a_cell_filled_before_anything_runs_is_its_constant() {
        for first in [Const::Nil, Const::Hole] {
            let found = becomes(sample(first, |b, cell, value| set(b, cell, value, Const::Num(220.0))));
            assert!(matches!(found, Some(Const::Num(n)) if n == 220.0));
        }
        assert!(matches!(becomes(sample(Const::text("a"), |_, _, _| {})), Some(Const::Text(_))));
        assert!(matches!(becomes(sample(Const::Bool(true), |b, c, v| set(b, c, v, Const::Bool(true)))), Some(Const::Bool(true))));
    }

    #[test]
    fn the_type_of_a_captured_cell_is_that_of_all_that_is_stored() {
        use super::super::{infer, Type};
        let of = |m: Module| infer::module(&m)[1].cell(0);
        assert_eq!(of(sample(Const::Num(0.0), |b, c, v| set(b, c, v, Const::Num(2.0)))), Type::Num);
        assert_eq!(of(sample(Const::Nil, |b, c, v| set(b, c, v, Const::Num(2.0)))), Type::Num);
        // Something else, a value it is seen without, or a cell that others have.
        assert_eq!(of(sample(Const::Num(0.0), |b, c, v| set(b, c, v, Const::Bool(true)))), Type::Any);
        assert_eq!(of(sample(Const::Num(0.0), |b, c, v| set(b, c, v, Const::Nil))), Type::Any);
        assert_eq!(of(sample(Const::Num(0.0), |b, c, v| set(b, c, v, Const::Hole))), Type::Any);
        assert_eq!(of(sample(Const::Num(0.0), |b, c, _| b.set_global("cell", c))), Type::Any);
    }

    #[test]
    fn a_cell_that_can_be_seen_empty_or_changes_is_read() {
        // Something runs before the cell is filled.
        let called = |b: &mut Builder, cell: Reg, value: Reg| {
            let f = b.reg();
            b.get_global(f, "other");
            b.call(f, f, []);
            set(b, cell, value, Const::Num(1.0));
        };
        assert!(becomes(sample(Const::Nil, called)).is_none());
        assert!(becomes(sample(Const::Hole, called)).is_none());
        assert!(becomes(sample(Const::Nil, |_, _, _| {})).is_none());
        // Making a map can run the hash of a key.
        assert!(becomes(sample(Const::Nil, |b, cell, value| {
            let map = b.reg();
            b.emit(Op::New { dst: map, kind: abi::MAP, items: vec![value, value] });
            set(b, cell, value, Const::Num(1.0));
        })).is_none());
        // It is emptied, or gets another value, which -0 is.
        for last in [Const::Nil, Const::Hole, Const::Num(-0.0), Const::Int(0), Const::Bool(false)] {
            assert!(becomes(sample(Const::Num(0.0), |b, c, v| set(b, c, v, last))).is_none());
        }
        // A jump leads around the store.
        assert!(becomes(sample(Const::Nil, |b, cell, value| {
            let past = b.label();
            b.branch(value, false, past);
            set(b, cell, value, Const::Num(1.0));
            b.bind(past);
        })).is_none());
        // The value is computed, or the cell itself gets away.
        assert!(becomes(sample(Const::Num(1.0), |b, cell, value| {
            b.binary(value, Arith::Add, value, Const::Num(1.0));
            b.emit(Op::SetCell { cell, src: value });
        })).is_none());
        assert!(becomes(sample(Const::Num(1.0), |b, cell, _| b.set_global("cell", cell))).is_none());
        let mut raw = sample(Const::Num(1.0), |_, _, _| {});
        raw.functions[1].code[0].op = Op::GetCapture { dst: 0, index: 0 };
        assert!(becomes(raw).is_none());
        let mut exported = sample(Const::Num(1.0), |_, _, _| {});
        exported.exports.push(("read".into(), 1));
        assert!(becomes(exported).is_none());
    }

    #[test]
    fn the_creator_reads_the_constant_only_behind_the_store() {
        let mut m = sample(Const::Nil, |b, cell, value| {
            set(b, cell, value, Const::Num(3.0));
            b.emit(Op::GetCell { dst: value, cell, unset: true });
        });
        constants(&mut m);
        assert!(m.functions[0].code.iter().all(|i| !matches!(i.op, Op::GetCell { .. })));
        let mut m = sample(Const::Nil, |b, cell, value| {
            b.emit(Op::GetCell { dst: value, cell, unset: true });
            set(b, cell, value, Const::Num(3.0));
        });
        constants(&mut m);
        assert!(m.functions[0].code.iter().any(|i| matches!(i.op, Op::GetCell { .. })));
        assert!(matches!(m.functions[1].code[0].op, Op::GetCapturedCell { .. }));
    }

    #[test]
    fn a_constant_that_can_be_unset_is_only_known_once_it_is_set() {
        let m = sample(Const::Nil, |b, cell, value| {
            let f = b.reg();
            b.get_global(f, "other");
            b.call(f, f, []);
            set(b, cell, value, Const::Num(1.0));
        });
        let settled = module(&m);
        assert!(matches!(settled.constant(1, 0), Some(Const::Num(n)) if *n == 1.0));
        assert_eq!(settled.cell(1, 0), None);
    }
}
