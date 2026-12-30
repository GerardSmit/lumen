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
//! A variable of a function that makes many, such as the code of a whole program, often gets its one value later, while
//! closures that read it exist already. Following which functions can have run by then tells who never finds it
//! empty: whoever has the variable only gets to run once something else than a closure or a variable that is followed
//! gets hold of him, or of a function that can call him.
//!
//! This holds for a module that is whole: nothing else makes closures of its functions or looks into them.
use super::live::pads;
use super::{splice::Straight, Capture, Const, Flow, FuncId, Function, Intrinsic, Module, Op, Reg, STATIC};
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

    /// What one variable gets goes to another. Returns whether that is news there.
    fn flow(&mut self, from: usize, to: usize) -> bool {
        let known = |h: &Held| match h { Held::Nothing => 0, Held::One(_) | Held::Value(_) => 1, Held::Any => 2 };
        let old = (known(&self.held[to]), self.gaps[to].nil, self.gaps[to].hole, self.open[to]);
        let held = self.held[from].clone();
        self.join(to, held);
        self.gaps[to].nil |= self.gaps[from].nil;
        self.gaps[to].hole |= self.gaps[from].hole;
        self.open[to] |= self.open[from];
        old != (known(&self.held[to]), self.gaps[to].nil, self.gaps[to].hole, self.open[to])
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
    /// The variables that hold NIL whenever somebody reads them.
    nils: BTreeSet<Place>,
    cells: BTreeMap<(FuncId, usize), Cell>,
    cell_registers: BTreeMap<(FuncId, Reg), Cell>,
    certain: BTreeSet<(FuncId, usize)>,
    /// The captures that are cells which the function never finds empty.
    ready: BTreeSet<(FuncId, usize)>,
    /// The cells that get their one value at an instruction every path passes, with that and a constant value.
    filled: BTreeMap<(FuncId, Reg), (usize, Option<Const>)>,
    /// The operations that empty a cell.
    empties: BTreeSet<(FuncId, usize)>,
    /// Those that make one which nobody ever sees empty.
    unseen: BTreeSet<(FuncId, usize)>,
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
    pub fn filled(&self, f: FuncId, pc: usize) -> bool { self.unseen.contains(&(f, pc)) }

    /// The function that the cell in the register `r` of `f` holds once it is set.
    pub fn register(&self, f: FuncId, r: Reg) -> Option<FuncId> { self.registers.get(&(f, r)).copied() }

    /// Whether the capture `index` of `f` is a value that was there when the closure was made.
    pub fn certain(&self, f: FuncId, index: usize) -> bool { self.certain.contains(&(f, index)) }

    /// Whether the capture `index` of `f` is a cell that has its value before `f` can run.
    pub fn ready(&self, f: FuncId, index: usize) -> bool { self.ready.contains(&(f, index)) }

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

/// Where the values come from that closures capture.
struct Sources<'f> {
    f: &'f Function,
    /// The instructions that write each register.
    writes: Vec<Vec<usize>>,
    /// The registers that handlers get errors in.
    caught: BTreeSet<Reg>,
    /// The places up to each instruction where control arrives other than from the instruction before.
    arrivals: Vec<usize>,
    /// The ways back, as `(to, from)`.
    back: Vec<(usize, usize)>,
    /// Which instructions every path passes, when the control flow is known.
    always: Option<Vec<bool>>,
}

impl<'f> Sources<'f> {
    fn of(f: &'f Function, jumped: &[bool]) -> Self {
        let mut writes = vec![vec![]; f.regs];
        let mut arrivals = Vec::with_capacity(f.code.len());
        let mut count = 0;
        for (pc, i) in f.code.iter().enumerate() {
            count += usize::from(jumped[pc] || pc > 0 && f.code[pc - 1].op.ends());
            arrivals.push(count);
            i.op.visit(&mut |r, written| if written && writes[r].last() != Some(&pc) { writes[r].push(pc); });
        }
        let caught = f.frame_handler.iter().map(|h| h.value)
            .chain(f.code.iter().filter_map(|i| match i.op { Op::Enter { value, .. } => Some(value), _ => None })).collect();
        let ways = ways(f);
        let back = ways.iter().flatten().filter(|w| w.to <= w.from).map(|w| (w.to, w.from)).collect();
        Self { f, writes, caught, arrivals, back, always: ways.map(|ways| around(f, &ways, false)) }
    }

    /// The instructions of which one wrote what `r` holds before `pc`, and whether it can still have what it had when
    /// the function started. None when that is not known.
    fn before(&self, pc: usize, r: Reg) -> Option<(Vec<usize>, bool)> {
        if self.caught.contains(&r) { return None; }
        let writes = &self.writes[r];
        let (before, behind) = writes.split_at(writes.partition_point(|&at| at < pc));
        if let Some(&last) = before.last() { if self.arrivals[last] == self.arrivals[pc] { return Some((vec![last], false)); } }
        // Nothing goes around the last write that all paths pass, so what is before it is gone.
        let always = self.always.as_ref()?;
        let first = before.iter().rposition(|&at| always[at]);
        let mut found = before[first.unwrap_or(0)..].to_vec();
        let low = first.map_or(0, |at| before[at] + 1);
        let mut end = pc;
        while let Some(&(_, from)) = self.back.iter().find(|&&(to, from)| to >= low && to <= end && from > end) { end = from; }
        if end > pc { found.extend(behind.iter().take_while(|&&at| at <= end)); }
        if first.is_none() && r < super::live::inputs(self.f) { return None; }
        Some((found, first.is_none()))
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

fn constant(value: &Const) -> Stored {
    match value {
        Const::Nil => Stored::Nil,
        Const::Hole => Stored::Hole,
        Const::Bool(_) | Const::Int(_) | Const::Num(_) | Const::Int32(_) | Const::Float32(_) | Const::Text(_) => Stored::Value(Held::Value(value.clone())),
        _ => Stored::Value(Held::Any),
    }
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
            Op::Const { dst, value } if *dst == src => return constant(value),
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

/// Registers reached by following copies in one direction, including the starting registers.
fn through_copies(f: &Function, jumped: &[bool], mut work: Vec<Reg>, backwards: bool) -> BTreeSet<Reg> {
    let mut seen = BTreeSet::new();
    if work.is_empty() { return seen; }
    let mut edges = BTreeMap::<Reg, Vec<(usize, Reg)>>::new();
    for (pc, i) in f.code.iter().enumerate() {
        if let Op::Copy { dst, src } = i.op {
            let (from, to) = if backwards { (dst, src) } else { (src, dst) };
            edges.entry(from).or_default().push((pc, to));
        }
    }
    while let Some(r) = work.pop() {
        if !seen.insert(r) { continue; }
        for &(pc, to) in edges.get(&r).into_iter().flatten() {
            // A temporary that once held a cell can hold a fresh closure now.
            // Only a definition on every way to this copy rules out an alias.
            if !backwards && matches!(stored(f, jumped, pc, r), Stored::Value(Held::One(_))) { continue; }
            work.push(to);
        }
    }
    seen
}

pub fn module(m: &Module) -> Settled {
    if m.mentions_intrinsic(|id| id == Intrinsic::FunctionParts) { return Settled::default(); }
    let mut all = Variables::default();
    let (mut empties, mut never) = (BTreeSet::new(), BTreeSet::new());
    let mut written: Vec<Write> = vec![];
    // From one variable to another: captured values, and what variables hold when a value is captured.
    let (mut passed_on, mut contents): (Vec<(Place, Place)>, Vec<(Place, Place)>) = (vec![], vec![]);
    // The registers that hold a cell on some paths only, and tell which.
    let mut tested: Vec<Place> = vec![];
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
        // A closure may capture only a copy. Follow copies back to the cell, then forward to all its aliases.
        let mut cells = Vec::new();
        let mut sources = None;
        for i in &f.code {
            match i.op {
                Op::NewCell { dst, .. } if !captured.is_empty() => {
                    let origins = sources.get_or_insert_with(|| through_copies(f, &jumped, captured.keys().copied().collect(), true));
                    if origins.contains(&dst) { cells.push(dst); }
                }
                Op::CaptureOf { dst, cell: true, .. } => cells.push(dst),
                Op::GetCell { cell, .. } | Op::SetCell { cell, .. } if captured.contains_key(&cell) => cells.push(cell),
                _ => {}
            }
        }
        for r in through_copies(f, &jumped, cells, false) { captured.insert(r, true); }
        let is_cell = |r: &Reg| captured.get(r) == Some(&true);
        for &r in captured.keys().filter(|r| is_cell(r)) { all.uses(Place::Register(id, r), true); }
        let sources = if captured.values().any(|&cell| !cell) { Some(Sources::of(f, &jumped)) } else { None };
        let start = if captured.values().any(|&cell| cell) { Start::of(f, &jumped) } else { Start::default() };
        never.extend(start.filled.iter().map(|&pc| (id, pc)));
        for h in f.frame_handler.iter().map(|h| h.value).chain(f.code.iter().filter_map(|i| match i.op { Op::Enter { value, .. } => Some(value), _ => None })) {
            if is_cell(&h) { all.open(Place::Register(id, h)); }
        }
        for &r in captured.keys().filter(|&r| *r < super::live::inputs(f) && is_cell(r)) { all.open(Place::Register(id, r)); }
        for (pc, i) in f.code.iter().enumerate() {
            match &i.op {
                Op::Closure { dst, function, captures } => {
                    if is_cell(dst) { all.open(Place::Register(id, *dst)); }
                    for (index, c) in captures.iter().enumerate() {
                        let to = Place::Capture(*function, index);
                        match (c, &sources) {
                            (Capture::Outer(i), _) => passed_on.push((Place::Capture(id, *i), to)),
                            (Capture::Reg(r), Some(sources)) if !is_cell(r) => {
                                let mut work = vec![(pc, *r)];
                                let mut seen = BTreeSet::new();
                                while let Some((pc, r)) = work.pop() {
                                    if !seen.insert((pc, r)) { continue; }
                                    let Some((writes, start)) = sources.before(pc, r) else { all.open(to); break };
                                    if start { all.store(to, Stored::Nil); }
                                    for at in writes {
                                        match &f.code[at].op {
                                            Op::Copy { src, .. } if !is_cell(src) => work.push((at, *src)),
                                            Op::GetCapture { index, .. } => passed_on.push((Place::Capture(id, *index), to)),
                                            Op::CaptureOf { function, index, cell: false, .. } => passed_on.push((Place::Capture(*function, *index), to)),
                                            Op::GetCapturedCell { index, .. } => contents.push((Place::Capture(id, *index), to)),
                                            Op::GetStatic { index, .. } => contents.push((Place::Static(*index), to)),
                                            Op::GetCell { cell, .. } if is_cell(cell) => contents.push((Place::Register(id, *cell), to)),
                                            Op::Clear { .. } => all.store(to, Stored::Nil),
                                            Op::Closure { function, .. } => all.store(to, Stored::Value(Held::One(*function))),
                                            op => match match op {
                                                Op::Const { value, .. } => constant(value),
                                                Op::Copy { src, .. } => stored(f, &jumped, at, *src),
                                                _ => Stored::Value(Held::Any),
                                            } {
                                                Stored::Value(Held::Any) => all.open(to),
                                                what => all.store(to, what),
                                            },
                                        }
                                    }
                                }
                            }
                            (Capture::Reg(r), _) => all.same(to, Place::Register(id, *r)),
                        }
                    }
                }
                Op::CaptureOf { dst, function, index, cell: true, .. } => all.same(Place::Capture(*function, *index), Place::Register(id, *dst)),
                Op::CaptureOf { dst, function, index, .. } => {
                    all.uses(Place::Capture(*function, *index), false);
                    if is_cell(dst) { all.same(Place::Capture(*function, *index), Place::Register(id, *dst)); }
                }
                Op::GetCapture { dst, index } => {
                    all.uses(Place::Capture(id, *index), false);
                    if is_cell(dst) { all.same(Place::Capture(id, *index), Place::Register(id, *dst)); }
                }
                // A copy of what is no cell at that point.
                Op::Copy { dst, src } if is_cell(src) && !is_cell(dst) => {}
                Op::Copy { dst, src } if is_cell(src) => all.same(Place::Register(id, *src), Place::Register(id, *dst)),
                // The register lets go of the cell. The variable stays.
                Op::Release { src } if is_cell(src) => {}
                Op::NewCell { dst, src } => {
                    if is_cell(dst) {
                        let what = stored(f, &jumped, pc, *src);
                        let empty = !matches!(what, Stored::Value(_));
                        if empty { empties.insert((id, pc)); }
                        written.push(Write { place: Place::Register(id, *dst), pc, made: true, empty });
                        if !empty || !start.filled.contains(&pc) { all.store(Place::Register(id, *dst), what); }
                    }
                    if is_cell(src) { all.open(Place::Register(id, *src)); }
                }
                Op::SetCell { cell: to, src } => {
                    if is_cell(to) {
                        let what = stored(f, &jumped, pc, *src);
                        let empty = !matches!(what, Stored::Value(_));
                        if empty { empties.insert((id, pc)); }
                        written.push(Write { place: Place::Register(id, *to), pc, made: false, empty });
                        all.store(Place::Register(id, *to), what);
                    }
                    if is_cell(src) { all.open(Place::Register(id, *src)); }
                }
                Op::GetCell { dst, .. } => if is_cell(dst) { all.open(Place::Register(id, *dst)); },
                Op::SetCapturedCell { index, src } => {
                    all.uses(Place::Capture(id, *index), true);
                    let what = stored(f, &jumped, pc, *src);
                    let empty = !matches!(what, Stored::Value(_));
                    if empty { empties.insert((id, pc)); }
                    written.push(Write { place: Place::Capture(id, *index), pc, made: false, empty });
                    all.store(Place::Capture(id, *index), what);
                    if is_cell(src) { all.open(Place::Register(id, *src)); }
                }
                Op::SetStatic { index, src } => {
                    all.uses(Place::Static(*index), true);
                    let what = stored(f, &jumped, pc, *src);
                    if !matches!(what, Stored::Value(_)) { empties.insert((id, pc)); }
                    all.store(Place::Static(*index), what);
                    if is_cell(src) { all.open(Place::Register(id, *src)); }
                }
                Op::GetStatic { dst, index, .. } => {
                    all.uses(Place::Static(*index), true);
                    if is_cell(dst) { all.open(Place::Register(id, *dst)); }
                }
                Op::GetCapturedCell { dst, index } => {
                    all.uses(Place::Capture(id, *index), true);
                    if is_cell(dst) { all.open(Place::Register(id, *dst)); }
                }
                Op::Const { value: Const::Nil | Const::Hole, .. } | Op::Clear { .. } => {}
                Op::BranchNil { test, .. } => if is_cell(test) { tested.push(Place::Register(id, *test)); },
                // A cell is no value to read, and what else is written is not known.
                op => op.visit(&mut |r, _| if is_cell(&r) { all.open(Place::Register(id, r)); }),
            }
        }
    }
    let mut sealed = vec![true; m.functions.len()];
    for id in open {
        sealed[id] = false;
        for i in 0..m.functions[id].captures { all.open(Place::Capture(id, i)); }
    }
    // Whoever has the cell of a variable has the variable itself.
    loop {
        let mut more = false;
        for &(a, b) in &passed_on {
            let (x, y) = (all.of(a), all.of(b));
            if x != y && (all.uses[x][1] || all.uses[y][1]) { all.same(a, b); more = true; }
        }
        if !more { break; }
    }
    for (from, _) in &contents {
        let at = all.of(*from);
        if all.uses[at] == [true; 2] { all.open(*from); }
    }
    let flows: Vec<(usize, usize)> = passed_on.iter().chain(&contents).map(|&(a, b)| (all.of(a), all.of(b))).filter(|(a, b)| a != b).collect();
    while flows.iter().fold(false, |more, &(from, to)| all.flow(from, to) || more) {}
    let tested: BTreeSet<usize> = tested.into_iter().map(|p| all.of(p)).collect();
    let mut out = Settled {
        functions: m.functions.iter().map(|f| vec![None; f.captures]).collect(), empties, unseen: never, sealed, statics: vec![Fixed::default(); m.statics], variables: all.parents.len(), ..Settled::default()
    };
    for p in all.places.keys().copied().collect::<Vec<_>>() {
        let at = all.of(p);
        // Whoever has the cell itself can store in it.
        if all.uses[at] == [true; 2] { continue; }
        if all.uses[at] == [false, true] && !all.open[at] && !tested.contains(&at) { out.shared.insert(p, at); }
        if all.uses[at] == [false, true] && !all.open[at] && !all.gaps[at].nil {
            let cell = Cell { variable: at, hole: all.gaps[at].hole };
            match p {
                Place::Capture(f, i) => { out.cells.insert((f, i), cell); }
                Place::Register(f, r) => { out.cell_registers.insert((f, r), cell); }
                Place::Static(i) => if let Some(fixed) = out.statics.get_mut(i) { fixed.cell = Some(cell); },
            }
        }
        if !all.uses[at][1] && !all.open[at] && !all.gaps[at].nil && !all.gaps[at].hole {
            if let Place::Capture(f, i) = p { out.certain.insert((f, i)); }
        }
        let gaps = all.gaps[at];
        if matches!(all.held[at], Held::Nothing) && gaps.nil && !gaps.hole && !all.open[at] { out.nils.insert(p); }
        match (&all.held[at], p) {
            (Held::One(g), Place::Capture(f, i)) => if let Some(slot) = out.functions[f].get_mut(i) { *slot = Some(*g); },
            (Held::One(g), Place::Register(f, r)) => { out.registers.insert((f, r), *g); }
            (Held::Value(c), Place::Capture(f, i)) => { out.constants.insert((f, i), c.clone()); }
            (Held::One(g), Place::Static(i)) => if let Some(fixed) = out.statics.get_mut(i) { fixed.function = Some(*g); },
            (Held::Value(c), Place::Static(i)) => if let Some(fixed) = out.statics.get_mut(i) { fixed.constant = Some(c.clone()); },
            _ => {}
        }
    }
    written.retain(|w| !tested.contains(&all.of(w.place)));
    later(m, all, &written, &mut out);
    out
}

/// A store in a cell, with the cell itself when it is made there.
struct Write { place: Place, pc: usize, made: bool, empty: bool }

/// A cell that is made empty and gets its one value later in the same function.
struct Late { cell: Reg, made: usize, set: usize, variable: usize, value: Option<Const>, places: Vec<Place> }

/// Find the cells that get their one value after they were made, and who only runs after that.
fn later(m: &Module, mut all: Variables, written: &[Write], out: &mut Settled) {
    let mut stores: BTreeMap<usize, Vec<&Write>> = BTreeMap::new();
    for w in written { stores.entry(all.of(w.place)).or_default().push(w); }
    let mut late: BTreeMap<FuncId, Vec<Late>> = BTreeMap::new();
    let mut numbers: BTreeMap<usize, (FuncId, usize)> = BTreeMap::new();
    for (&variable, stores) in &stores {
        if all.uses[variable] != [false, true] || all.open[variable] { continue; }
        let (made, set) = match stores[..] { [a, b] if a.made => (a, b), [a, b] => (b, a), _ => continue };
        let (Place::Register(id, cell), true) = (made.place, made.place == set.place) else { continue };
        if !made.made || !made.empty || set.made || set.empty || made.pc >= set.pc { continue; }
        let value = match &all.held[variable] { Held::Value(c) => Some(c.clone()), _ => None };
        let list = late.entry(id).or_default();
        numbers.insert(variable, (id, list.len()));
        list.push(Late { cell, made: made.pc, set: set.pc, variable, value, places: vec![] });
    }
    if late.is_empty() { return; }
    for p in all.places.keys().copied().collect::<Vec<_>>() {
        let Some((id, at)) = numbers.get(&all.of(p)) else { continue };
        if let Some(late) = late.get_mut(id) { late[*at].places.push(p); }
    }
    for (id, mut late) in late {
        let f = &m.functions[id];
        let Some(passed) = passed(f, true) else { continue };
        let mut looked: BTreeMap<Reg, usize> = BTreeMap::new();
        for (pc, i) in f.code.iter().enumerate() { if let Op::GetCell { cell, .. } = i.op { looked.entry(cell).or_insert(pc); } }
        late.sort_by_key(|v| v.set);
        let mut running = Running { m, ran: vec![false; m.functions.len()], holds: BTreeMap::new() };
        let mut pc = 0;
        for v in late {
            while pc < v.set {
                if passed[pc] {
                    running.step(out, id, pc, true);
                    pc += 1;
                    continue;
                }
                // Control can come back here with what registers get further on.
                let end = (pc..f.code.len()).find(|&at| passed[at]).unwrap_or(f.code.len());
                loop {
                    let before = running.size();
                    for at in pc..end { running.step(out, id, at, false); }
                    if running.size() == before { break; }
                }
                pc = end;
            }
            // It is made once, and nothing goes around the store or back over it.
            if !passed[v.made] || !passed[v.set] { continue; }
            let late = |p: &Place| match *p {
                Place::Capture(g, _) => g != id && !running.ran[g],
                Place::Register(g, r) => g != id && !running.ran[g] || (g, r) == (id, v.cell),
                Place::Static(_) => false,
            };
            if v.places.iter().all(late) && looked.get(&v.cell).is_none_or(|&at| at > v.set) {
                let cell = Cell { variable: v.variable, hole: false };
                for p in &v.places {
                    match *p {
                        Place::Capture(g, i) => { out.cells.insert((g, i), cell); }
                        Place::Register(g, r) => { out.cell_registers.insert((g, r), cell); }
                        Place::Static(_) => {}
                    }
                }
            }
            for p in &v.places { if let Place::Capture(g, i) = *p { if late(p) { out.ready.insert((g, i)); } } }
            out.filled.insert((id, v.cell), (v.set, v.value));
        }
    }
}

/// The instructions that every path from the start passes before all behind them, and with `once` never again. None for
/// a function where that cannot be told.
pub(super) fn passed(f: &Function, once: bool) -> Option<Vec<bool>> { Some(around(f, &ways(f)?, once)) }

fn around(f: &Function, ways: &[Way], once: bool) -> Vec<bool> {
    let n = f.code.len();
    // How many ways lead around each instruction, as differences.
    let mut around = vec![0i64; n + 2];
    for &Way { from, to, error } in ways {
        let (first, end) = match (from < to, once) {
            // An instruction with an error did not do what it does.
            (true, false) if error => (from, to),
            (true, _) => (from + 1, to),
            (false, true) => (to, from + 1),
            (false, false) => continue,
        };
        around[first] += 1;
        around[end] -= 1;
    }
    let mut open = 0;
    around[..=n].iter().map(|d| { open += d; open == 0 }).collect()
}

/// How control gets elsewhere than to the next instruction.
struct Way { from: usize, to: usize, error: bool }

fn ways(f: &Function) -> Option<Vec<Way>> {
    if f.frame_handler.is_some() { return None; }
    let pads = pads(f, &Flow::of(f).ok()?);
    let mut out = vec![];
    for (from, i) in f.code.iter().enumerate() {
        if let Some(to) = i.op.target() { out.push(Way { from, to, error: false }); }
        if let Op::Enter { handler, .. } = i.op { out.push(Way { from, to: handler, error: false }); }
        out.extend(pads[from].iter().map(|&to| Way { from, to, error: true }));
    }
    Some(out)
}

/// The functions that can have run by some point of a function, as far as they can have closures that it made. Others
/// know nothing of its variables.
struct Running<'m> {
    m: &'m Module,
    ran: Vec<bool>,
    /// The functions whose closures a register can hold.
    holds: BTreeMap<Reg, BTreeSet<FuncId>>,
}

impl Running<'_> {
    /// `g` can run from now on, and so can all that it can call or hand on.
    fn run(&mut self, settled: &Settled, g: FuncId) {
        let mut work = vec![g];
        while let Some(g) = work.pop() {
            if std::mem::replace(&mut self.ran[g], true) { continue; }
            let f = &self.m.functions[g];
            work.extend((0..f.captures).filter_map(|i| settled.capture(g, i)));
            work.extend(f.code.iter().filter_map(|i| match i.op {
                Op::Closure { function, .. } => Some(function),
                Op::CaptureOf { function, index, .. } => settled.capture(function, index),
                _ => None,
            }));
        }
    }

    /// Grows with all that is known, but for what registers no longer hold.
    fn size(&self) -> usize { self.ran.iter().filter(|&&r| r).count() + self.holds.values().map(BTreeSet::len).sum::<usize>() }

    fn held(&self, r: Reg) -> Vec<FuncId> { self.holds.get(&r).into_iter().flatten().copied().collect() }

    /// Follow the instruction at `pc` of `id`. `always` says that all paths pass it, so that what it replaces is gone.
    fn step(&mut self, settled: &Settled, id: FuncId, pc: usize, always: bool) {
        let op = &self.m.functions[id].code[pc].op;
        // What a variable that only ever has closures of one function gets stays with those who have the variable.
        let mut lost: Vec<FuncId> = vec![];
        let new: Vec<FuncId> = match op {
            Op::Closure { function, captures, .. } => {
                for (i, c) in captures.iter().enumerate() {
                    if let Capture::Reg(r) = c { lost.extend(self.held(*r).into_iter().filter(|&g| settled.capture(*function, i) != Some(g))); }
                }
                vec![*function]
            }
            Op::Copy { src, .. } => self.held(*src),
            Op::GetCell { cell, .. } => settled.register(id, *cell).into_iter().collect(),
            Op::GetCapture { index, .. } | Op::GetCapturedCell { index, .. } => settled.capture(id, *index).into_iter().collect(),
            Op::CaptureOf { function, index, .. } => settled.capture(*function, *index).into_iter().collect(),
            Op::NewCell { dst: cell, src } | Op::SetCell { cell, src } => {
                lost.extend(self.held(*src).into_iter().filter(|&g| settled.register(id, *cell) != Some(g)));
                vec![]
            }
            op => {
                op.visit(&mut |r, written| if !written { lost.extend(self.held(r)); });
                vec![]
            }
        };
        for g in lost { self.run(settled, g); }
        op.visit(&mut |r, written| {
            if !written { return; }
            if always { self.holds.remove(&r); }
            if !new.is_empty() { self.holds.entry(r).or_default().extend(new.iter().copied()); }
        });
    }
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
        assert_eq!(held(&program(|b| { let x = b.reg(); b.copy(x, 1); b.set_global("x", x); }, |_| {})), None);
        // Another register that has it is one more way to store in it.
        let through = |src: Reg| move |b: &mut Builder| { let x = b.reg(); b.copy(x, 1); b.emit(Op::SetCell { cell: x, src }); };
        assert_eq!((held(&program(through(3), |_| {})), held(&program(through(2), |_| {}))), (None, Some(1)));
        let lets_go = |b: &mut Builder| { let x = b.reg(); b.copy(x, 1); b.emit(Op::Release { src: x }); b.constant(x, Const::Nil); };
        assert_eq!(held(&program(lets_go, |_| {})), Some(1));
        // Another closure of the same function is no other function, nor is taking it away.
        let again = |b: &mut Builder| { let f = b.reg(); b.emit(Op::Closure { dst: f, function: 1, captures: vec![] }); b.emit(Op::SetCell { cell: 1, src: f }); };
        assert_eq!(held(&program(again, |_| {})), Some(1));
        let unset = |b: &mut Builder| { let x = b.reg(); b.constant(x, Const::Nil); b.emit(Op::SetCell { cell: 1, src: x }); };
        assert_eq!(held(&program(unset, |_| {})), Some(1));
    }

    #[test]
    fn a_value_that_comes_out_of_a_closure_is_the_same_for_those_that_capture_it_again() {
        // `main` has a helper and a closure that captures it, takes it out of there again, and captures that.
        let of = |other: bool| {
            let mut main = Builder::new("main", 0);
            let (f, user, out, again) = (main.reg(), main.reg(), main.reg(), main.reg());
            main.emit(Op::Closure { dst: f, function: 1, captures: vec![] });
            main.emit(Op::Closure { dst: user, function: 2, captures: vec![Capture::Reg(f)] });
            main.emit(Op::CaptureOf { dst: out, closure: user, function: 2, index: 0, cell: false });
            if other { main.constant(out, Const::Num(1.0)); }
            main.emit(Op::Closure { dst: again, function: 2, captures: vec![Capture::Reg(out)] });
            main.ret([user, again]);
            let mut helper = Builder::new("helper", 1);
            helper.ret([0]);
            let mut user = Builder::new("user", 1);
            user.function().captures = 1;
            let g = user.reg();
            user.emit(Op::GetCapture { dst: g, index: 0 });
            user.ret([g]);
            held(&Module { init: vec![0], functions: [main, helper, user].into_iter().map(|b| b.finish().unwrap()).collect(), ..Module::default() })
        };
        assert_eq!((of(false), of(true)), (Some(1), None));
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
        assert_eq!([of(false, false), of(true, false), of(false, true)], [(Some(1), true), (None, false), (Some(1), false)]);
    }

    #[test]
    fn a_register_that_is_used_again_mixes_up_no_variables() {
        // `middle` captures `helper` and hands it on in the register that before or after has something else.
        // `again`: control comes back to the capture with that.
        let of = |before: bool, again: bool| {
            let mut main = Builder::new("main", 0);
            let (f, middle) = (main.reg(), main.reg());
            main.emit(Op::Closure { dst: f, function: 1, captures: vec![] });
            main.emit(Op::Closure { dst: middle, function: 2, captures: vec![Capture::Reg(f)] });
            main.ret([middle]);
            let mut helper = Builder::new("helper", 1);
            helper.ret([0]);
            let mut middle = Builder::new("middle", 1);
            middle.function().captures = 1;
            let (r, user, start) = (middle.reg(), middle.reg(), middle.label());
            let other = |b: &mut Builder| b.emit(Op::GetGlobal { dst: r, name: Const::text("x"), optional: false });
            if before { other(&mut middle); }
            middle.emit(Op::GetCapture { dst: r, index: 0 });
            middle.bind(start);
            middle.emit(Op::Closure { dst: user, function: 3, captures: vec![Capture::Reg(r)] });
            other(&mut middle);
            if again { middle.branch(0, true, start); }
            middle.ret([user, r]);
            let mut user = Builder::new("user", 1);
            user.function().captures = 1;
            let g = user.reg();
            user.emit(Op::GetCapture { dst: g, index: 0 });
            user.ret([g]);
            let all = module(&Module { init: vec![0], functions: [main, helper, middle, user].into_iter().map(|b| b.finish().unwrap()).collect(), ..Module::default() });
            [2, 3].map(|f| (all.capture(f, 0), all.certain(f, 0)))
        };
        assert_eq!(of(true, false), [(Some(1), true); 2]);
        assert_eq!(of(false, false), [(Some(1), true); 2]);
        assert_eq!(of(false, true), [(Some(1), true), (None, false)]);
    }

    #[test]
    fn a_way_out_or_a_handler_before_the_value_does_not_make_it_less_certain() {
        // `inside`: the value is made where an error of `main` can jump over it.
        let of = |inside: bool| {
            let mut main = Builder::new("main", 1);
            let (f, user, error, on, handler, done) = (main.reg(), main.reg(), main.reg(), main.label(), main.label(), main.label());
            main.branch(0, true, on);
            main.ret([0]);
            main.bind(on);
            main.enter(handler, error);
            main.set_global("x", 0);
            if inside { main.emit(Op::Closure { dst: f, function: 1, captures: vec![] }); }
            main.emit(Op::Leave);
            main.jump(done);
            main.bind(handler);
            main.bind(done);
            if !inside { main.emit(Op::Closure { dst: f, function: 1, captures: vec![] }); }
            main.branch(0, false, done);
            main.emit(Op::Closure { dst: user, function: 2, captures: vec![Capture::Reg(f)] });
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
        assert_eq!([of(false), of(true)], [(Some(1), true), (Some(1), false)]);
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

/// Leave out the tests for nil of captured variables that always hold a function. Returns the functions that changed.
fn functions(m: &mut Module, settled: &Settled) -> Vec<FuncId> {
    let mut changed = vec![];
    for (id, f) in m.functions.iter_mut().enumerate() {
        let holds = |op: &Op| match *op {
            Op::GetCapture { index, .. } => settled.certain(id, index) && settled.capture(id, index).is_some(),
            Op::GetCapturedCell { index, .. } => settled.ready(id, index) && settled.capture(id, index).is_some(),
            _ => false,
        };
        let tests = |op: &Op| if let Op::BranchNil { test, .. } = *op { Some(test) } else { None };
        if !f.code.iter().any(|i| tests(&i.op).is_some()) || !f.code.iter().any(|i| holds(&i.op)) { continue; }
        let straight = Straight::of(f);
        let found: Vec<usize> = (0..f.code.len()).filter(|&pc| tests(&f.code[pc].op)
            .and_then(|r| straight.origin(f, pc, r)).is_some_and(|(at, _)| holds(&f.code[at].op))).collect();
        for &pc in &found {
            if let Op::BranchNil { when, to, .. } = f.code[pc].op { f.code[pc].op = if when { Op::Nop } else { Op::Jump { to } }; }
        }
        if !found.is_empty() { changed.push(id); }
    }
    changed
}

/// Write the constant where a captured value or a cell is read that is never anything else and is never seen empty,
/// and see to it that nobody asks whether a function is there that always is. Returns the functions that changed.
pub(super) fn constants(m: &mut Module) -> Vec<FuncId> {
    let settled = module(m);
    let mut changed = functions(m, &settled);
    let always = |c: Option<Cell>| c.is_some_and(|c| !c.hole);
    let mut registers: BTreeMap<usize, Const> = BTreeMap::new();
    for (&(f, i), value) in &settled.constants {
        if let Some(cell) = settled.cell(f, i).filter(|c| !c.hole) { registers.insert(cell.variable, value.clone()); }
    }
    if settled.constants.is_empty() && settled.nils.is_empty() && !settled.filled.values().any(|v| v.1.is_some()) { return changed; }
    for (id, f) in m.functions.iter_mut().enumerate() {
        let mut found = Vec::new();
        let mut start = None;
        for (pc, i) in f.code.iter().enumerate() {
            let place = match i.op {
                Op::GetCapturedCell { dst, index } | Op::GetCapture { dst, index } => Some((dst, Place::Capture(id, index))),
                Op::GetCell { dst, cell, .. } => Some((dst, Place::Register(id, cell))),
                _ => None,
            };
            if let Some((dst, _)) = place.filter(|(_, place)| settled.nils.contains(place)) {
                found.push((pc, dst, Const::Nil));
                continue;
            }
            match i.op {
                Op::GetCapturedCell { dst, index } if settled.ready(id, index) || always(settled.cell(id, index)) => {
                    if let Some(value) = settled.constant(id, index) { found.push((pc, dst, value.clone())); }
                }
                Op::GetCapture { dst, index } if settled.certain(id, index) => {
                    if let Some(value) = settled.constant(id, index) { found.push((pc, dst, value.clone())); }
                }
                // The creator reads its own cell: only where it surely filled it.
                Op::GetCell { dst, cell, .. } => {
                    if let Some((set, Some(value))) = settled.filled.get(&(id, cell)) {
                        if *set < pc { found.push((pc, dst, value.clone())); }
                        continue;
                    }
                    let Some(value) = settled.cell_register(id, cell).filter(|c| !c.hole).and_then(|c| registers.get(&c.variable)) else { continue };
                    let start = start.get_or_insert_with(|| Start::of(f, &jumped(f)));
                    if start.ready.get(&cell).is_some_and(|&at| at < pc) { found.push((pc, dst, value.clone())); }
                }
                _ => {}
            }
        }
        if !found.is_empty() && !changed.contains(&id) { changed.push(id); }
        for (pc, dst, value) in found { f.code[pc].op = Op::Const { dst, value }; }
    }
    changed
}

#[cfg(test)]
mod later_tests {
    use super::*;
    use crate::ir::{Arith, Args, Builder, Results};

    /// The closure of `user` captures a register that held 7, or with `early` nothing yet, when it was made.
    #[test]
    fn a_captured_value_that_is_one_constant_is_written_where_it_is_read() {
        for early in [false, true] {
            let mut main = Builder::new("main", 0);
            let (value, user) = (main.reg(), main.reg());
            main.constant(value, Const::Num(7.0));
            if early { main.constant(value, Const::Nil); }
            main.emit(Op::Closure { dst: user, function: 1, captures: vec![Capture::Reg(value)] });
            main.ret([user]);
            let mut user = Builder::new("user", 0);
            user.function().captures = 1;
            let x = user.reg();
            user.emit(Op::GetCapture { dst: x, index: 0 });
            user.ret([x]);
            let functions = [main, user].into_iter().map(|b| b.finish().unwrap()).collect();
            let mut m = Module { init: vec![0], functions, ..Module::default() };
            assert_eq!(constants(&mut m), [1]);
            let Op::Const { value, .. } = &m.functions[1].code[0].op else { panic!("{m}") };
            assert_eq!(value, &if early { Const::Nil } else { Const::Num(7.0) });
        }
    }

    #[test]
    fn nobody_asks_whether_a_captured_function_is_there() {
        // With `early` the closure is made before the function that it captures.
        for early in [false, true] {
            let mut main = Builder::new("main", 0);
            let (value, user) = (main.reg(), main.reg());
            main.constant(value, Const::Nil);
            let make = |b: &mut Builder| b.emit(Op::Closure { dst: user, function: 1, captures: vec![Capture::Reg(value)] });
            if early { make(&mut main); }
            main.emit(Op::Closure { dst: value, function: 2, captures: vec![] });
            if !early { make(&mut main); }
            main.ret([user, value]);
            let mut user = Builder::new("user", 0);
            user.function().captures = 1;
            let (x, y, none) = (user.reg(), user.reg(), user.label());
            user.emit(Op::GetCapture { dst: x, index: 0 });
            user.copy(y, x);
            user.branch_nil(y, true, none);
            user.set_global("found", y);
            user.bind(none);
            user.ret(Args::none());
            let mut helper = Builder::new("helper", 0);
            helper.ret(Args::none());
            let functions = [main, user, helper].into_iter().map(|b| b.finish().unwrap()).collect();
            let mut m = Module { init: vec![0], functions, ..Module::default() };
            constants(&mut m);
            let left: Vec<bool> = m.functions[1].code.iter().filter_map(|i| match i.op {
                Op::BranchNil { .. } => Some(true),
                Op::Const { value: Const::Nil, .. } => Some(false),
                _ => None,
            }).collect();
            assert_eq!(left, if early { vec![false, true] } else { vec![] }, "{m}");
        }
    }

    /// `main` makes a cell without a value and `user` reads it. With `late`, something is stored in it at the end.
    #[test]
    fn a_cell_that_never_gets_a_value_is_read_as_a_constant() {
        for late in [false, true] {
            let mut main = Builder::new("main", 0);
            let (value, cell, user) = (main.reg(), main.reg(), main.reg());
            main.constant(value, Const::Nil);
            main.emit(Op::NewCell { dst: cell, src: value });
            main.emit(Op::Closure { dst: user, function: 1, captures: vec![Capture::Reg(cell)] });
            main.set_global("user", user);
            main.emit(Op::Call { callee: user, receiver: None, args: Args::none(), results: Results::NONE });
            main.constant(value, Const::Num(1.0));
            if late { main.emit(Op::SetCell { cell, src: value }); }
            main.ret([]);
            let mut user = Builder::new("user", 0);
            user.function().captures = 1;
            let x = user.reg();
            user.emit(Op::GetCapturedCell { dst: x, index: 0 });
            user.ret([x]);
            let functions = [main, user].into_iter().map(|b| b.finish().unwrap()).collect();
            let mut m = Module { init: vec![0], functions, ..Module::default() };
            assert_eq!(constants(&mut m), if late { vec![] } else { vec![1] }, "{m}");
        }
    }

    /// `main` makes the cell 1 without a value, a closure of `user` that reads it, does `before`, stores 7 in it and
    /// does `after`. `other` calls what it captures.
    fn program(before: impl FnOnce(&mut Builder), after: impl FnOnce(&mut Builder)) -> Module {
        let mut main = Builder::new("main", 0);
        let (value, cell, user) = (main.reg(), main.reg(), main.reg());
        main.constant(value, Const::Nil);
        main.emit(Op::NewCell { dst: cell, src: value });
        main.emit(Op::Closure { dst: user, function: 1, captures: vec![Capture::Reg(cell)] });
        before(&mut main);
        main.constant(value, Const::Num(7.0));
        main.emit(Op::SetCell { cell, src: value });
        after(&mut main);
        main.ret([user]);
        let mut user = Builder::new("user", 0);
        user.function().captures = 1;
        let x = user.reg();
        user.emit(Op::GetCapturedCell { dst: x, index: 0 });
        user.ret([x]);
        let mut other = Builder::new("other", 0);
        other.function().captures = 1;
        let f = other.reg();
        other.emit(Op::GetCapturedCell { dst: f, index: 0 });
        other.call(f, f, []);
        other.ret([f]);
        let functions = [main, user, other].into_iter().map(|b| b.finish().unwrap()).collect();
        Module { init: vec![0], rules: crate::ir::Rules::DOUBLE_NUMBERS, functions, ..Module::default() }
    }

    /// Whether `user` gets the constant.
    fn known(mut m: Module) -> bool {
        constants(&mut m);
        matches!(&m.functions[1].code[0].op, Op::Const { value: Const::Num(n), .. } if *n == 7.0)
    }

    /// A call of something unknown with these arguments.
    fn call(b: &mut Builder, args: impl Into<Args>) {
        let f = b.reg();
        b.get_global(f, "unknown");
        b.emit(Op::Call { callee: f, receiver: None, args: args.into(), results: Results::NONE });
    }

    #[test]
    fn a_function_that_nobody_got_yet_runs_after_the_store() {
        let m = program(|b| call(b, []), |b| call(b, [2]));
        assert!(module(&m).ready(1, 0));
        assert_eq!(module(&m).cell(1, 0).map(|c| c.hole), Some(false));
        assert!(known(m));
    }

    #[test]
    fn one_that_something_got_or_that_ran_can_find_nothing() {
        assert!(!known(program(|b| call(b, [2]), |_| {})));
        assert!(!known(program(|b| { let r = b.reg(); b.call(r, 2, []); }, |_| {})));
        assert!(!known(program(|b| b.set_global("kept", 2), |_| {})));
        assert!(!known(program(|b| { let r = b.reg(); b.copy(r, 2); b.set_global("kept", r); }, |_| {})));
        // In a register that a jump can leave as it was.
        assert!(!known(program(|b| {
            let (r, on) = (b.reg(), b.label());
            b.copy(r, 2);
            b.branch(0, true, on);
            b.constant(r, Const::Nil);
            b.bind(on);
            b.set_global("kept", r);
        }, |_| {})));
        // In one that gets it further on in a loop.
        assert!(!known(program(|b| {
            let r = b.reg();
            let head = b.here();
            b.set_global("kept", r);
            b.copy(r, 2);
            b.branch(0, true, head);
        }, |_| {})));
        // Replaced on every path.
        assert!(known(program(|b| { let r = b.reg(); b.copy(r, 2); b.constant(r, Const::Nil); b.set_global("kept", r); }, |_| {})));
    }

    /// The function 2 gets `user` through a cell, and `then` does something with a closure of it in the given register.
    fn through(then: impl FnOnce(&mut Builder, Reg)) -> Module {
        program(|b| {
            let (nil, held, other) = (b.reg(), b.reg(), b.reg());
            b.constant(nil, Const::Nil);
            b.emit(Op::NewCell { dst: held, src: nil });
            b.emit(Op::Closure { dst: other, function: 2, captures: vec![Capture::Reg(held)] });
            b.emit(Op::SetCell { cell: held, src: 2 });
            then(b, other);
        }, |_| {})
    }

    #[test]
    fn a_function_is_found_through_the_variables_of_others() {
        assert!(known(through(|b, _| call(b, []))));
        assert!(!known(through(|b, other| call(b, [other]))));
    }

    #[test]
    fn a_store_that_can_be_passed_by_or_run_again_proves_nothing() {
        // A way around it.
        let mut main = Builder::new("main", 0);
        let (value, cell, user) = (main.reg(), main.reg(), main.reg());
        main.constant(value, Const::Nil);
        main.emit(Op::NewCell { dst: cell, src: value });
        main.emit(Op::Closure { dst: user, function: 1, captures: vec![Capture::Reg(cell)] });
        let on = main.label();
        main.branch(0, true, on);
        main.constant(value, Const::Num(7.0));
        main.emit(Op::SetCell { cell, src: value });
        main.bind(on);
        main.ret([user]);
        let mut m = program(|_| {}, |_| {});
        m.functions[0] = main.finish().unwrap();
        assert!(!known(m));
        // An error before it, which a handler behind it gets.
        let mut m = program(|_| {}, |_| {});
        let mut main = Builder::new("main", 0);
        let (value, cell, user, error, handler) = (main.reg(), main.reg(), main.reg(), main.reg(), main.label());
        main.constant(value, Const::Nil);
        main.emit(Op::NewCell { dst: cell, src: value });
        main.emit(Op::Closure { dst: user, function: 1, captures: vec![Capture::Reg(cell)] });
        main.enter(handler, error);
        call(&mut main, []);
        main.leave();
        main.constant(value, Const::Num(7.0));
        main.emit(Op::SetCell { cell, src: value });
        main.bind(handler);
        main.ret([user]);
        m.functions[0] = main.finish().unwrap();
        assert!(!known(m));
        // One that gives back its cells and makes new ones.
        let mut m = program(|_| {}, |_| {});
        let mut main = Builder::new("main", 0);
        let (value, cell, user) = (main.reg(), main.reg(), main.reg());
        let head = main.here();
        main.constant(value, Const::Nil);
        main.emit(Op::NewCell { dst: cell, src: value });
        main.emit(Op::Closure { dst: user, function: 1, captures: vec![Capture::Reg(cell)] });
        main.branch(user, false, head);
        main.constant(value, Const::Num(7.0));
        main.emit(Op::SetCell { cell, src: value });
        main.ret([user]);
        m.functions[0] = main.finish().unwrap();
        assert!(!known(m));
    }

    #[test]
    fn a_second_value_ends_it() {
        assert!(!known(program(|_| {}, |b| { let x = b.reg(); b.constant(x, Const::Num(8.0)); b.emit(Op::SetCell { cell: 1, src: x }); })));
        assert!(!known(program(|_| {}, |b| { let x = b.reg(); b.constant(x, Const::Nil); b.emit(Op::SetCell { cell: 1, src: x }); })));
    }

    #[test]
    fn a_read_before_the_store_finds_what_is_there() {
        let read = |b: &mut Builder| { let x = b.reg(); b.emit(Op::GetCell { dst: x, cell: 1, unset: true }); b.set_global("log", x); };
        let mut m = program(read, read);
        // Its own function finds it empty, so nothing is known of the cell as a whole.
        assert_ne!(module(&m).cell(1, 0).map(|c| c.hole), Some(false));
        constants(&mut m);
        let reads: Vec<bool> = m.functions[0].code.windows(2).filter(|w| matches!(w[1].op, Op::SetGlobal { .. }))
            .map(|w| matches!(w[0].op, Op::Const { .. })).collect();
        assert_eq!(reads, [false, true]);
        assert!(matches!(m.functions[1].code[0].op, Op::Const { .. }));
    }

    #[test]
    fn what_is_computed_from_constants_is_one() {
        // A second variable that gets twice the first, and a function that reads it.
        let mut m = program(|_| {}, |b| {
            let (nil, twice, x, f) = (b.reg(), b.reg(), b.reg(), b.reg());
            b.constant(nil, Const::Nil);
            b.emit(Op::NewCell { dst: twice, src: nil });
            b.emit(Op::Closure { dst: f, function: 3, captures: vec![Capture::Reg(twice)] });
            b.emit(Op::GetCell { dst: x, cell: 1, unset: false });
            b.binary(x, Arith::Mul, x, Const::Num(2.0));
            b.emit(Op::SetCell { cell: twice, src: x });
            b.set_global("kept", f);
        });
        let user = m.functions[1].clone();
        m.functions.push(user);
        m.prepare().unwrap();
        let read = m.functions.iter().filter(|f| f.name == "user").filter(|f| f.code.iter().any(|i| matches!(i.op, Op::Const { value: Const::Num(n), .. } if n == 14.0)));
        assert_eq!(read.count(), 1, "{m}");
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
        assert!(matches!(becomes(sample(Const::Nil, |_, _, _| {})), Some(Const::Nil)));
        assert!(matches!(becomes(sample(Const::Bool(true), |b, c, v| set(b, c, v, Const::Bool(true)))), Some(Const::Bool(true))));
    }

    #[test]
    fn the_type_of_a_captured_cell_is_that_of_all_that_is_stored() {
        use super::super::{infer, Type};
        let of = |m: Module| infer::module(&m)[1].cell(0);
        assert_eq!(of(sample(Const::Num(0.0), |b, c, v| set(b, c, v, Const::Num(2.0)))), Type::Num);
        assert_eq!(of(sample(Const::Nil, |b, c, v| set(b, c, v, Const::Num(2.0)))), Type::Num);
        // A test of whether it is there tells nothing about what it holds.
        let tested = sample(Const::Num(0.0), |b, c, v| {
            let end = b.label();
            b.emit(Op::BranchNil { test: c, when: true, empty: false, to: end });
            set(b, c, v, Const::Num(2.0));
            b.bind(end);
        });
        let settled = module(&tested);
        assert_eq!((settled.shared(1, 0), of(tested)), (None, Type::Num));
        // Something else, a value it is seen without, or a cell that others have.
        assert_eq!(of(sample(Const::Num(0.0), |b, c, v| set(b, c, v, Const::Bool(true)))), Type::Any);
        assert_eq!(of(sample(Const::Num(0.0), |b, c, v| set(b, c, v, Const::Nil))), Type::Any);
        assert_eq!(of(sample(Const::Num(0.0), |b, c, v| set(b, c, v, Const::Hole))), Type::Any);
        assert_eq!(of(sample(Const::Num(0.0), |b, c, _| b.set_global("cell", c))), Type::Any);
    }

    #[test]
    fn a_cell_that_can_be_seen_empty_or_changes_is_read() {
        // Something that has the closure, in register 2, runs before the cell is filled.
        let called = |with: bool| move |b: &mut Builder, cell: Reg, value: Reg| {
            let f = b.reg();
            b.get_global(f, "other");
            b.call(f, f, if with { vec![2] } else { vec![] });
            set(b, cell, value, Const::Num(1.0));
        };
        assert!(becomes(sample(Const::Nil, called(true))).is_none());
        assert!(becomes(sample(Const::Hole, called(true))).is_none());
        assert!(becomes(sample(Const::Nil, called(false))).is_some());
        // Making a map can run the hash of a key.
        assert!(becomes(sample(Const::Nil, |b, cell, value| {
            let map = b.reg();
            b.emit(Op::New { dst: map, kind: abi::MAP, items: vec![value, 2] });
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
        // The closure only runs later.
        assert!(matches!(m.functions[1].code[0].op, Op::Const { .. }));
    }

    #[test]
    fn a_constant_that_can_be_unset_is_only_known_once_it_is_set() {
        let m = sample(Const::Nil, |b, cell, value| {
            let f = b.reg();
            b.get_global(f, "other");
            b.call(f, f, [2]);
            set(b, cell, value, Const::Num(1.0));
        });
        let settled = module(&m);
        assert!(matches!(settled.constant(1, 0), Some(Const::Num(n)) if *n == 1.0));
        assert_eq!(settled.cell(1, 0), None);
    }
}
