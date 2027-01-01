//! Target-independent machine code containers: virtual/physical registers, operand constraints,
//! and [`VCode`] — lowered target instructions over virtual registers, grouped into blocks —
//! which the register allocator ([`crate::regalloc`]) and the target emitters consume.
//!
//! Operand model (after RyuJIT's RefPositions, docs/jit-notes/lsra.md): instruction `i` reads its
//! uses at position `2i` and writes its defs at `2i + 1`. A *late* use is read at `2i + 1`, so it
//! cannot share a register with a def or a clobber of the same instruction (x64 `div`'s divisor).
//! A *mod* operand is read and written (two-address x64 forms). Fixed-register operands and
//! clobbers model calls, division and ABI boundaries; the emitter moves values into and out of
//! the fixed registers with parallel moves, so fixed operands never constrain allocation itself.

use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RegClass {
    Int,
    Float,
}

/// A physical register: class and hardware encoding.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct PReg {
    pub class: RegClass,
    pub hw: u8,
}

impl PReg {
    pub const fn int(hw: u8) -> PReg {
        PReg {
            class: RegClass::Int,
            hw,
        }
    }
    pub const fn float(hw: u8) -> PReg {
        PReg {
            class: RegClass::Float,
            hw,
        }
    }
    /// Index into a [`RegSet`].
    pub fn bit(self) -> u32 {
        self.hw as u32 + if self.class == RegClass::Float { 32 } else { 0 }
    }
}

impl fmt::Debug for PReg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.class {
            RegClass::Int => write!(f, "r{}", self.hw),
            RegClass::Float => write!(f, "f{}", self.hw),
        }
    }
}

/// A set of physical registers (32 per class).
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct RegSet(pub u64);

impl RegSet {
    pub const EMPTY: RegSet = RegSet(0);
    pub fn of(regs: &[PReg]) -> RegSet {
        let mut s = RegSet(0);
        for &r in regs {
            s.insert(r);
        }
        s
    }
    pub fn insert(&mut self, r: PReg) {
        self.0 |= 1 << r.bit();
    }
    pub fn contains(self, r: PReg) -> bool {
        self.0 & (1 << r.bit()) != 0
    }
    pub fn union(self, o: RegSet) -> RegSet {
        RegSet(self.0 | o.0)
    }
    pub fn is_empty(self) -> bool {
        self.0 == 0
    }
    pub fn iter(self) -> impl Iterator<Item = PReg> {
        // Most instructions clobber no registers. Visit just the bits
        // present, from low to high to retain the order of call saves.
        let mut bits = self.0;
        std::iter::from_fn(move || {
            if bits == 0 {
                return None;
            }
            let bit = bits.trailing_zeros() as u8;
            bits &= bits - 1;
            Some(if bit < 32 { PReg::int(bit) } else { PReg::float(bit - 32) })
        })
    }
}

impl fmt::Debug for RegSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.iter()).finish()
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct VReg(pub u32);

impl VReg {
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

impl fmt::Debug for VReg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "%{}", self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OperandKind {
    Use,
    Def,
    /// Read and written in place.
    Mod,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Constraint {
    /// Must be in a register at the instruction (a spilled value is reloaded into a scratch).
    Reg,
    /// A register or the value's stack slot (x64 r/m operands, branch arguments).
    RegOrStack,
    /// The emitter moves the value into / out of this register around the instruction.
    Fixed(PReg),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Operand {
    pub vreg: VReg,
    pub kind: OperandKind,
    pub constraint: Constraint,
    /// A use read at the def position (see the module docs).
    pub late: bool,
}

impl Operand {
    pub fn use_reg(vreg: VReg) -> Operand {
        Operand {
            vreg,
            kind: OperandKind::Use,
            constraint: Constraint::Reg,
            late: false,
        }
    }
    pub fn use_any(vreg: VReg) -> Operand {
        Operand {
            vreg,
            kind: OperandKind::Use,
            constraint: Constraint::RegOrStack,
            late: false,
        }
    }
    pub fn use_fixed(vreg: VReg, r: PReg) -> Operand {
        Operand {
            vreg,
            kind: OperandKind::Use,
            constraint: Constraint::Fixed(r),
            late: false,
        }
    }
    pub fn use_late(vreg: VReg) -> Operand {
        Operand {
            late: true,
            ..Operand::use_reg(vreg)
        }
    }
    pub fn def_reg(vreg: VReg) -> Operand {
        Operand {
            vreg,
            kind: OperandKind::Def,
            constraint: Constraint::Reg,
            late: false,
        }
    }
    pub fn def_any(vreg: VReg) -> Operand {
        Operand {
            vreg,
            kind: OperandKind::Def,
            constraint: Constraint::RegOrStack,
            late: false,
        }
    }
    pub fn def_fixed(vreg: VReg, r: PReg) -> Operand {
        Operand {
            vreg,
            kind: OperandKind::Def,
            constraint: Constraint::Fixed(r),
            late: false,
        }
    }
    pub fn mod_reg(vreg: VReg) -> Operand {
        Operand {
            vreg,
            kind: OperandKind::Mod,
            constraint: Constraint::Reg,
            late: false,
        }
    }
}

/// A target instruction as the allocator sees it.
pub trait MachInst: Clone + fmt::Debug {
    /// Every register operand, in a stable order the emitter uses to look up allocations.
    fn operands(&self, out: &mut Vec<Operand>);
    /// Registers overwritten by the instruction (at its def position).
    fn clobbers(&self) -> RegSet {
        RegSet::EMPTY
    }
    /// `(dst, src)` for a register-to-register copy, used as an allocation hint.
    fn as_move(&self) -> Option<(VReg, VReg)> {
        None
    }
    /// Whether this may branch out of its block before the block's end.
    fn leaves_early(&self) -> bool {
        false
    }
    /// Whether this is a call (values live across it prefer callee-saved registers).
    fn is_call(&self) -> bool {
        false
    }
    /// `(target block, args)` of a jump passing block arguments (hints: args and params prefer
    /// one register, so the edge move disappears).
    fn jump_args(&self) -> Option<(usize, &[VReg])> {
        None
    }
}

pub struct VBlock {
    /// Parameters, defined at the block's start position.
    pub params: Vec<VReg>,
    /// Instruction index range.
    pub start: usize,
    pub end: usize,
    pub succs: Vec<usize>,
    /// How often it runs each time the function does, estimated.
    pub often: f64,
    /// Rarely executed (a slow path or exit). Calls here do not block the caller-saved
    /// registers of values live across them: the emitter saves and restores those registers
    /// around the call instead (see [crate::regalloc::Allocation::call_saves]). Only backends
    /// whose emitter does that set it.
    pub cold: bool,
}

/// The blocks that have code, in the order to emit them in, and how many come before those that rarely run. A
/// branch to a block goes to the one `goes` says.
pub(crate) fn emitted(blocks: &[VBlock], goes: &[usize]) -> (Vec<usize>, usize) {
    let cut = blocks.iter().rposition(|b| !b.cold).map_or(blocks.len(), |b| b + 1);
    let mut order = emission_order(blocks, goes, cut);
    let usual = order.len();
    order.extend((cut..blocks.len()).filter(|&b| goes[b] == b));
    (order, usual)
}

/// The order to emit the first `cut` of `blocks` in, so that the ways gone most go on in the block behind. A
/// branch to a block goes to the one `goes` says; those that it leads past are not in the order.
fn emission_order(blocks: &[VBlock], goes: &[usize], cut: usize) -> Vec<usize> {
    const NONE: usize = usize::MAX;
    /// What a jump less is worth next to a branch that is not taken: more than what little leaves a loop on
    /// the way through it, so that the test of the loop comes last.
    const JUMP: f64 = 1.25;
    let there = |b: usize| b < cut && (b == 0 || goes[b] == b);
    let mut preds = vec![0u32; blocks.len()];
    blocks.iter().for_each(|b| b.succs.iter().for_each(|&s| preds[s] += 1));
    let mut ways: Vec<(f64, usize, usize)> = Vec::new();
    for (b, block) in blocks[..cut].iter().enumerate().filter(|&(b, _)| there(b)) {
        // What only this block leads to runs as often as the way there is gone. The others share the rest.
        let own = |s: usize| (preds[s] == 1).then_some(blocks[s].often);
        let known: f64 = block.succs.iter().filter_map(|&s| own(s)).sum();
        let shared: f64 = block.succs.iter().filter(|&&s| own(s).is_none()).map(|&s| blocks[s].often).sum();
        for &s in &block.succs {
            let share = own(s).unwrap_or_else(|| (block.often - known).max(0.0) * blocks[s].often / shared.max(f64::MIN_POSITIVE));
            let to = goes[s];
            if there(to) && to != 0 && to != b {
                // Behind the only way on there is no jump at all.
                ways.push((if block.succs.len() == 1 { JUMP * share } else { share }, b, to));
            }
        }
    }
    // Of ways gone as often, the one to the block that is next as they are.
    ways.sort_by(|x, y| y.0.total_cmp(&x.0).then_with(|| (y.2 > y.1).cmp(&(x.2 > x.1))).then_with(|| x.2.abs_diff(x.1).cmp(&y.2.abs_diff(y.1))));
    let (mut next, mut first, mut led) = (vec![NONE; cut], (0..cut).collect::<Vec<_>>(), vec![false; cut]);
    // By the first block of a chain: its last.
    let mut last: Vec<usize> = (0..cut).collect();
    for (_, b, to) in ways {
        if next[b] != NONE || led[to] || first[b] == to {
            continue;
        }
        (next[b], led[to]) = (to, true);
        let head = first[b];
        last[head] = last[to];
        let end = last[to];
        first[end] = head;
    }
    let mut order = Vec::with_capacity(cut);
    for head in (0..cut).filter(|&b| there(b) && !led[b]) {
        order.extend(std::iter::successors(Some(head), |&b| (next[b] != NONE).then(|| next[b])));
    }
    order
}

/// Moves that have code of their own on the way to a block: them, the block, and the label of the code.
pub(crate) type Stub = (Vec<Move>, usize, usize);

/// Where branches go.
pub(crate) struct Ways {
    /// The block that a branch to each one ends up at.
    pub to: Vec<usize>,
    /// The ways with moves on them, to be emitted apart from the branches.
    stubs: Vec<Stub>,
}

impl Ways {
    pub fn new(to: Vec<usize>) -> Ways {
        Ways { to, stubs: Vec::new() }
    }

    /// Where a branch to block `to`, with `moves` on the way, goes, and the block that is if it goes there
    /// directly. `blocks` are the labels of the blocks, `label` makes another.
    pub fn go(&mut self, to: usize, moves: &[(u64, Move)], blocks: &[usize], label: impl FnOnce() -> usize) -> (usize, Option<usize>) {
        let to = self.to[to];
        if moves.is_empty() {
            return (blocks[to], Some(to));
        }
        let l = label();
        self.stubs.push((moves.iter().map(|m| m.1).collect(), to, l));
        (l, None)
    }

    /// The ways with moves so far, without those to blocks that rarely run unless `all`.
    pub fn apart(&mut self, all: bool, blocks: &[VBlock]) -> Vec<Stub> {
        let (now, later) = std::mem::take(&mut self.stubs).into_iter().partition(|s| all || !blocks[s.1].cold);
        self.stubs = later;
        now
    }
}

/// How to go one of two ways, each as [`Ways::go`] gives it, when block `next` follows: the label to branch to
/// and whether that is on the condition or on its opposite, and the one to jump to from there. The second
/// way is `rather` the one to branch to, where neither follows.
pub(crate) fn fork(yes: (usize, Option<usize>), no: (usize, Option<usize>), next: usize, rather: bool) -> (Option<(bool, usize)>, Option<usize>) {
    let next = Some(next);
    if yes.1 == no.1 && yes.1.is_some() {
        return (None, (yes.1 != next).then_some(yes.0));
    }
    let other = no.1 != next && (yes.1 == next || rather);
    let (to, rest) = if other { (no, yes) } else { (yes, no) };
    (Some((!other, to.0)), (rest.1 != next).then_some(rest.0))
}

/// Lowered code for one function.
pub struct VCode<I: MachInst> {
    pub insts: Vec<I>,
    pub blocks: Vec<VBlock>,
    pub vreg_class: Vec<RegClass>,
    /// Values that take a register from others only when they are used much more: constants, which
    /// are as easily read from the stack as made again.
    pub cheap: Vec<VReg>,
    /// The block that saves the registers its function has to, if that is not done first of all.
    pub gate: Option<usize>,
    /// By block, where there is a gate: whether it comes before it, or is it. No value there is in a register
    /// that has to be saved.
    pub before: Vec<bool>,
}

impl<I: MachInst> VCode<I> {
    pub fn new() -> VCode<I> {
        VCode {
            insts: Vec::new(),
            blocks: Vec::new(),
            vreg_class: Vec::new(),
            cheap: Vec::new(),
            gate: None,
            before: Vec::new(),
        }
    }
    /// Room for about `insts` instructions: a large function's code would otherwise be copied
    /// on growth, both copies alive at once.
    pub fn with_capacity(insts: usize) -> VCode<I> {
        VCode {
            insts: Vec::with_capacity(insts),
            blocks: Vec::new(),
            vreg_class: Vec::new(),
            cheap: Vec::new(),
            gate: None,
            before: Vec::new(),
        }
    }
    /// Put instructions that only define a value each at the ends of blocks, given by index: before the first way out.
    pub(crate) fn add_at_ends(&mut self, mut new: Vec<(usize, I)>) {
        if new.is_empty() {
            return;
        }
        new.sort_by_key(|x| x.0);
        let mut new = new.into_iter().peekable();
        let room = Vec::with_capacity(self.insts.len() + new.len());
        let mut old = std::mem::replace(&mut self.insts, room).into_iter();
        for (k, b) in self.blocks.iter_mut().enumerate() {
            let start = self.insts.len();
            for i in b.start..b.end {
                let inst = old.next().expect("an instruction for each place");
                if i + 1 == b.end || inst.leaves_early() {
                    while let Some((_, made)) = new.next_if(|x| x.0 == k) {
                        self.insts.push(made);
                    }
                }
                self.insts.push(inst);
            }
            (b.start, b.end) = (start, self.insts.len());
        }
    }
    pub fn new_vreg(&mut self, class: RegClass) -> VReg {
        self.vreg_class.push(class);
        VReg(self.vreg_class.len() as u32 - 1)
    }
    pub fn class(&self, v: VReg) -> RegClass {
        self.vreg_class[v.index()]
    }
}

impl<I: MachInst> VCode<I> {
    /// Take over what [`crate::early::part`] found. `at` has the number each block has here.
    pub(crate) fn set_part(&mut self, part: &crate::early::Part, at: &[usize]) {
        self.gate = Some(at[part.gate.index()]);
        self.before = vec![false; self.blocks.len()];
        for (&b, _) in at.iter().zip(&part.before).filter(|x| *x.1 && *x.0 != usize::MAX) {
            self.before[b] = true;
        }
    }
}

impl<I: MachInst> Default for VCode<I> {
    fn default() -> Self {
        Self::new()
    }
}

impl<I: MachInst> fmt::Display for VCode<I> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (bi, b) in self.blocks.iter().enumerate() {
            writeln!(
                f,
                "vblock{bi}{:?} (often {}) -> {:?}:",
                b.params, b.often, b.succs
            )?;
            for i in b.start..b.end {
                writeln!(f, "  {i:4}: {:?}", self.insts[i])?;
            }
        }
        Ok(())
    }
}

/// Where the allocator put a virtual register.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Loc {
    Reg(PReg),
    /// Spill slot index (8 bytes each; the target maps it to a frame offset).
    Stack(u32),
    /// Never defined or used.
    None,
}

/// A move between locations. Stack-to-stack moves go through the class's scratch register.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Move {
    pub src: Loc,
    pub dst: Loc,
    pub class: RegClass,
}

/// Order a parallel move (all sources read before any destination is written) into a sequence of
/// simple moves, breaking cycles through `scratch` (per class, not allocatable).
///
/// The ready-set algorithm (RyuJIT `resolveEdge`): emit any move whose destination is not a
/// pending source; when only cycles remain, save one source in the scratch register.
pub fn sequence_parallel_moves(moves: &[Move], scratch: impl Fn(RegClass) -> PReg) -> Vec<Move> {
    let mut pending: Vec<Move> = moves.iter().copied().filter(|m| m.src != m.dst).collect();
    let mut out = Vec::with_capacity(pending.len() + 1);
    while !pending.is_empty() {
        let ready = pending
            .iter()
            .position(|m| !pending.iter().any(|o| o.src == m.dst));
        match ready {
            Some(i) => out.push(pending.remove(i)),
            None => {
                // Every destination is still needed as a source: a cycle. Move one source aside.
                let m = pending[0];
                let tmp = Loc::Reg(scratch(m.class));
                out.push(Move {
                    src: m.src,
                    dst: tmp,
                    class: m.class,
                });
                for p in &mut pending {
                    if p.src == m.src {
                        p.src = tmp;
                    }
                }
            }
        }
    }
    out
}
