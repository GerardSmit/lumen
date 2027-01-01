//! Building IR: an insertion cursor plus SSA construction for mutable variables.
//!
//! Front ends describe locals as [`Variable`]s and call [`FunctionBuilder::def_var`] /
//! [`FunctionBuilder::use_var`]; the builder turns them into SSA values and block parameters
//! with the algorithm of Braun et al., "Simple and Efficient Construction of Static Single
//! Assignment Form" (CC 2013). A block must be *sealed* once all its predecessors are known;
//! reads in unsealed blocks create provisional parameters that are completed on sealing.
//! Parameters that turn out to be trivial (every incoming argument is the same value) are left
//! in place and removed by [`crate::opt::simplify_params`].

use crate::ir::*;
use std::cell::Cell;

/// A front-end mutable variable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Variable(pub u32);

const NONE: u32 = u32::MAX;
/// How deep reads of a variable nest before the rest of the work is put on a list.
const MAX_NESTED: u32 = 64;
/// Blocks a read passes before it leaves the answer on one.
const NOTE_EVERY: u32 = 32;

/// A set of variables, where those with equal numbers modulo 128 count as one.
type Vars = u128;

fn bit(var: Variable) -> Vars {
    1 << (var.0 % 128)
}

/// An edge to a block, and the one that was added to the block before it.
struct Edge {
    from: Block,
    term: Inst,
    to: Block,
    before: u32,
}

struct BlockState {
    sealed: bool,
    /// Whether the block is in the layout yet (`switch_to_block` appends it once).
    laid_out: bool,
    /// See [`FunctionBuilder::head_block`].
    head: bool,
    /// Its predecessors were all there when it was reached, so none comes after it.
    forward: bool,
    /// It was reached without any: its code is not part of the function.
    dead: bool,
    /// The last of the edges to it; one per terminator even if that targets the block twice.
    last_edge: u32,
    n_preds: u32,
    /// Parameters the front end declared itself (these come first).
    explicit_params: u32,
    /// The block every way here goes through last, and how many blocks are above it.
    over: u32,
    depth: u32,
    /// One further up, so that a few steps lead to any of those above.
    far: u32,
    /// What may be defined between `over` and here.
    between: Vars,
    /// What the block itself defines.
    writes: Vars,
    /// What `defs` has an entry for.
    noted: Vars,
    /// How many of [`Work::incomplete`] are its own.
    incomplete: u32,
    /// The last [`Work::walk`] that came by.
    walk: u32,
}

impl BlockState {
    fn new() -> BlockState {
        BlockState {
            sealed: false,
            laid_out: false,
            head: false,
            forward: false,
            dead: false,
            last_edge: NONE,
            n_preds: 0,
            explicit_params: 0,
            over: NONE,
            depth: 0,
            far: NONE,
            between: 0,
            writes: 0,
            noted: 0,
            walk: 0,
            incomplete: 0,
        }
    }
}

/// The terminator `term` at the end of `from` goes to `to`, whose state is `st`: whether that is too
/// late.
fn connect(st: &mut BlockState, edges: &mut Vec<Edge>, (from, term): (Block, Inst), to: Block) -> bool {
    debug_assert!(!st.sealed, "branch to sealed {to}");
    edges.push(Edge { from, term, to, before: st.last_edge });
    st.last_edge = edges.len() as u32 - 1;
    st.n_preds += 1;
    st.sealed
}

/// Something about a value that holds from the end of a block on ([`FunctionBuilder::learn`]), and what
/// was learnt of it before.
struct Learnt {
    of: Value,
    what: u64,
    block: Block,
    before: u32,
}

/// What [`FunctionBuilder::abandon`] goes back to.
pub struct Mark {
    block: Block,
    insts: usize,
    layout: usize,
    edges: usize,
    learnt: usize,
    consts: usize,
}

/// See [`FunctionBuilder::known_cell`].
struct KnownCell {
    addr: Value,
    words: [Value; 2],
}

/// What a builder keeps about the function, in memory that the next one on this thread takes over.
#[derive(Default)]
struct Work {
    var_types: Vec<Type>,
    blocks: Vec<BlockState>,
    /// Constants defined so far, each once at the top of the entry block (which dominates every
    /// use). The backends rematerialize constants at their uses, so sharing one definition
    /// costs no register pressure and keeps large functions' IR small.
    consts: lumen_common::fasthash::FastMap<(Type, u64), Value>,
    edges: Vec<Edge>,
    /// How many blocks with several predecessors were reached so far.
    walk: u32,
    /// The value of a variable at the end of a block (as far as built), by both.
    defs: lumen_common::fasthash::FastMap<u64, Value>,
    /// Parameters created for variables of blocks that are not sealed, completed by `seal_block`.
    incomplete: Vec<(Block, Variable)>,
    /// The values that meet in the blocks being read, reused between calls.
    met: Vec<Value>,
    /// Parameters whose arguments are still to be added, all for one variable: the parameters of a
    /// block get theirs in the order they were made.
    open: Vec<(Block, Variable)>,
    /// In the order of their addresses.
    cells: Vec<KnownCell>,
    learnt: Vec<Learnt>,
    /// The last of them about a value.
    learnt_last: lumen_common::fasthash::FastMap<u32, u32>,
    /// The parts of [`AliasClass::FIELDS`] by name.
    fields: lumen_common::fasthash::FastMap<u64, u8>,
}

/// The most blocks whose memory is kept.
const MAX_KEPT: usize = 1 << 11;

thread_local! {
    static WORK: Cell<Option<Box<Work>>> = const { Cell::new(None) };
}

impl Work {
    fn clear(&mut self) {
        self.var_types.clear();
        self.blocks.clear();
        self.consts.clear();
        self.edges.clear();
        self.walk = 0;
        self.defs.clear();
        self.incomplete.clear();
        self.met.clear();
        self.open.clear();
        self.cells.clear();
        self.learnt.clear();
        self.learnt_last.clear();
        self.fields.clear();
    }
}

pub struct FunctionBuilder<'a> {
    pub func: &'a mut Function,
    cur: Option<Block>,
    work: Box<Work>,
    /// See [`FunctionBuilder::forward_blocks`].
    forward: bool,
    /// How many of the edges are of blocks that [`FunctionBuilder::abandon`] goes back to.
    marked: usize,
    /// A block that got a predecessor after it was sealed.
    late: Option<Block>,
    nested: u32,
    /// How many of the entry block's first instructions are pooled constants.
    n_consts: usize,
    source: SourcePosition,
    /// See [`FunctionBuilder::name_field`].
    field: AliasClass,
    /// See [`FunctionBuilder::written_meanwhile`].
    meanwhile: AliasSet,
}

impl Drop for FunctionBuilder<'_> {
    fn drop(&mut self) {
        let mut work = std::mem::take(&mut self.work);
        if work.blocks.capacity() <= MAX_KEPT {
            work.clear();
            // The thread may be ending.
            let _ = WORK.try_with(|w| w.set(Some(work)));
        }
    }
}

impl<'a> FunctionBuilder<'a> {
    pub fn new(func: &'a mut Function) -> FunctionBuilder<'a> {
        let mut work = WORK.with(Cell::take).unwrap_or_default();
        work.blocks.resize_with(func.blocks.len(), BlockState::new);
        FunctionBuilder {
            func,
            cur: None,
            work,
            forward: false,
            marked: 0,
            late: None,
            nested: 0,
            n_consts: 0,
            source: SourcePosition::default(),
            field: AliasClass::FIELDS,
            meanwhile: AliasSet::NONE,
        }
    }

    // ----- fields ----------------------------------------------------------------------------

    /// The class of the values of fields named `name`, which other names may share: there are few.
    pub fn field_part(&mut self, name: u64) -> AliasClass {
        let parts = AliasClass::FIELD_PARTS;
        let next = self.work.fields.len() % parts.len();
        AliasClass(*self.work.fields.entry(name).or_insert(parts.start() + next as u8))
    }

    /// Emit with `f` what reads or writes the value of a field named `name`, if that is known: see
    /// [`FunctionBuilder::field_class`].
    pub fn name_field<R>(&mut self, name: Option<u64>, f: impl FnOnce(&mut Self) -> R) -> R {
        let class = name.map_or(AliasClass::FIELDS, |name| self.field_part(name));
        let around = std::mem::replace(&mut self.field, class);
        let r = f(self);
        self.field = around;
        r
    }

    /// The class of the value of the field that is read or written here.
    pub fn field_class(&self) -> AliasClass {
        self.field
    }

    // ----- blocks ----------------------------------------------------------------------------

    /// From here on a block is only switched to when every branch to it has been emitted, which
    /// seals it, except those declared with [`FunctionBuilder::head_block`].
    pub fn forward_blocks(&mut self) {
        self.forward = true;
    }

    /// `block` gets branches after it is switched to: it is the head of a loop, or something branches
    /// to it once the function is built.
    pub fn head_block(&mut self, block: Block) {
        self.work.blocks[block.index()].head = true;
    }

    /// A block that was branched to when it could no longer be: the function is not valid.
    pub fn late_branch(&self) -> Option<Block> {
        self.late
    }

    /// The function as it is now, for [`FunctionBuilder::abandon`].
    pub fn mark(&mut self) -> Mark {
        self.marked = self.work.edges.len();
        let block = self.cur.expect("no current block");
        let insts = self.func.blocks[block.index()].insts.len();
        let (layout, edges, learnt) = (self.func.layout.len(), self.work.edges.len(), self.work.learnt.len());
        Mark { block, insts, layout, edges, learnt, consts: self.n_consts }
    }

    /// Go back to `mark`: what was emitted since is not part of the function.
    pub fn abandon(&mut self, mark: Mark) {
        for e in self.work.edges.drain(mark.edges..).rev() {
            let to = &mut self.work.blocks[e.to.index()];
            to.last_edge = e.before;
            to.n_preds -= 1;
        }
        for l in self.work.learnt.drain(mark.learnt..).rev() {
            self.work.learnt_last.insert(l.of.0, l.before);
        }
        self.func.layout.truncate(mark.layout);
        // The constants that came since are in front of what the entry block had.
        let consts = if self.func.layout.first() == Some(&mark.block) { self.n_consts - mark.consts } else { 0 };
        self.func.blocks[mark.block.index()].insts.truncate(mark.insts + consts);
        self.cur = Some(mark.block);
    }

    pub fn create_block(&mut self) -> Block {
        let b = self.func.create_block();
        self.work.blocks.push(BlockState::new());
        b
    }

    /// Create the entry block with the signature's parameters and switch to it.
    pub fn create_entry_block(&mut self) -> Block {
        let b = self.create_block();
        for ty in self.func.sig.params.clone() {
            self.append_block_param(b, ty);
        }
        self.switch_to_block(b);
        self.seal_block(b);
        b
    }

    /// Declare a parameter on `block`. All explicit parameters must be declared before any
    /// branch to the block is emitted.
    pub fn append_block_param(&mut self, block: Block, ty: Type) -> Value {
        let st = &mut self.work.blocks[block.index()];
        debug_assert!(
            st.n_preds == 0,
            "explicit parameter added after a branch"
        );
        debug_assert_eq!(
            st.explicit_params as usize,
            self.func.blocks[block.index()].params.len(),
            "explicit parameter added after an SSA parameter"
        );
        st.explicit_params += 1;
        self.func.append_block_param(block, ty)
    }

    pub fn block_params(&self, block: Block) -> &[Value] {
        &self.func.blocks[block.index()].params
    }

    /// Continue emitting into `block` (appended to the layout on first use).
    pub fn switch_to_block(&mut self, block: Block) {
        let st = &mut self.work.blocks[block.index()];
        if !st.laid_out {
            st.laid_out = true;
            st.dead = self.forward && st.n_preds == 0 && !st.head;
            if !st.dead {
                self.func.layout.push(block);
            }
            if self.forward {
                self.reach(block);
            }
        }
        self.cur = Some(block);
    }

    /// `block` is switched to with its predecessors known, or all but those of a loop's head.
    fn reach(&mut self, block: Block) {
        let mut over: Option<Block> = None;
        let mut at = self.work.blocks[block.index()].last_edge;
        while at != NONE {
            let e = &self.work.edges[at as usize];
            over = Some(over.map_or(e.from, |o| self.common(o, e.from)));
            at = e.before;
        }
        let mut between = 0;
        let head = self.work.blocks[block.index()].head;
        if head {
            between = Vars::MAX;
        } else if let Some(over) = over {
            self.work.walk += 1;
            let mut at = self.work.blocks[block.index()].last_edge;
            while at != NONE {
                let e = &self.work.edges[at as usize];
                let (from, before) = (e.from, e.before);
                (between, at) = (between | self.written(from, over), before);
            }
        }
        let depth = over.map_or(0, |o| self.work.blocks[o.index()].depth + 1);
        let far = over.map_or(NONE, |o| self.far(o));
        let st = &mut self.work.blocks[block.index()];
        st.over = over.map_or(NONE, |b| b.0);
        st.far = far;
        (st.depth, st.between) = (depth, between);
        (st.forward, st.sealed) = (!head, !head);
    }

    /// [`BlockState::far`] of a block right below `over`: the steps up from any block get longer as in a
    /// skew binary number, so that there are few to any depth.
    fn far(&self, over: Block) -> u32 {
        let of = |b: u32| self.work.blocks.get(b as usize).map_or((0, NONE), |st| (st.depth, st.far));
        let (depth, near) = of(over.0);
        let (middle, end) = of(near);
        if near != NONE && end != NONE && depth - middle == middle - of(end).0 { end } else { over.0 }
    }

    /// Whether every way to `b` goes through `a`.
    fn leads_to(&self, a: Block, mut b: Block) -> bool {
        let depth = self.work.blocks[a.index()].depth;
        loop {
            let st = &self.work.blocks[b.index()];
            if st.depth <= depth {
                return a == b;
            }
            let far = self.work.blocks.get(st.far as usize).is_some_and(|f| f.depth >= depth);
            b = Block(if far { st.far } else { st.over });
        }
    }

    /// Learn `what` of `v`, which holds from the end of the current block on.
    pub fn learn(&mut self, v: Value, what: u64) {
        let Some(block) = self.cur else { return };
        let before = self.work.learnt_last.insert(v.0, self.work.learnt.len() as u32).unwrap_or(NONE);
        self.work.learnt.push(Learnt { of: v, what, block, before });
    }

    /// What was last learnt of `v` that holds at the end of `block`.
    pub fn learnt_at(&self, v: Value, block: Block) -> Option<u64> {
        let mut at = *self.work.learnt_last.get(&v.0)?;
        while let Some(l) = self.work.learnt.get(at as usize) {
            if self.leads_to(l.block, block) {
                return Some(l.what);
            }
            at = l.before;
        }
        None
    }

    /// What was last learnt of `v` that holds here.
    pub fn learnt(&self, v: Value) -> Option<u64> {
        self.learnt_at(v, self.cur?)
    }

    /// The last block that every way to `a` and every way to `b` goes through.
    fn common(&self, mut a: Block, mut b: Block) -> Block {
        while a != b {
            let (x, y) = (&self.work.blocks[a.index()], &self.work.blocks[b.index()]);
            if x.over == NONE && y.over == NONE {
                return self.func.entry();
            }
            let up = x.depth >= y.depth && x.over != NONE;
            if up { a = Block(x.over) } else { b = Block(y.over) }
        }
        a
    }

    /// What may be defined on the ways from the end of `over` to the end of `at`, up to a block that this
    /// [`Work::walk`] came by before: what is above that is known, and many ways share it.
    fn written(&mut self, mut at: Block, over: Block) -> Vars {
        let mut vars = 0;
        while at != over {
            let st = &mut self.work.blocks[at.index()];
            if st.walk == self.work.walk {
                break;
            }
            st.walk = self.work.walk;
            vars |= st.writes | st.between;
            if st.over == NONE {
                return Vars::MAX;
            }
            at = Block(st.over);
        }
        vars
    }

    pub fn current_block(&self) -> Option<Block> {
        self.cur
    }

    /// Mark the current block rarely executed.
    pub fn mark_cold(&mut self) {
        if let Some(b) = self.cur {
            self.func.blocks[b.index()].cold = true;
        }
    }

    /// `block` leaves the loop that `header` heads for good, from the start of an iteration
    /// ([`crate::ir::BlockData::leaves`]).
    pub fn mark_leaves(&mut self, header: Block, block: Block) {
        self.func.blocks[header.index()].leaves = Some(block);
    }

    /// The current block heads a loop that runs few iterations per entry
    /// ([`crate::ir::BlockData::few_trips`]), always `trips` when that is not 0.
    pub fn mark_few_trips(&mut self, trips: u8) {
        if let Some(b) = self.cur {
            self.func.blocks[b.index()].few_trips = true;
            self.func.blocks[b.index()].trips = trips;
        }
    }

    /// The current block heads a loop that runs many iterations per entry.
    pub fn mark_many_trips(&mut self) {
        if let Some(b) = self.cur {
            self.func.blocks[b.index()].many_trips = true;
        }
    }

    /// Whether the current block already ends in a terminator.
    pub fn is_filled(&self) -> bool {
        match self.cur {
            Some(b) => self.func.terminator(b).is_some(),
            None => true,
        }
    }

    /// Whether a branch goes to `block` so far.
    pub fn is_reached(&self, block: Block) -> bool {
        self.work.blocks[block.index()].n_preds != 0
    }

    /// Declare that every predecessor of `block` has been emitted.
    pub fn seal_block(&mut self, block: Block) {
        if self.work.blocks[block.index()].sealed {
            return;
        }
        if self.work.blocks[block.index()].incomplete != 0 {
            let mut vars = Vec::new();
            self.work.incomplete.retain(|&(b, var)| {
                if b == block {
                    vars.push(var);
                }
                b != block
            });
            for var in vars {
                self.work.open.push((block, var));
                self.close();
            }
        }
        self.work.blocks[block.index()].sealed = true;
    }

    pub fn seal_all_blocks(&mut self) {
        for i in 0..self.work.blocks.len() {
            self.seal_block(Block(i as u32));
        }
    }

    // ----- variables -------------------------------------------------------------------------

    pub fn declare_var(&mut self, ty: Type) -> Variable {
        self.work.var_types.push(ty);
        Variable(self.work.var_types.len() as u32 - 1)
    }

    pub fn var_type(&self, var: Variable) -> Type {
        self.work.var_types[var.0 as usize]
    }

    pub fn def_var(&mut self, var: Variable, val: Value) {
        let block = self.cur.expect("no current block");
        debug_assert_eq!(
            self.func.value_type(val),
            self.var_type(var),
            "{var:?} type"
        );
        self.store_cell(val, block);
        self.work.blocks[block.index()].writes |= bit(var);
        self.note(block, var, val);
    }

    pub fn use_var(&mut self, var: Variable) -> Value {
        let block = self.cur.expect("no current block");
        let val = self.read(block, var);
        self.close();
        val
    }

    /// `var` is `val` at the end of `block`.
    fn note(&mut self, block: Block, var: Variable, val: Value) {
        self.work.blocks[block.index()].noted |= bit(var);
        self.work.defs.insert(u64::from(block.0) << 32 | u64::from(var.0), val);
    }

    fn noted(&self, block: Block, var: Variable) -> Option<Value> {
        if self.work.blocks[block.index()].noted & bit(var) == 0 {
            return None;
        }
        self.work.defs.get(&(u64::from(block.0) << 32 | u64::from(var.0))).copied()
    }

    /// A parameter of `block` for `var`, whose arguments the caller sees to.
    fn param(&mut self, block: Block, var: Variable) -> Value {
        let p = self.func.append_block_param(block, self.var_type(var));
        self.note(block, var, p);
        p
    }

    fn read(&mut self, block: Block, var: Variable) -> Value {
        self.read_on(block, var, 0)
    }

    /// [`FunctionBuilder::read`] at a block from which that of the read is `way` blocks away.
    fn read_on(&mut self, block: Block, var: Variable, way: usize) -> Value {
        let (mut at, mut passed) = (block, 0u32);
        let val = loop {
            if let Some(v) = self.noted(at, var) {
                break v;
            }
            if passed != 0 && passed % NOTE_EVERY == 0 {
                let way = way + passed as usize;
                // More than there are: they go round in a loop that nothing enters.
                let v = if way > self.work.blocks.len() { self.zero_at_entry(self.var_type(var)) } else { self.read_on(at, var, way) };
                self.note(at, var, v);
                break v;
            }
            passed += 1;
            let st = &self.work.blocks[at.index()];
            if !st.sealed {
                let p = self.param(at, var);
                self.work.blocks[at.index()].incomplete += 1;
                self.work.incomplete.push((at, var));
                break p;
            }
            if st.n_preds == 0 {
                // Unreachable (or the entry without a definition): any value will do.
                break self.zero_at_entry(self.var_type(var));
            }
            if st.forward && st.between & bit(var) == 0 {
                at = Block(st.over);
            } else if st.n_preds == 1 {
                at = self.work.edges[st.last_edge as usize].from;
            } else if !st.forward || self.nested == MAX_NESTED {
                let p = self.param(at, var);
                self.work.open.push((at, var));
                break p;
            } else {
                break self.meet(at, var);
            }
        };
        if at != block || passed != 0 {
            self.note(block, var, val);
        }
        val
    }

    /// `var` at the start of `block`, which has several predecessors and none that comes after
    /// it: a parameter only where they differ.
    fn meet(&mut self, block: Block, var: Variable) -> Value {
        self.nested += 1;
        let base = self.work.met.len();
        let mut at = self.work.blocks[block.index()].last_edge;
        while at != NONE {
            let Edge { from, before, .. } = self.work.edges[at as usize];
            let v = self.read(from, var);
            self.work.met.push(v);
            at = before;
        }
        self.nested -= 1;
        let first = self.work.met[base];
        if self.work.met[base..].iter().all(|&v| v == first) {
            self.work.met.truncate(base);
            self.note(block, var, first);
            return first;
        }
        let p = self.param(block, var);
        let mut at = self.work.blocks[block.index()].last_edge;
        for k in base..self.work.met.len() {
            let Edge { term, before, .. } = self.work.edges[at as usize];
            self.add_arg(term, block, self.work.met[k]);
            at = before;
        }
        self.work.met.truncate(base);
        p
    }

    /// A zero that dominates every use.
    fn zero_at_entry(&mut self, ty: Type) -> Value {
        let data = match ty {
            Type::I32 | Type::I64 => InstData::Iconst { ty, imm: 0 },
            Type::F32 => InstData::F32const { bits: 0 },
            Type::F64 => InstData::F64const { bits: 0 },
            Type::V128 => InstData::Vzero,
        };
        self.konst(ty, 0, data)
    }

    /// Append the arguments of the parameters in `open` to the branches of their blocks'
    /// predecessors.
    fn close(&mut self) {
        while let Some((block, var)) = self.work.open.pop() {
            let mut at = self.work.blocks[block.index()].last_edge;
            while at != NONE {
                let Edge { from, term, before, .. } = self.work.edges[at as usize];
                let arg = self.read(from, var);
                self.add_arg(term, block, arg);
                at = before;
            }
        }
    }

    fn add_arg(&mut self, term: Inst, block: Block, arg: Value) {
        self.func.insts[term.index()].for_each_successor_mut(|call| {
            if call.block == block {
                call.args.push(arg);
            }
        });
    }

    // ----- instructions ----------------------------------------------------------------------

    /// Apply to new instructions only. A shared constant retains its original site.
    pub fn set_source(&mut self, line: u32, column: u16) {
        self.source = SourcePosition { line, column };
    }

    fn push(&mut self, data: InstData) -> Inst {
        let block = self.cur.expect("no current block");
        debug_assert!(
            self.func.terminator(block).is_none(),
            "emitting into a filled block {block}"
        );
        let term = data.is_terminator();
        if !self.work.cells.is_empty() {
            data.for_each_arg(|v| self.store_cell(v, block));
        }
        let inst = self.func.make_inst(data);
        self.func.set_position(inst, self.source);
        self.func.blocks[block.index()].insts.push(inst);
        if term && !self.work.blocks[block.index()].dead {
            let succs = self.func.insts[inst.index()].successors();
            // A branch table can repeat a target arbitrarily often. Edges
            // appended since first belong to this terminator, so the last
            // incoming edge tells us if the target has already been seen.
            let first = self.work.edges.len();
            for c in succs.iter() {
                let s = c.block;
                let state = &mut self.work.blocks[s.index()];
                if state.last_edge != NONE && state.last_edge as usize >= first {
                    continue;
                }
                if connect(state, &mut self.work.edges, (block, inst), s) {
                    self.late = Some(s);
                }
            }
        }
        inst
    }

    fn push1(&mut self, data: InstData) -> Value {
        let inst = self.push(data);
        self.func.results(inst)[0]
    }

    /// Branch arguments for `block`'s explicit parameters; SSA parameters are appended later.
    fn call(&self, block: Block, args: &[Value]) -> BlockCall {
        let st = &self.work.blocks[block.index()];
        debug_assert_eq!(args.len(), st.explicit_params as usize, "argument count for {block}");
        // SSA parameters already created on an unsealed block are completed on sealing, which
        // also covers this new edge; on a sealed block no new edges may appear.
        BlockCall {
            block,
            args: args.into(),
        }
    }

    /// The pooled constant `data` (of type `ty`, bits `bits`): defined once in the entry block.
    fn konst(&mut self, ty: Type, bits: u64, data: InstData) -> Value {
        if let Some(&v) = self.work.consts.get(&(ty, bits)) {
            return v;
        }
        let Some(&entry) = self.func.layout.first() else {
            return self.push1(data);
        };
        let inst = self.func.make_inst(data);
        self.func.set_position(inst, self.source);
        self.func.blocks[entry.index()]
            .insts
            .insert(self.n_consts, inst);
        self.n_consts += 1;
        let v = self.func.results(inst)[0];
        self.work.consts.insert((ty, bits), v);
        v
    }
    pub fn iconst(&mut self, ty: Type, imm: i64) -> Value {
        debug_assert!(ty.is_int());
        let imm = if ty == Type::I32 {
            imm as i32 as i64
        } else {
            imm
        };
        self.konst(ty, imm as u64, InstData::Iconst { ty, imm })
    }
    /// An integer constant of its own (not pooled): for a placeholder patched after building.
    pub fn iconst_unique(&mut self, ty: Type, imm: i64) -> Value {
        debug_assert!(ty.is_int());
        let imm = if ty == Type::I32 {
            imm as i32 as i64
        } else {
            imm
        };
        self.push1(InstData::Iconst { ty, imm })
    }
    /// Give `v`, a [`FunctionBuilder::iconst_unique`], its value.
    pub fn set_unique(&mut self, v: Value, value: i64) {
        let ValueDef::Result(at, 0) = self.func.values[v.index()].def else { return };
        if let InstData::Iconst { imm, .. } = &mut self.func.insts[at.index()] {
            *imm = value;
        }
    }
    /// Load a relocatable address from a native AOT image's GOT.
    pub fn symbol_addr(&mut self, id: u32) -> Value {
        self.push1(InstData::SymbolAddr { id })
    }
    pub fn f32const(&mut self, v: f32) -> Value {
        self.f32const_bits(v.to_bits())
    }
    pub fn f64const(&mut self, v: f64) -> Value {
        self.f64const_bits(v.to_bits())
    }
    pub fn f32const_bits(&mut self, bits: u32) -> Value {
        self.konst(Type::F32, bits as u64, InstData::F32const { bits })
    }
    pub fn f64const_bits(&mut self, bits: u64) -> Value {
        self.konst(Type::F64, bits, InstData::F64const { bits })
    }
    pub fn unary(&mut self, op: UnaryOp, arg: Value) -> Value {
        if let (Some(x), ty @ Type::F64) = (self.known(arg), self.func.value_type(arg)) {
            return self.f64const_bits(crate::eval::unary(op, ty, x));
        }
        self.push1(InstData::Unary { op, arg })
    }
    pub fn binary(&mut self, op: BinaryOp, a: Value, b: Value) -> Value {
        debug_assert_eq!(self.func.value_type(a), self.func.value_type(b), "{op:?}");
        if self.known(b) == Some(0) && matches!(op, BinaryOp::Iadd | BinaryOp::Isub | BinaryOp::Bor | BinaryOp::Bxor) {
            return a;
        }
        let ty = self.func.value_type(a);
        if let (Some(x), Some(y), true) = (self.known(a), self.known(b), ty.is_int() || ty == Type::F64) {
            if let Some(z) = crate::eval::binary(op, ty, x, y) {
                return match ty {
                    Type::F64 => self.f64const_bits(z),
                    Type::I32 => self.iconst(ty, z as u32 as i32 as i64),
                    _ => self.iconst(ty, z as i64),
                };
            }
        }
        self.push1(InstData::Binary { op, args: [a, b] })
    }
    /// The bits of the constant `v` is, in a function built forward.
    fn known(&self, v: Value) -> Option<u64> {
        if self.forward { self.func.const_bits(v) } else { None }
    }
    /// Address of element `index` in a fixed-stride array. The caller establishes
    /// bounds and converts the index to the base pointer's width.
    pub fn scaled_addr(&mut self, base: Value, index: Value, stride: i64) -> Value {
        let ty = self.func.value_type(base);
        debug_assert!(ty.is_int() && self.func.value_type(index) == ty);
        let stride = if ty == Type::I32 {
            stride as u32 as i64
        } else {
            stride
        };
        let offset = match stride {
            0 => return base,
            1 => index,
            n if (n as u64).is_power_of_two() => {
                let shift = self.iconst(ty, n.trailing_zeros() as i64);
                self.binary(BinaryOp::Ishl, index, shift)
            }
            n => {
                let size = self.iconst(ty, n);
                self.binary(BinaryOp::Imul, index, size)
            }
        };
        self.binary(BinaryOp::Iadd, base, offset)
    }

    /// Continue on a nonzero condition. The continuation has one predecessor,
    /// so sealing it immediately avoids intermediate SSA parameters for locals.
    pub fn guard(&mut self, ok: Value, miss: Block) {
        let next = self.create_block();
        self.brif(ok, next, &[], miss, &[]);
        self.seal_block(next);
        self.switch_to_block(next);
    }

    /// Unsigned bounds check. Negative signed indices also miss for lengths
    /// within the signed range. Keep the comparison visible to range analysis.
    pub fn guard_in_bounds(&mut self, index: Value, len: Value, miss: Block) {
        let ok = self.icmp(IntCC::Ult, index, len);
        self.guard(ok, miss);
    }

    /// Convert a numeric array key to a signed integer, branching to `miss`
    /// on fractions, NaNs or overflow. The caller still checks array bounds.
    pub fn index_from_f64(&mut self, index: Value, ty: Type, miss: Block) -> Value {
        debug_assert_eq!(self.func.value_type(index), Type::F64);
        debug_assert!(ty.is_int());
        // Every signed I32 is exactly representable. This shortcut would lose
        // the rounding of an I64 outside the F64 significand's range.
        if let Some(arg) = self.func.exact_i32_source(index) {
            return if ty == Type::I32 {
                arg
            } else {
                self.convert(ConvOp::Sext, ty, arg)
            };
        }
        if ty == Type::I64 {
            if let Some(arg) = self.func.i64_source(index) {
                // Exact below 2^53 in magnitude; beyond, the F64 rounded: the general path.
                const EXACT: i64 = 1 << 53;
                let bias = self.iconst(Type::I64, EXACT);
                let shifted = self.binary(BinaryOp::Iadd, arg, bias);
                let span = self.iconst(Type::I64, 2 * EXACT);
                let within = self.icmp(IntCC::Ule, shifted, span);
                let exact = self.create_block();
                let general = self.create_block();
                let done = self.create_block();
                let out = self.append_block_param(done, ty);
                self.brif(within, exact, &[], general, &[]);
                self.seal_block(exact);
                self.seal_block(general);
                self.switch_to_block(exact);
                self.jump(done, &[arg]);
                self.switch_to_block(general);
                self.mark_cold();
                let i = self.index_from_f64_general(index, ty, miss);
                self.jump(done, &[i]);
                self.seal_block(done);
                self.switch_to_block(done);
                return out;
            }
        }
        self.index_from_f64_general(index, ty, miss)
    }

    /// The integer that `number` is, branching to `miss` where it is none or does not fit. Unlike
    /// [`Self::index_from_f64`] this needs no bounds check behind it.
    pub fn integer_from_f64(&mut self, number: Value, ty: Type, miss: Block) -> Value {
        let i = self.index_from_f64(number, ty, miss);
        if ty == Type::I64 && self.func.exact_i32_source(number).is_none() {
            // The greatest integer is no F64, so it can only stand for 2^63.
            let greatest = self.iconst(ty, i64::MAX);
            let fits = self.icmp(IntCC::Ne, i, greatest);
            self.guard(fits, miss);
        }
        i
    }

    fn index_from_f64_general(&mut self, index: Value, ty: Type, miss: Block) -> Value {
        // Exact when converting back gives the same number. (An index of 2^63 becomes the
        // greatest integer on some machines: out of bounds all the same.)
        let i = self.convert(ConvOp::ToSintAny, ty, index);
        let back = self.convert(ConvOp::FromSint, Type::F64, i);
        let exact = self.fcmp(FloatCC::Eq, back, index);
        self.guard(exact, miss);
        i
    }

    pub fn vector_binary(&mut self, op: VectorOp, a: Value, b: Value) -> Value {
        self.push1(InstData::VectorBinary { op, args: [a, b] })
    }
    /// A 128-bit constant from its little-endian bytes.
    pub fn vconst(&mut self, bits: u128) -> Value {
        if bits == 0 {
            return self.push1(InstData::Vzero);
        }
        self.push1(InstData::Vconst {
            lo: bits as u64,
            hi: (bits >> 64) as u64,
        })
    }
    pub fn vsplat(&mut self, lane: Lane, arg: Value) -> Value {
        debug_assert_eq!(self.func.value_type(arg), lane.ty());
        self.push1(InstData::Vsplat { lane, arg })
    }
    pub fn vextract(&mut self, lane: Lane, idx: u8, arg: Value) -> Value {
        self.push1(InstData::Vextract { lane, idx, arg })
    }
    pub fn prefetch(&mut self, addr: Value, offset: i32) {
        self.push(InstData::Prefetch { addr, offset });
    }
    pub fn vector_select(&mut self, mask: Value, a: Value, b: Value) -> Value {
        let yes = self.vector_binary(VectorOp::And, mask, a);
        let no = self.vector_binary(VectorOp::AndNot, b, mask);
        self.vector_binary(VectorOp::Or, yes, no)
    }
    /// Signed I32 (or I64 add / sub) arithmetic returning `(wrapped_result, overflow)`.
    pub fn checked_binary(&mut self, op: CheckedOp, a: Value, b: Value) -> (Value, Value) {
        let inst = self.push(InstData::CheckedBinary { op, args: [a, b] });
        let results = self.func.results(inst);
        (results[0], results[1])
    }
    pub fn icmp(&mut self, cc: IntCC, a: Value, b: Value) -> Value {
        let both = if a == b { Some((0, 0)) } else { self.known(b).and_then(|y| Some((self.known(a)?, y))) };
        if let Some((x, y)) = both.filter(|_| self.forward) {
            return self.iconst(Type::I32, crate::eval::icmp(cc, self.func.value_type(a), x, y) as i64);
        }
        self.push1(InstData::IntCmp { cc, args: [a, b] })
    }
    pub fn fcmp(&mut self, cc: FloatCC, a: Value, b: Value) -> Value {
        if let (Some(x), Some(y)) = (self.known(a), self.known(b)) {
            return self.iconst(Type::I32, crate::eval::fcmp(cc, self.func.value_type(a), x, y) as i64);
        }
        self.push1(InstData::FloatCmp { cc, args: [a, b] })
    }
    pub fn select(&mut self, cond: Value, if_true: Value, if_false: Value) -> Value {
        if let Some(k) = self.known(cond) {
            return if k as u32 != 0 { if_true } else { if_false };
        }
        self.push1(InstData::Select {
            cond,
            if_true,
            if_false,
        })
    }
    pub fn convert(&mut self, op: ConvOp, to: Type, arg: Value) -> Value {
        self.push1(InstData::Convert { op, to, arg })
    }
    /// Copy an already guarded, plain-memory value in four-byte units,
    /// or zero it when no source is supplied. Snapshot before writing to
    /// preserve memmove semantics for overlapping ranges. See MemFlags::packable.
    pub fn copy_words(&mut self, dst: Value, offset: i32, src: Option<(Value, i32)>, bytes: u8) {
        assert_eq!(bytes % 4, 0);
        let flags = MemFlags::DEFAULT.packable();
        let mut chunks = Vec::with_capacity((bytes as usize).div_ceil(8));
        for i in (0..bytes as i32).step_by(8) {
            let kind = if bytes as i32 - i >= 8 {
                MemKind::I64
            } else {
                MemKind::I32
            };
            let value = match src {
                Some((p, off)) => self.load_with(kind, p, off + i, flags),
                None => self.iconst(kind.ty(), 0),
            };
            chunks.push((kind, value, i));
        }
        for (kind, value, i) in chunks {
            self.store_with(kind, dst, value, offset + i, flags);
        }
    }

    pub fn load(&mut self, kind: MemKind, addr: Value, offset: i32) -> Value {
        if let Some(v) = self.cell_load(kind, addr, offset) {
            return v;
        }
        self.push1(InstData::Load { kind, addr, offset })
    }
    pub fn store(&mut self, kind: MemKind, addr: Value, value: Value, offset: i32) {
        self.push(InstData::Store {
            kind,
            addr,
            value,
            offset,
        });
    }
    /// The address `base + offset` (little-endian memory of the function's own), of two I64 words
    /// that hold `words` until the next write there. A load of one by this address takes the value;
    /// they are only written before an instruction that uses the address in any other way.
    pub fn known_cell(&mut self, base: Value, offset: i32, words: [Value; 2]) -> Value {
        let ty = self.func.value_type(base);
        let by = self.iconst(ty, offset as i64);
        let addr = self.binary(BinaryOp::Iadd, base, by);
        self.work.cells.push(KnownCell { addr, words });
        addr
    }

    fn cell_of(&self, addr: Value) -> Option<usize> {
        // Most values are younger than the last cell.
        if self.work.cells.last().is_none_or(|c| c.addr.0 < addr.0) {
            return None;
        }
        self.work.cells.binary_search_by_key(&addr.0, |c| c.addr.0).ok()
    }

    /// Write the cell at `addr`, when it is one, at the end of `block`.
    fn store_cell(&mut self, addr: Value, block: Block) {
        let Some(i) = self.cell_of(addr) else { return };
        for (k, value) in self.work.cells[i].words.into_iter().enumerate() {
            let store = self.func.make_inst(InstData::Store { kind: MemKind::I64, addr, value, offset: 8 * k as i32 });
            self.func.set_position(store, self.source);
            self.func.blocks[block.index()].insts.push(store);
        }
    }

    fn cell_load(&mut self, kind: MemKind, addr: Value, offset: i32) -> Option<Value> {
        let words = self.work.cells[self.cell_of(addr)?].words;
        match (kind, offset) {
            (MemKind::I64, 0) => Some(words[0]),
            (MemKind::I64, 8) => Some(words[1]),
            (MemKind::F64, 0 | 8) => Some(self.convert(ConvOp::Bitcast, Type::F64, words[offset as usize / 8])),
            (MemKind::I32U8, 0) => {
                if let Some(k) = self.func.const_bits(words[0]) {
                    return Some(self.iconst(Type::I32, (k & 0xff) as i64));
                }
                let low = self.convert(ConvOp::Wrap, Type::I32, words[0]);
                let mask = self.iconst(Type::I32, 0xff);
                Some(self.binary(BinaryOp::Band, low, mask))
            }
            _ => None,
        }
    }

    /// The I64 of two words of 32 bits, see [`Holds::Halves`].
    pub fn load_halves(&mut self, addr: Value, offset: i32) -> Value {
        self.load_with(MemKind::I64, addr, offset, MemFlags::DEFAULT.holds(Holds::Halves))
    }
    /// Store an I64 as two words of 32 bits, see [`Holds::Halves`].
    pub fn store_halves(&mut self, addr: Value, value: Value, offset: i32) {
        self.store_with(MemKind::I64, addr, value, offset, MemFlags::DEFAULT.holds(Holds::Halves));
    }
    /// The I64 of eight bytes, see [`Holds::Bytes`].
    pub fn load_bytes(&mut self, addr: Value, offset: i32) -> Value {
        self.load_with(MemKind::I64, addr, offset, MemFlags::DEFAULT.holds(Holds::Bytes))
    }
    /// Store an I64 as eight bytes, see [`Holds::Bytes`].
    pub fn store_bytes(&mut self, addr: Value, value: Value, offset: i32) {
        self.store_with(MemKind::I64, addr, value, offset, MemFlags::DEFAULT.holds(Holds::Bytes));
    }
    /// [`FunctionBuilder::load`] with alias class and speculation flags.
    pub fn load_with(&mut self, kind: MemKind, addr: Value, offset: i32, flags: MemFlags) -> Value {
        if let Some(v) = self.cell_load(kind, addr, offset) {
            return v;
        }
        let inst = self.push(InstData::Load { kind, addr, offset });
        self.func.set_mem_flags(inst, flags);
        self.func.results(inst)[0]
    }
    pub fn store_with(
        &mut self,
        kind: MemKind,
        addr: Value,
        value: Value,
        offset: i32,
        flags: MemFlags,
    ) {
        let inst = self.push(InstData::Store {
            kind,
            addr,
            value,
            offset,
        });
        self.func.set_mem_flags(inst, flags);
    }
    /// Another thread writes memory of `class`: a load of it sees what was there after the last call, also when
    /// that wrote nothing itself. Calls that are [early](CallEffects::early) are too short for that.
    pub fn written_meanwhile(&mut self, class: AliasClass) {
        self.meanwhile = self.meanwhile.with(class);
    }

    fn meanwhile(&self, effects: CallEffects) -> CallEffects {
        let more = if effects.early { AliasSet::NONE } else { self.meanwhile };
        CallEffects { writes: effects.writes.union(more), ..effects }
    }

    /// A call with its own effects, overriding the callee's (see [`Function::set_func_effects`]).
    pub fn call_fn_with(
        &mut self,
        func: FuncRef,
        args: &[Value],
        effects: CallEffects,
    ) -> ValueList {
        let inst = self.push(InstData::Call {
            func,
            args: args.into(),
        });
        let effects = self.meanwhile(effects);
        self.func.set_call_effects(inst, effects);
        self.func.results(inst).into()
    }
    pub fn call_indirect_with(
        &mut self,
        sig: SigRef,
        callee: Value,
        args: &[Value],
        effects: CallEffects,
    ) -> ValueList {
        let inst = self.push(InstData::CallIndirect {
            sig,
            callee,
            args: args.into(),
        });
        let effects = self.meanwhile(effects);
        self.func.set_call_effects(inst, effects);
        self.func.results(inst).into()
    }
    pub fn call_fn(&mut self, func: FuncRef, args: &[Value]) -> ValueList {
        let own = self.func.func_effects(func);
        if own != CallEffects::CLOBBERS_ALL && self.meanwhile != AliasSet::NONE {
            return self.call_fn_with(func, args, own);
        }
        let inst = self.push(InstData::Call {
            func,
            args: args.into(),
        });
        self.func.results(inst).into()
    }
    pub fn call_indirect(&mut self, sig: SigRef, callee: Value, args: &[Value]) -> ValueList {
        let inst = self.push(InstData::CallIndirect {
            sig,
            callee,
            args: args.into(),
        });
        self.func.results(inst).into()
    }
    pub fn trap(&mut self, code: u32) {
        self.push(InstData::Trap { code });
    }
    pub fn trap_if(&mut self, cond: Value, code: u32) {
        self.push(InstData::TrapIf { cond, code });
    }
    pub fn jump(&mut self, block: Block, args: &[Value]) {
        let dest = self.call(block, args);
        if !(self.forward && self.pass(&dest)) {
            self.push(InstData::Jump { dest });
        }
    }

    /// The current block does nothing but go to `dest`: when one branch goes to it, let that go to
    /// `dest` instead. Whether it does; the block of that branch is the current one then.
    fn pass(&mut self, dest: &BlockCall) -> bool {
        let Some(block) = self.cur else { return false };
        let (st, data) = (&self.work.blocks[block.index()], &self.func.blocks[block.index()]);
        let empty = data.insts.is_empty() && data.params.is_empty() && !data.cold && !data.few_trips && st.writes == 0;
        let one = st.n_preds == 1 && !st.head && !st.dead && st.last_edge as usize >= self.marked;
        let cells = !self.work.cells.is_empty() && dest.args.iter().any(|&v| self.cell_of(v).is_some());
        if !empty || !one || cells || dest.block == block || self.func.layout.last() != Some(&block) {
            return false;
        }
        let Edge { from, term, .. } = self.work.edges[st.last_edge as usize];
        let mut known = false;
        self.func.insts[term.index()].for_each_successor_mut(|c| {
            known |= c.block == dest.block;
            if c.block == block {
                *c = dest.clone();
            }
        });
        if !known && connect(&mut self.work.blocks[dest.block.index()], &mut self.work.edges, (from, term), dest.block) {
            self.late = Some(dest.block);
        }
        self.func.layout.pop();
        self.cur = Some(from);
        true
    }
    pub fn brif(
        &mut self,
        cond: Value,
        then: Block,
        then_args: &[Value],
        else_: Block,
        else_args: &[Value],
    ) {
        if let Some(k) = self.known(cond) {
            return if k as u32 != 0 { self.jump(then, then_args) } else { self.jump(else_, else_args) };
        }
        self.brif_kept(cond, then, then_args, else_, else_args);
    }
    /// [`FunctionBuilder::brif`] on a [`FunctionBuilder::iconst_unique`] that gets its value once the
    /// function is built.
    pub fn brif_kept(&mut self, cond: Value, then: Block, then_args: &[Value], else_: Block, else_args: &[Value]) {
        let then = self.call(then, then_args);
        let else_ = self.call(else_, else_args);
        self.push(InstData::Brif { cond, then, else_, odds: Odds::default() });
    }
    /// The branch just made went one way `then` times and the other way `else_` times.
    pub fn mark_odds(&mut self, then: u32, else_: u32) {
        let Some(&last) = self.func.insts.len().checked_sub(1).as_ref() else { return };
        if let InstData::Brif { odds, .. } = &mut self.func.insts[last] {
            *odds = Odds::of(then, else_);
        }
    }
    pub fn br_table(
        &mut self,
        index: Value,
        targets: &[(Block, Vec<Value>)],
        default: (Block, &[Value]),
    ) {
        let targets = targets.iter().map(|(b, a)| self.call(*b, a)).collect();
        let default = self.call(default.0, default.1);
        self.push(InstData::BrTable {
            index,
            targets,
            default,
        });
    }
    pub fn ret(&mut self, args: &[Value]) {
        self.push(InstData::Return {
            args: args.into(),
        });
    }

    /// Seal every block and check that every block in the layout is terminated.
    pub fn finish(mut self) {
        self.seal_all_blocks();
        for &b in &self.func.layout {
            debug_assert!(
                self.func.terminator(b).is_some(),
                "{} ends without a terminator",
                b
            );
        }
    }
}

#[test]
fn repeated_table_targets_have_one_edge_per_terminator_even_after_rollback() {
    let mut f = Function::new("table", Signature::new(vec![], vec![]));
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_block();
    let next = b.create_block();
    let exit = b.create_block();
    b.switch_to_block(entry);
    let index = b.iconst(Type::I32, 0);
    let arms: Vec<_> = (0..256).map(|i| (if i % 2 == 0 { next } else { exit }, vec![])).collect();
    let before = b.mark();
    b.br_table(index, &arms, (exit, &[]));
    assert_eq!(b.work.edges.len(), 2);
    b.abandon(before);
    assert!(b.work.edges.is_empty());
    b.br_table(index, &arms, (next, &[]));
    b.switch_to_block(next);
    b.br_table(index, &[(exit, vec![]), (exit, vec![])], (exit, &[]));
    assert_eq!(b.work.edges.len(), 3);
    assert_eq!(b.work.blocks[next.index()].n_preds, 1);
    assert_eq!(b.work.blocks[exit.index()].n_preds, 2);
    b.switch_to_block(exit);
    b.ret(&[]);
    b.finish();
    crate::verify::verify(&f).unwrap();
}
