//! Allocated [`MInst`]s → machine code.
//!
//! Frame (rbp-based, so trap stubs and spill slots never depend on rsp):
//!
//! ```text
//! [rbp + 16 ..]   incoming stack arguments (Win64: after 32 bytes of home space)
//! [rbp + 8]       return address
//! [rbp]           caller's rbp
//! [rbp - 8 ..]    saved callee-saved GPRs
//!                 context pointer (parameter 0), for trap stubs
//!                 spill slots, 8 bytes each (16 when the function uses vectors)
//!                 saved callee-saved XMMs (Win64)
//! [rsp ..]        outgoing arguments
//! ```
//!
//! A spilled operand that must be in a register is reloaded into a scratch register (R10/R11,
//! or the ABI's float scratch pair) and stored back after the instruction if written.

use super::asm::{self, Asm, Label, RM};
use super::inst::*;
use super::regs::Abi;
use super::{Reloc, TrapConfig};
use crate::machinst::*;
use crate::regalloc::Allocation;

pub struct Frame {
    gprs: Vec<u8>,
    xmms: Vec<u8>,
    /// Bytes subtracted from rsp after the pushes.
    size: u32,
    ctx_off: i32,
    slot_base: i32,
    xmm_off: i32,
    needs_ctx: bool,
    vectors: bool,
}

impl Frame {
    pub fn new(alloc: &Allocation, outgoing: u32, needs_ctx: bool) -> Frame {
        Self::with_vectors(alloc, outgoing, needs_ctx, false)
    }

    pub fn with_vectors(
        alloc: &Allocation,
        outgoing: u32,
        needs_ctx: bool,
        vectors: bool,
    ) -> Frame {
        let mut gprs = Vec::new();
        let mut xmms = Vec::new();
        for r in alloc.used_callee_saved.iter() {
            match r.class {
                RegClass::Int => gprs.push(r.hw),
                RegClass::Float => xmms.push(r.hw),
            }
        }
        let base = 8 * gprs.len() as i32;
        let ctx_off = -(base + 8);
        let stride = if vectors { 16 } else { 8 };
        let slots_start = if vectors {
            (base + 8 + 15) & !15
        } else {
            base + 8
        };
        let slot_base = -(slots_start + stride);
        let after_slots = slots_start + stride * alloc.num_slots as i32;
        let xmm_off = -(after_slots + 16 * xmms.len() as i32);
        let mut size = (after_slots - base) as u32 + 16 * xmms.len() as u32 + outgoing;
        // rsp is 16-aligned at the call into us minus the return address; rbp is aligned.
        while !(base as u32 + size).is_multiple_of(16) {
            size += 8;
        }
        Frame {
            gprs,
            xmms,
            size,
            ctx_off,
            slot_base,
            xmm_off,
            needs_ctx,
            vectors,
        }
    }

    /// All of it, with the return address and the caller's frame pointer.
    pub fn bytes(&self) -> u32 {
        16 + 8 * self.gprs.len() as u32 + self.size
    }

    fn slot(&self, s: u32) -> RM {
        RM::mem(
            asm::RBP,
            self.slot_base - (if self.vectors { 16 } else { 8 }) * s as i32,
        )
    }
}

/// A jump to one of up to so many targets compares instead of reading a table.
const FEW: usize = 4;

/// Equal or unordered operands of UCOMIS. The branch preserves both flags
/// and both registers until the out-of-line result is ready.
struct MinMaxTie {
    there: Label,
    back: Label,
    min: bool,
    double: bool,
    d: u8,
    s: u8,
}

pub struct Emitter<'a> {
    code: &'a VCode<MInst>,
    alloc: &'a Allocation,
    abi: &'a Abi,
    frame: &'a Frame,
    traps: Option<&'a TrapConfig>,
    pub a: Asm,
    blocks: Vec<Label>,
    /// Where a branch to each block really goes: through blocks that move nothing and end in a jump
    /// (split critical edges, emptied blocks) to the first that does more.
    fwd: Vec<usize>,
    /// The block emitted after the current one (fallthrough target).
    next: usize,
    trap_labels: Vec<(u32, Label)>,
    consts: Vec<(u64, u64, Label)>,
    tables: Vec<(Label, Vec<Label>)>,
    pub relocs: Vec<Reloc>,
    /// Emit calls of external functions as displacements, in `calls`.
    short_calls: bool,
    calls: Vec<Reloc>,
    pub symbol_loads: Vec<Reloc>,
    operands: Vec<Operand>,
    /// Scratch registers assigned to spilled operands of the current instruction.
    map: Vec<(VReg, PReg)>,
    post: Vec<(PReg, Loc)>,
    /// Spill slots it writes itself.
    gone: Vec<u32>,
    /// The spill slot whose value each scratch register has as well (two for integers, two for floats).
    held: [Option<u32>; 4],
    /// The block left through an earlier branch than its last.
    split: bool,
    /// The comparison that the flags are of, and that at the end of each block.
    flags: Option<Compared>,
    ends: Vec<Option<Compared>>,
    /// The instruction and the block emitted.
    at: usize,
    block: usize,
    /// Ways to blocks that take moves, emitted behind the code: `(moves, target)`.
    stubs: Vec<(Vec<Move>, usize, Label)>,
    /// Where the bits of a NaN go that is to be the usual one, emitted behind the code: `(way there, way
    /// back, where to, bits)`.
    nans: Vec<(Label, Label, RM, u64)>,
    ties: Vec<MinMaxTie>,
    alignment: usize,
    cfi: crate::unwind::Cfi,
    prologue_len: usize,
}

fn is_reg(l: Loc) -> bool {
    matches!(l, Loc::Reg(_))
}

/// A comparison of what is in one place with what is in another or with a constant.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Compared {
    /// The instruction and its width.
    how: (u8, bool),
    a: Loc,
    b: Loc,
    bits: u64,
}

/// Whether the code for `inst` leaves the flags as they are.
fn keeps_flags(inst: &MInst) -> bool {
    use MInst::*;
    match inst {
        Setcc { cc, .. } => !matches!(cc, CC::FEq | CC::FNe),
        MovImm { imm, .. } => *imm != 0,
        Jmp { args, .. } => args.is_empty(),
        Mov { .. } | MovX { .. } | Load { .. } | Store { .. } | StoreImm { .. } | Lea { .. } | Cmov { .. } | XmmMov { .. } | XmmAlu { .. } | XmmAluConst { .. } | XmmAluMem { .. }
        | CvtIntToFloat { .. } | GprToXmm { .. } | XmmToGpr { .. } | Jcc { .. } | JccTo { .. } => true,
        _ => false,
    }
}

/// Whether the code for `inst` writes no other scratch register than those its operands are given,
/// and reads its operands before it writes any.
fn keeps_scratch(inst: &MInst) -> bool {
    use MInst::*;
    match inst {
        Setcc { cc, .. } | Cmov { cc, .. } => !matches!(cc, CC::FEq | CC::FNe),
        Mov { .. } | MovImm { .. } | Alu { .. } | Cmp { .. } | CmpByte { .. } | CmpMem { .. } | Test { .. } | TestImm { .. } | TestMem { .. } | AluMem { .. } | AluToMem { .. } | Bt { .. } | Imul { .. } | Imul3 { .. } | Neg { .. }
        | Not { .. } | ShiftImm { .. } | ShiftX { .. } | MovX { .. } | Load { .. } | Store { .. } | StoreImm { .. } | Lea { .. } | XmmMov { .. }
        | XmmConst { .. } | XmmAlu { .. } | XmmAluMem { .. } | Ucomis { .. } | UcomisMem { .. } | UcomisConst { .. } | CvtIntToFloat { .. } | CvtMemToFloat { .. } | CvtFloatToInt { .. } | GprToXmm { .. }
        | XmmToGpr { .. } | Jcc { .. } => true,
        _ => false,
    }
}

impl<'a> Emitter<'a> {
    pub fn new(
        code: &'a VCode<MInst>,
        alloc: &'a Allocation,
        abi: &'a Abi,
        frame: &'a Frame,
        traps: Option<&'a TrapConfig>,
        short: Vec<bool>,
    ) -> Emitter<'a> {
        let mut a = Asm::new(short);
        let blocks = (0..code.blocks.len()).map(|_| a.new_label()).collect();
        let still = |from: Loc, to: Loc| to == Loc::None || to == from;
        let hop = |b: usize| {
            let vb = &code.blocks[b];
            let edits = &alloc.edits;
            let moves = |i: usize| !edits.before(i).is_empty() || !edits.after(i).is_empty() || !edits.jump(i).is_empty();
            if !edits.start(b).is_empty() || (vb.start..vb.end).any(moves) {
                return None;
            }
            let (last, before) = code.insts[vb.start..vb.end].split_last()?;
            let MInst::Jmp { target, args } = last else { return None };
            let empty = before.iter().enumerate().all(|(k, i)| i.as_move().is_some_and(|(to, from)| still(alloc.loc_at(from, vb.start + k), alloc.loc_at(to, vb.start + k))))
                && args.iter().zip(&code.blocks[*target].params).all(|(&a, &p)| still(alloc.loc_at(a, vb.end - 1), alloc.entry_loc(p)));
            empty.then_some(*target)
        };
        let fwd = (0..code.blocks.len())
            .map(|b| {
                let mut t = b;
                for _ in 0..code.blocks.len() {
                    match hop(t) {
                        Some(n) if n != b => t = n,
                        _ => break,
                    }
                }
                // A cycle of empty blocks (an empty infinite loop) stays as it is.
                if hop(t).is_some() {
                    b
                } else {
                    t
                }
            })
            .collect();
        Emitter {
            code,
            alloc,
            abi,
            frame,
            traps,
            a,
            blocks,
            fwd,
            next: 0,
            trap_labels: Vec::new(),
            consts: Vec::new(),
            tables: Vec::new(),
            relocs: Vec::new(),
            short_calls: false,
            calls: Vec::new(),
            symbol_loads: Vec::new(),
            operands: Vec::new(),
            map: Vec::new(),
            post: Vec::new(),
            gone: Vec::new(),
            held: [None; 4],
            split: false,
            flags: None,
            ends: vec![None; code.blocks.len()],
            at: 0,
            block: 0,
            stubs: Vec::new(),
            nans: Vec::new(),
            ties: Vec::new(),
            alignment: 1,
            cfi: Default::default(),
            prologue_len: 0,
        }
    }

    pub fn with_alignment(mut self, alignment: usize) -> Self {
        self.alignment = alignment;
        self
    }

    pub fn with_short_calls(mut self, short: bool) -> Self {
        self.short_calls = short;
        self
    }

    fn loc(&self, v: VReg) -> Loc {
        self.alloc.loc_at(v, self.at)
    }

    /// The moves that put a value from its register in its slot, or the other way round.
    fn edit<K>(&mut self, moves: &[(K, Move)]) {
        if !moves.is_empty() {
            self.held = [None; 4];
            self.flags = self.flags.filter(|c| moves.iter().all(|m| m.1.dst != c.a && m.1.dst != c.b));
            self.parallel(moves.iter().map(|m| m.1).collect());
        }
    }

    /// The comparison that `inst` is.
    fn compared(&self, inst: &MInst) -> Option<Compared> {
        let at = |v: &VReg| self.loc(*v);
        let (how, a, b, bits) = match inst {
            MInst::Cmp { size, a, b } => match b {
                RegImm::Reg(b) => ((0, size.w()), at(a), at(b), 0),
                RegImm::Imm(i) => ((1, size.w()), at(a), Loc::None, i64::from(*i) as u64),
                RegImm::Wide(c) => ((1, size.w()), at(a), Loc::None, *c),
            },
            MInst::Test { size, a, b } => ((2, size.w()), at(a), at(b), 0),
            MInst::TestImm { size, a, imm } => ((3, size.w()), at(a), Loc::None, *imm as u64),
            MInst::CmpByte { a, imm } => ((4, false), at(a), Loc::None, (*imm).into()),
            MInst::Ucomis { double, a, b } => ((5, *double), at(a), at(b), 0),
            MInst::UcomisConst { double, a, bits } => ((6, *double), at(a), Loc::None, *bits),
            _ => return None,
        };
        Some(Compared { how, a, b, bits })
    }

    /// What the flags are of behind `inst`.
    fn flags_after(&self, inst: &MInst) -> Option<Compared> {
        let c = self.flags.filter(|_| keeps_flags(inst))?;
        let mut ops = Vec::new();
        inst.operands(&mut ops);
        let read = |l: Loc| l == c.a || l == c.b;
        let stays = |o: &Operand| o.kind == OperandKind::Use || !read(self.loc(o.vreg));
        (ops.iter().all(stays) && !self.alloc.edits.jump(self.at).iter().any(|m| read(m.1.dst))).then_some(c)
    }

    /// What the flags are of at the start of block `b`, which only `from` leads to.
    fn flags_from(&self, from: usize, b: usize) -> Option<Compared> {
        let c = self.ends[from]?;
        let to = self.code.blocks[from].succs.iter().find(|&&s| self.fwd[s] == b)?;
        self.alloc.edits.edge(from, *to).iter().all(|m| m.1.dst != c.a && m.1.dst != c.b).then_some(c)
    }

    /// Where a branch to block `to` that is not the only way there goes, and the block that is
    /// if it goes there directly.
    fn way(&mut self, to: usize) -> (Label, Option<usize>) {
        let f = self.fwd[to];
        let moves = self.alloc.edits.edge(self.block, to);
        if moves.is_empty() {
            return (self.blocks[f], Some(f));
        }
        let l = self.a.new_label();
        self.stubs.push((moves.iter().map(|m| m.1).collect(), f, l));
        (l, None)
    }

    fn scratch(&self, class: RegClass, i: usize) -> PReg {
        match class {
            RegClass::Int => [super::regs::R10, super::regs::R11][i],
            RegClass::Float => self.abi.fscratch[i],
        }
    }

    // ----- moves -----

    fn loc_rm(&self, l: Loc) -> RM {
        match l {
            Loc::Reg(r) => RM::Reg(r.hw),
            Loc::Stack(s) => self.frame.slot(s),
            Loc::None => panic!("x64: operand without a location"),
        }
    }

    fn move_loc(&mut self, src: Loc, dst: Loc, class: RegClass) {
        if src == dst || dst == Loc::None {
            return;
        }
        match (class, src, dst) {
            (RegClass::Int, Loc::Reg(s), Loc::Reg(d)) => self.a.mov_rr(d.hw, s.hw),
            (RegClass::Int, Loc::Reg(s), _) => self.a.mov_store(true, s.hw, self.loc_rm(dst)),
            (RegClass::Int, _, Loc::Reg(d)) => self.a.mov_load(true, d.hw, self.loc_rm(src)),
            (RegClass::Int, _, _) => {
                self.a.mov_load(true, asm::R10, self.loc_rm(src));
                self.a.mov_store(true, asm::R10, self.loc_rm(dst));
            }
            (RegClass::Float, Loc::Reg(s), Loc::Reg(d)) => self.movaps(d.hw, s.hw),
            (RegClass::Float, Loc::Reg(s), _) => self.movsd_store(s.hw, self.loc_rm(dst)),
            (RegClass::Float, _, Loc::Reg(d)) => self.movsd_load(d.hw, self.loc_rm(src)),
            (RegClass::Float, _, _) => {
                let t = self.abi.fscratch[0].hw;
                self.movsd_load(t, self.loc_rm(src));
                self.movsd_store(t, self.loc_rm(dst));
            }
        }
    }

    fn parallel(&mut self, moves: Vec<Move>) {
        let moves: Vec<Move> = moves.into_iter().filter(|m| m.dst != Loc::None).collect();
        let abi = self.abi;
        let seq = sequence_parallel_moves(&moves, |c| match c {
            RegClass::Int => super::regs::R11,
            RegClass::Float => abi.fscratch[1],
        });
        for m in seq {
            self.move_loc(m.src, m.dst, m.class);
        }
    }

    fn movaps(&mut self, d: u8, s: u8) {
        self.a.op(0, false, &[0x0f, 0x28], d, RM::Reg(s), false, 0);
    }
    fn movsd_load(&mut self, d: u8, rm: RM) {
        self.a.op(
            if self.frame.vectors { 0 } else { 0xf2 },
            false,
            &[0x0f, 0x10],
            d,
            rm,
            false,
            0,
        );
    }
    fn movsd_store(&mut self, s: u8, rm: RM) {
        self.a.op(
            if self.frame.vectors { 0 } else { 0xf2 },
            false,
            &[0x0f, 0x11],
            s,
            rm,
            false,
            0,
        );
    }
    fn xorps(&mut self, d: u8, s: u8) {
        self.a.op(0, false, &[0x0f, 0x57], d, RM::Reg(s), false, 0);
    }

    // ----- operands -----

    /// Assign scratch registers to spilled register operands and reload the ones read, but for what
    /// a scratch register still holds.
    fn prep(&mut self, inst: &MInst) {
        self.map.clear();
        self.post.clear();
        let mut ops = std::mem::take(&mut self.operands);
        ops.clear();
        self.gone.clear();
        let plain = keeps_scratch(inst);
        if !plain {
            self.held = [None; 4];
        }
        inst.operands(&mut ops);
        // By scratch register, whether something of this instruction is in it.
        let mut used = [false; 4];
        let first = |class: RegClass| 2 * (class == RegClass::Float) as usize;
        // What is there already comes first, then what has to be read, then results. Operands that can
        // be in memory only take what is there and not needed for others.
        for turn in 0..4 {
            for o in &ops {
                let mine = match (o.constraint, o.kind) {
                    (Constraint::Reg, OperandKind::Def) => turn == 3,
                    (Constraint::Reg, _) => turn < 2,
                    (Constraint::RegOrStack, OperandKind::Use) => turn == 2 && plain,
                    _ => false,
                };
                let l = self.loc(o.vreg);
                if !mine || is_reg(l) || self.map.iter().any(|m| m.0 == o.vreg) {
                    continue;
                }
                let class = self.code.class(o.vreg);
                let at = first(class);
                let here = match l {
                    Loc::Stack(s) => (at..at + 2).find(|&k| self.held[k] == Some(s) && !used[k]),
                    _ => None,
                };
                let free = || {
                    let mut free = (at..at + 2).filter(|&k| !used[k]);
                    let k = free.next()?;
                    Some(if self.held[k].is_some() { free.next().filter(|&k| self.held[k].is_none()).unwrap_or(k) } else { k })
                };
                let k = match turn {
                    0 | 2 => here,
                    1 => free(),
                    // Results are written after everything is read, so one may share a register.
                    _ => free().or(Some(at)),
                };
                let Some(k) = k else { continue };
                used[k] = true;
                let r = self.scratch(class, k - at);
                self.map.push((o.vreg, r));
                if turn == 1 {
                    self.move_loc(l, Loc::Reg(r), class);
                }
                self.held[k] = match (o.kind, l) {
                    (OperandKind::Use, Loc::Stack(s)) => Some(s),
                    _ => None,
                };
                if o.kind != OperandKind::Use && l != Loc::None {
                    self.post.push((r, l));
                }
            }
        }
        for o in &ops {
            if let (true, Loc::Stack(s)) = (o.kind != OperandKind::Use, self.loc(o.vreg)) {
                self.gone.push(s);
            }
        }
        self.operands = ops;
    }

    fn finish_inst(&mut self, inst: &MInst) {
        for k in 0..self.gone.len() {
            let s = self.gone[k];
            for h in &mut self.held {
                *h = h.filter(|&h| h != s);
            }
        }
        for k in 0..self.post.len() {
            let (r, l) = self.post[k];
            if !self.rewritten(l) {
                self.move_loc(Loc::Reg(r), l, r.class);
            }
            let k = (0..4).find(|&k| self.scratch(if k < 2 { RegClass::Int } else { RegClass::Float }, k % 2) == r);
            if let (Some(k), Loc::Stack(s)) = (k, l) {
                self.held[k] = Some(s);
            }
        }
        if !keeps_scratch(inst) {
            self.held = [None; 4];
        }
    }

    /// Whether `l` is a spill slot that the next instruction changes in place, with nothing else that
    /// it reads there: it takes the value from the scratch register that has it, and stores its own.
    fn rewritten(&self, l: Loc) -> bool {
        let next = self.at + 1;
        if is_reg(l) || next >= self.code.blocks[self.block].end || !keeps_scratch(&self.code.insts[next]) {
            return false;
        }
        let edits = &self.alloc.edits;
        if !edits.after(self.at).is_empty() || !edits.before(next).is_empty() {
            return false;
        }
        let mut ops = Vec::new();
        self.code.insts[next].operands(&mut ops);
        let mut there = ops.iter().filter(|o| self.loc(o.vreg) == l);
        there.next().is_some_and(|o| o.kind == OperandKind::Mod && o.constraint == Constraint::Reg) && there.next().is_none()
    }

    /// Where `v` is for the current instruction.
    fn place(&self, v: VReg) -> Loc {
        self.map.iter().find(|m| m.0 == v).map_or_else(|| self.loc(v), |m| Loc::Reg(m.1))
    }

    /// The register holding `v` for the current instruction.
    fn r(&self, v: VReg) -> u8 {
        if let Some(m) = self.map.iter().find(|m| m.0 == v) {
            return m.1.hw;
        }
        match self.loc(v) {
            Loc::Reg(r) => r.hw,
            l => panic!("x64: {v:?} expected in a register, found {l:?}"),
        }
    }

    /// `v` as an r/m operand: its register or its spill slot.
    fn rm(&self, v: VReg) -> RM {
        if let Some(m) = self.map.iter().find(|m| m.0 == v) {
            return RM::Reg(m.1.hw);
        }
        self.loc_rm(self.loc(v))
    }

    /// The register that has `v`, whose place is `rm`: the first scratch register when that is a spill
    /// slot. For instructions with no operand in a scratch register.
    fn fetch(&mut self, v: VReg, rm: RM) -> u8 {
        if let RM::Reg(r) = rm {
            return r;
        }
        self.a.mov_load(true, asm::R10, rm);
        self.held[0] = match self.loc(v) {
            Loc::Stack(s) => Some(s),
            _ => None,
        };
        asm::R10
    }

    fn amode(&self, a: &Amode) -> RM {
        RM::Mem {
            base: self.r(a.base),
            index: a.index.map(|i| (self.r(i), a.scale)),
            disp: a.disp,
        }
    }

    // ----- labels -----

    fn trap_label(&mut self, code: u32) -> Label {
        if let Some(&(_, l)) = self.trap_labels.iter().find(|t| t.0 == code) {
            return l;
        }
        let l = self.a.new_label();
        self.trap_labels.push((code, l));
        l
    }

    /// A 16-byte constant-pool entry.
    fn constant(&mut self, lo: u64, hi: u64) -> Label {
        if let Some(&(_, _, l)) = self.consts.iter().find(|c| c.0 == lo && c.1 == hi) {
            return l;
        }
        let l = self.a.new_label();
        self.consts.push((lo, hi, l));
        l
    }

    /// Jump to the one of `targets` that `index` says, or to `default`, by comparing: one compare
    /// tells two apart.
    fn few_ways(&mut self, index: u8, targets: &[usize], default: usize) -> Result<(), String> {
        let mut k = 0;
        while k < targets.len() {
            let pair = k + 1 < targets.len();
            self.a.alu_imm(false, 7, RM::Reg(index), (k + usize::from(pair)) as i32);
            if pair {
                let (low, _) = self.way(targets[k]);
                self.a.jcc(CC::B.code(), low);
                k += 1;
            }
            let (l, _) = self.way(targets[k]);
            self.a.jcc(CC::E.code(), l);
            k += 1;
        }
        let (l, to) = self.way(default);
        if to != Some(self.next) {
            self.a.jmp(l);
        }
        Ok(())
    }

    /// Jump to `l` when `cc` holds.
    fn jcc_to(&mut self, cc: CC, l: Label) {
        match cc {
            CC::FEq => {
                let skip = self.a.new_label();
                self.a.jcc(CC::P.code(), skip);
                self.a.jcc(CC::E.code(), l);
                self.a.bind(skip);
            }
            CC::FNe => {
                self.a.jcc(CC::NE.code(), l);
                self.a.jcc(CC::P.code(), l);
            }
            c => self.a.jcc(c.code(), l),
        }
    }

    // ----- function -----

    /// The code, and which of its jumps can be short.
    pub fn emit(mut self) -> Result<(super::Compiled, Vec<bool>), String> {
        self.prologue();
        let nb = self.code.blocks.len();
        // Forwarding blocks emit nothing: every branch to one goes to its destination, and a
        // block falls through only into the next block that is emitted.
        let skip: Vec<bool> = (0..nb).map(|b| b != 0 && self.fwd[b] != b).collect();
        // The one block that goes to a block, if there is just one.
        let mut from: Vec<Result<usize, bool>> = vec![Err(true); nb];
        for b in (0..nb).filter(|&b| !skip[b]) {
            for &s in &self.code.blocks[b].succs {
                let f = &mut from[self.fwd[s]];
                *f = if *f == Err(true) { Ok(b) } else { Err(false) };
            }
        }
        let mut last = None;
        // Behind it only what rarely runs.
        let cut = self.code.blocks.iter().rposition(|b| !b.cold).map_or(nb, |b| b + 1);
        let mut order = crate::machinst::emission_order(&self.code.blocks, &self.fwd, cut);
        let mut place = vec![usize::MAX; nb];
        order.extend(cut..nb);
        order.iter().enumerate().for_each(|(k, &b)| place[b] = k);
        // (No code comes to them.)
        for bi in (0..cut).filter(|&b| skip[b]) {
            let l = self.blocks[bi];
            self.a.bind(l);
        }
        for (at, &bi) in order.iter().enumerate() {
            if bi == cut {
                self.edge_moves(false);
                self.pool();
                self.a.align(self.alignment.max(16), 0xcc);
                self.a.cut = Some(self.a.pos());
                last = None;
            }
            let l = self.blocks[bi];
            if skip[bi] {
                self.a.bind(l);
                continue;
            }
            self.next = order[at + 1..].iter().copied().find(|&b| !skip[b]).filter(|&b| bi >= cut || b < cut).unwrap_or(nb);
            if self.alignment > 1
                && self.code.blocks.iter().enumerate().any(|(from, block)| {
                    place[from] != usize::MAX
                        && place[from] >= at
                        && self.code.insts[block.start..block.end]
                            .iter()
                            .any(|i| match i {
                                MInst::Jmp { target, .. } => *target == bi,
                                MInst::Jcc {
                                    taken, not_taken, ..
                                } => *taken == bi || *not_taken == bi,
                                _ => false,
                            })
                })
            {
                self.a.align(self.alignment, 0x90);
            }
            self.a.bind(l);
            if self.split || last.is_none() || from[bi].ok() != last {
                self.held = [None; 4];
            }
            self.split = false;
            last = Some(bi);
            self.flags = from[bi].ok().and_then(|from| self.flags_from(from, bi));
            let b = &self.code.blocks[bi];
            self.block = bi;
            self.edit(self.alloc.edits.start(bi));
            for i in b.start..b.end {
                let inst = &self.code.insts[i];
                let alloc = self.alloc;
                self.at = i;
                self.edit(alloc.edits.before(i));
                let saves = match alloc.call_saves.binary_search_by_key(&(i as u32), |s| s.0) {
                    Ok(k) => &alloc.call_saves[k].1[..],
                    Err(_) => &[],
                };
                let compared = self.compared(inst);
                if compared.is_none() || compared != self.flags {
                    self.save_regs(saves, true);
                    self.inst(inst)?;
                    self.save_regs(saves, false);
                    self.flags = compared.or_else(|| self.flags_after(inst));
                }
                self.edit(alloc.edits.after(i));
            }
            self.ends[bi] = self.flags.filter(|_| !self.split);
        }
        self.edge_moves(true);
        for MinMaxTie { there, back, min, double, d, s } in std::mem::take(&mut self.ties) {
            self.a.bind(there);
            let nan = self.a.new_label();
            self.a.jcc(CC::P.code(), nan);
            // Equal values can differ only in the sign of zero.
            let bitop = if min { 0x56 } else { 0x54 };
            self.a.op(0, false, &[0x0f, bitop], d, RM::Reg(s), false, 0);
            self.a.jmp(back);
            self.a.bind(nan);
            self.sse(double, 0x58, d, RM::Reg(s));
            self.a.jmp(back);
        }
        for (there, back, to, bits) in std::mem::take(&mut self.nans) {
            self.a.bind(there);
            match to {
                RM::Reg(d) => self.a.mov_imm(d, bits, false),
                RM::Mem { base, index, disp } => {
                    for (at, half) in [(disp + 4, (bits >> 32) as u32), (disp, bits as u32)] {
                        self.a.op(0, false, &[0xc7], 0, RM::Mem { base, index, disp: at }, false, 4);
                        self.a.u32(half);
                    }
                }
                RM::Rip(_) => return Err("x64: a store to a constant".into()),
            }
            self.a.jmp(back);
        }
        // Out-of-line trap stubs: unwind to the entry trampoline with the trap code.
        let traps = std::mem::take(&mut self.trap_labels);
        for (code, l) in traps {
            let tc = self.traps.ok_or("x64: traps need a TrapConfig")?;
            self.a.bind(l);
            self.a
                .mov_load(true, asm::R10, RM::mem(asm::RBP, self.frame.ctx_off));
            self.a
                .mov_load(true, asm::RSP, RM::mem(asm::R10, tc.entry_sp_offset));
            self.a.mov_imm(asm::RAX, code as u64 + 1, true);
            self.a.ret();
        }
        self.pool();
        let fits = self.a.finish()?;
        let windows = if self.abi.win64 {
            self.cfi.windows(self.prologue_len)?
        } else {
            Vec::new()
        };
        let compiled = super::Compiled {
            unwind: self.cfi.bytes,
            windows_unwind: windows,
            rare: self.a.cut.unwrap_or(self.a.buf.len()),
            across: self.a.across,
            code: self.a.buf,
            relocs: self.relocs,
            calls: self.calls,
            direct_calls: Vec::new(),
            symbol_loads: self.symbol_loads,
            stack: self.frame.bytes(),
        };
        Ok((compiled, fits))
    }

    /// The moves on the ways to blocks, but for those to blocks that rarely run unless `all`.
    fn edge_moves(&mut self, all: bool) {
        let (now, later) = std::mem::take(&mut self.stubs).into_iter().partition(|s| all || !self.code.blocks[s.1].cold);
        self.stubs = later;
        let now: Vec<(Vec<Move>, usize, Label)> = now;
        for (moves, to, l) in now {
            self.a.bind(l);
            self.parallel(moves);
            let to = self.blocks[to];
            self.a.jmp(to);
        }
    }

    /// The tables and constants the code so far reads.
    fn pool(&mut self) {
        for (table, targets) in std::mem::take(&mut self.tables) {
            self.a.align(4, 0xcc);
            self.a.bind(table);
            for tl in targets {
                self.a.table_entry(tl, table);
            }
        }
        if !self.consts.is_empty() {
            self.a.align(16, 0xcc);
            for (lo, hi, l) in std::mem::take(&mut self.consts) {
                self.a.bind(l);
                self.a.u64(lo);
                self.a.u64(hi);
            }
        }
    }

    fn prologue(&mut self) {
        let fr = self.frame;
        self.a.push(asm::RBP);
        self.cfi.at(self.a.pos());
        self.cfi.cfa(7, 16);
        self.cfi.save(6, 16);
        self.cfi.win(self.a.pos(), 5 << 4, &[]);
        self.a.mov_rr(asm::RBP, asm::RSP);
        self.cfi.at(self.a.pos());
        self.cfi.cfa(6, 16);
        for (index, &g) in fr.gprs.iter().enumerate() {
            self.a.push(g);
            self.cfi.at(self.a.pos());
            self.cfi
                .save(crate::unwind::x64_register(g), 24 + index as u32 * 8);
            self.cfi.win(self.a.pos(), g << 4, &[]);
        }
        if fr.size > 0 {
            // Touch each page in order so the OS guard page grows the stack (Win64).
            for k in 1..=fr.size / 4096 {
                let disp = -(4096 * k as i32);
                self.a.op(
                    0,
                    false,
                    &[0x85],
                    asm::RAX,
                    RM::mem(asm::RSP, disp),
                    false,
                    0,
                );
            }
            self.a.alu_imm(true, 5, RM::Reg(asm::RSP), fr.size as i32);
            self.cfi.win(self.a.pos(), 0x11, &fr.size.to_le_bytes());
        }
        for (k, &x) in fr.xmms.iter().enumerate() {
            let m = RM::mem(asm::RBP, fr.xmm_off + 16 * k as i32);
            self.a.op(0xf3, false, &[0x0f, 0x7f], x, m, false, 0);
            self.cfi.at(self.a.pos());
            self.cfi
                .save(17 + x, (16 - fr.xmm_off - 16 * k as i32) as u32);
            let offset =
                (fr.size as i32 + 8 * fr.gprs.len() as i32 + fr.xmm_off + 16 * k as i32) as u32;
            self.cfi
                .win(self.a.pos(), (x << 4) | 9, &offset.to_le_bytes());
        }
        self.prologue_len = self.a.pos();
        let a0 = self.abi.int_args[0].hw;
        if fr.needs_ctx {
            self.a.mov_store(true, a0, RM::mem(asm::RBP, fr.ctx_off));
        }
        if let Some(tc) = self.traps {
            if let Some((off, code)) = tc.stack_limit {
                // cmp rsp, [ctx + limit]; jb overflow
                self.a
                    .op(0, true, &[0x3b], asm::RSP, RM::mem(a0, off), false, 0);
                let l = self.trap_label(code);
                self.a.jcc(CC::B.code(), l);
            }
        }
    }

    fn epilogue(&mut self) {
        self.cfi.at(self.a.pos());
        self.cfi.remember();
        let fr = self.frame;
        for (k, &x) in fr.xmms.iter().enumerate() {
            let m = RM::mem(asm::RBP, fr.xmm_off + 16 * k as i32);
            self.a.op(0xf3, false, &[0x0f, 0x6f], x, m, false, 0);
            self.cfi.at(self.a.pos());
            self.cfi.restore(17 + x);
        }
        // Windows recognizes a fixed stack adjustment followed by register pops.
        if fr.size > 0 {
            self.a.alu_imm(true, 0, RM::Reg(asm::RSP), fr.size as i32);
        }
        for &g in fr.gprs.iter().rev() {
            self.a.pop(g);
            self.cfi.at(self.a.pos());
            self.cfi.restore(crate::unwind::x64_register(g));
        }
        self.a.pop(asm::RBP);
        self.cfi.at(self.a.pos());
        self.cfi.cfa(7, 8);
        self.cfi.restore(6);
        self.a.ret();
        self.cfi.at(self.a.pos());
        self.cfi.reset();
    }

    /// Store (store) or reload the registers a cold call saves, in the call save area.
    fn save_regs(&mut self, regs: &[PReg], store: bool) {
        for (k, r) in regs.iter().enumerate() {
            let slot = self.frame.slot(self.alloc.save_slots + k as u32);
            match (r.class, store) {
                (RegClass::Int, true) => self.a.mov_store(true, r.hw, slot),
                (RegClass::Int, false) => self.a.mov_load(true, r.hw, slot),
                (RegClass::Float, true) => self.a.op(0xf2, false, &[0x0f, 0x11], r.hw, slot, false, 0),
                (RegClass::Float, false) => self.a.op(0xf2, false, &[0x0f, 0x10], r.hw, slot, false, 0),
            }
        }
    }

    fn inst(&mut self, inst: &MInst) -> Result<(), String> {
        if let MInst::Store {
            kind,
            src,
            addr:
                Amode {
                    base,
                    index: Some(index),
                    scale,
                    disp,
                },
        } = inst
        {
            // Base, index and value all spilled: three reloads, two scratch registers.
            if self.code.class(*src) == RegClass::Int
                && [base, index, src].iter().all(|v| !is_reg(self.loc(**v)))
            {
                let int = RegClass::Int;
                self.move_loc(self.loc(*base), Loc::Reg(super::regs::R10), int);
                self.move_loc(self.loc(*index), Loc::Reg(super::regs::R11), int);
                let m = RM::Mem {
                    base: asm::R10,
                    index: Some((asm::R11, *scale)),
                    disp: *disp,
                };
                self.a.op(0, true, &[0x8d], asm::R10, m, false, 0);
                self.move_loc(self.loc(*src), Loc::Reg(super::regs::R11), int);
                self.store(*kind, asm::R11, RM::mem(asm::R10, 0));
                self.held = [None; 4];
                return Ok(());
            }
        }
        self.prep(inst);
        match inst {
            MInst::Packed {
                opcode,
                imm,
                dst,
                src,
            } => {
                let d = self.r(*dst);
                let rm = self.rm(*src);
                if *opcode & super::inst::PACKED_PS != 0 {
                    self.a.op(
                        0,
                        false,
                        &[0x0f, *opcode as u8],
                        d,
                        rm,
                        false,
                        usize::from(imm.is_some()),
                    );
                } else if *opcode > 0xff {
                    self.a.op(
                        0x66,
                        false,
                        &[0x0f, 0x38, *opcode as u8],
                        d,
                        rm,
                        false,
                        usize::from(imm.is_some()),
                    );
                } else {
                    self.a.op(
                        0x66,
                        false,
                        &[0x0f, *opcode as u8],
                        d,
                        rm,
                        false,
                        usize::from(imm.is_some()),
                    );
                }
                if let Some(imm) = imm {
                    self.a.byte(*imm);
                }
            }
            MInst::Prefetch { addr } => {
                let rm = self.amode(addr);
                self.a.op(0, false, &[0x0f, 0x18], 1, rm, false, 0); // PREFETCHT0
            }
            MInst::AtomicAdd { addr, dst } => {
                let (p, d) = (self.r(*addr), self.r(*dst));
                self.a
                    .op(0xf0, false, &[0x0f, 0xc1], d, RM::mem(p, 0), false, 0);
            }
            MInst::AtomicCas {
                addr,
                expected,
                replacement,
                dst,
            } => {
                let (p, r) = (self.r(*addr), self.r(*replacement));
                // Fixed operands reserve/hint RAX in this allocator; the emitter
                // still performs the ABI-style input/output moves explicitly.
                self.a
                    .mov_load(false, asm::RAX, self.loc_rm(self.loc(*expected)));
                self.a
                    .op(0xf0, false, &[0x0f, 0xb1], r, RM::mem(p, 0), false, 0);
                self.move_loc(Loc::Reg(super::regs::RAX), self.loc(*dst), RegClass::Int);
            }
            MInst::Args { regs, stack } => {
                let moves = regs
                    .iter()
                    .map(|&(v, p)| Move {
                        src: Loc::Reg(p),
                        dst: self.loc(v),
                        class: p.class,
                    })
                    .collect();
                self.parallel(moves);
                for &(v, off) in stack {
                    let class = self.code.class(v);
                    let src = RM::mem(asm::RBP, off);
                    match self.loc(v) {
                        Loc::Reg(r) if class == RegClass::Int => self.a.mov_load(true, r.hw, src),
                        Loc::Reg(r) => self.a.op(0xf2, false, &[0x0f, 0x10], r.hw, src, false, 0),
                        Loc::Stack(s) => {
                            self.a.mov_load(true, asm::R10, src);
                            self.a.mov_store(true, asm::R10, self.frame.slot(s));
                        }
                        Loc::None => {}
                    }
                }
            }
            MInst::Mov { size, dst, src } => {
                let (s, d) = (self.place(*src), self.loc(*dst));
                match (size, d) {
                    (_, Loc::None) => {}
                    (_, d) if self.rewritten(d) => {
                        if (*size, s) != (Size::S64, Loc::Reg(super::regs::R10)) {
                            self.a.mov_load(*size == Size::S64, asm::R10, self.loc_rm(s));
                        }
                        self.post.push((super::regs::R10, d));
                    }
                    (Size::S64, d) if is_reg(s) || is_reg(d) => self.move_loc(s, d, RegClass::Int),
                    (Size::S32, Loc::Reg(d)) => self.a.mov_load(false, d.hw, self.loc_rm(s)),
                    (_, d) => {
                        self.a.mov_load(*size == Size::S64, asm::R10, self.loc_rm(s));
                        self.post.push((super::regs::R10, d));
                    }
                }
            }
            MInst::MovImm { dst, imm, .. } => match self.loc(*dst) {
                Loc::None => {}
                Loc::Reg(r) => self.a.mov_imm(r.hw, *imm, false),
                l => {
                    if let Ok(i) = i32::try_from(*imm as i64) {
                        self.a.op(0, true, &[0xc7], 0, self.loc_rm(l), false, 4);
                        self.a.u32(i as u32);
                    } else {
                        self.a.mov_imm(asm::R10, *imm, false);
                        self.post.push((super::regs::R10, l));
                    }
                }
            },
            MInst::Alu { op, size, dst, src } => {
                let d = self.r(*dst);
                match src {
                    RegImm::Imm(i) => self.a.alu_imm(size.w(), op.digit(), RM::Reg(d), *i),
                    RegImm::Wide(c) => {
                        let at = RM::Rip(self.constant(*c, 0));
                        self.a.op(0, true, &[op.digit() << 3 | 3], d, at, false, 0);
                    }
                    RegImm::Reg(s) => {
                        let rm = self.rm(*s);
                        self.a
                            .op(0, size.w(), &[op.digit() << 3 | 3], d, rm, false, 0);
                    }
                }
            }
            MInst::Cmp { size, a, b } => {
                let rm = self.rm(*a);
                match b {
                    RegImm::Imm(i) => self.a.alu_imm(size.w(), 7, rm, *i),
                    RegImm::Wide(c) => {
                        let at = RM::Rip(self.constant(*c, 0));
                        let ra = self.fetch(*a, rm);
                        self.a.op(0, true, &[0x3b], ra, at, false, 0);
                    }
                    RegImm::Reg(s) => match (rm, self.rm(*s)) {
                        (ra, RM::Reg(rb)) => self.a.op(0, size.w(), &[0x39], rb, ra, false, 0),
                        (ra, rb) => {
                            let ra = self.fetch(*a, ra);
                            self.a.op(0, size.w(), &[0x3b], ra, rb, false, 0);
                        }
                    },
                }
            }
            MInst::CmpByte { a, imm } => {
                let rm = self.rm(*a);
                self.a.byte_imm(0x80, 7, rm, *imm);
            }
            MInst::CmpMem { bytes, addr, b } => {
                let m = self.amode(addr);
                match b {
                    RegImm::Imm(i) if *bytes == 1 => self.a.byte_imm(0x80, 7, m, *i as u8),
                    RegImm::Imm(i) if *bytes == 2 => {
                        self.a.op(0x66, false, &[0x83], 7, m, false, 1);
                        self.a.byte(*i as u8);
                    }
                    RegImm::Imm(i) => self.a.alu_imm(*bytes == 8, 7, m, *i),
                    RegImm::Reg(s) => {
                        let r = self.r(*s);
                        self.a.op(0, *bytes == 8, &[0x39], r, m, false, 0);
                    }
                    RegImm::Wide(_) => return Err("x64: a wide constant compared with memory".into()),
                }
            }
            MInst::TestImm { size, a, imm } => {
                let rm = self.rm(*a);
                self.a.test_imm(if size.w() { 8 } else { 4 }, rm, *imm);
            }
            MInst::TestMem { bytes, addr, imm } => {
                let m = self.amode(addr);
                self.a.test_imm(*bytes, m, *imm);
            }
            MInst::AluToMem { op, size, addr, src } => {
                let m = self.amode(addr);
                match src {
                    RegImm::Imm(i) => self.a.alu_imm(size.w(), op.digit(), m, *i),
                    RegImm::Reg(s) => {
                        let r = self.r(*s);
                        self.a.op(0, size.w(), &[op.digit() << 3 | 1], r, m, false, 0);
                    }
                    RegImm::Wide(_) => return Err("x64: memory changed by a wide constant".into()),
                }
            }
            MInst::AluMem { op, size, dst, addr } => {
                let d = self.r(*dst);
                let m = self.amode(addr);
                self.a.op(0, size.w(), &[op.digit() << 3 | 3], d, m, false, 0);
            }
            MInst::Test { size, a, b } => match (self.rm(*a), self.rm(*b)) {
                (RM::Reg(ra), rb) => self.a.op(0, size.w(), &[0x85], ra, rb, false, 0),
                (ra, RM::Reg(rb)) => self.a.op(0, size.w(), &[0x85], rb, ra, false, 0),
                (ra, _) if a == b => self.a.alu_imm(size.w(), 7, ra, 0),
                (ra, rb) => {
                    let ra = self.fetch(*a, ra);
                    self.a.op(0, size.w(), &[0x85], ra, rb, false, 0);
                }
            },
            MInst::Bt { size, base, bit } => {
                let (rb, ri) = (self.r(*base), self.r(*bit));
                self.a.op(0, size.w(), &[0x0f, 0xa3], ri, RM::Reg(rb), false, 0);
            }
            MInst::Imul { size, dst, src } => {
                let d = self.r(*dst);
                let rm = self.rm(*src);
                self.a.op(0, size.w(), &[0x0f, 0xaf], d, rm, false, 0);
            }
            MInst::Imul3 {
                size,
                dst,
                src,
                imm,
            } => {
                let d = self.r(*dst);
                let rm = self.rm(*src);
                if let Ok(b) = i8::try_from(*imm) {
                    self.a.op(0, size.w(), &[0x6b], d, rm, false, 1);
                    self.a.byte(b as u8);
                } else {
                    self.a.op(0, size.w(), &[0x69], d, rm, false, 4);
                    self.a.u32(*imm as u32);
                }
            }
            MInst::Neg { size, dst } => {
                let d = self.r(*dst);
                self.a.op(0, size.w(), &[0xf7], 3, RM::Reg(d), false, 0);
            }
            MInst::Not { size, dst } => {
                let d = self.r(*dst);
                self.a.op(0, size.w(), &[0xf7], 2, RM::Reg(d), false, 0);
            }
            MInst::ShiftImm { op, size, dst, amt } => {
                let d = self.r(*dst);
                self.a
                    .op(0, size.w(), &[0xc1], *op as u8, RM::Reg(d), false, 1);
                self.a.byte(*amt);
            }
            MInst::ShiftCl { op, size, dst, amt } => {
                let src = self.loc(*amt);
                self.move_loc(src, Loc::Reg(super::regs::RCX), RegClass::Int);
                let d = self.r(*dst);
                self.a
                    .op(0, size.w(), &[0xd3], *op as u8, RM::Reg(d), false, 0);
            }
            MInst::ShiftX {
                op,
                size,
                dst,
                src,
                amt,
            } => {
                let pp = match op {
                    ShiftOp::Shl => 1,
                    ShiftOp::Sar => 2,
                    ShiftOp::Shr => 3,
                    _ => return Err("x64: no BMI2 rotate by register".into()),
                };
                let (d, s, n) = (self.r(*dst), self.r(*src), self.r(*amt));
                self.a.vex38(pp, size.w(), 0xf7, d, n, RM::Reg(s));
            }
            MInst::MulHi { signed, size, a, b, dst } => {
                let src = self.loc(*a);
                self.move_loc(src, Loc::Reg(super::regs::RAX), RegClass::Int);
                let rm = self.rm(*b);
                self.a.op(0, size.w(), &[0xf7], if *signed { 5 } else { 4 }, rm, false, 0);
                let d = self.loc(*dst);
                self.move_loc(Loc::Reg(super::regs::RDX), d, RegClass::Int);
            }
            MInst::Div {
                signed,
                size,
                rem,
                dividend,
                divisor,
                dst,
            } => {
                let src = self.loc(*dividend);
                self.move_loc(src, Loc::Reg(super::regs::RAX), RegClass::Int);
                if *signed {
                    if size.w() {
                        self.a.bytes(&[0x48, 0x99]);
                    } else {
                        self.a.byte(0x99);
                    }
                } else {
                    self.a.bytes(&[0x31, 0xd2]);
                }
                let rm = self.rm(*divisor);
                self.a.op(
                    0,
                    size.w(),
                    &[0xf7],
                    if *signed { 7 } else { 6 },
                    rm,
                    false,
                    0,
                );
                let out = if *rem {
                    super::regs::RDX
                } else {
                    super::regs::RAX
                };
                let d = self.loc(*dst);
                self.move_loc(Loc::Reg(out), d, RegClass::Int);
            }
            MInst::Bit { op, size, dst, src } => {
                let d = self.r(*dst);
                let rm = self.rm(*src);
                let w = size.w();
                let bits: u32 = if w { 64 } else { 32 };
                match op {
                    BitOp::Lzcnt => self.a.op(0xf3, w, &[0x0f, 0xbd], d, rm, false, 0),
                    BitOp::Tzcnt => self.a.op(0xf3, w, &[0x0f, 0xbc], d, rm, false, 0),
                    BitOp::Popcnt => self.a.op(0xf3, w, &[0x0f, 0xb8], d, rm, false, 0),
                    BitOp::ClzBsr => {
                        // clz = (bits - 1) ^ bsr, and (2 * bits - 1) ^ (bits - 1) = bits for 0.
                        self.a.op(0, w, &[0x0f, 0xbd], d, rm, false, 0);
                        self.a.mov_imm(asm::R11, 2 * bits as u64 - 1, true);
                        self.a
                            .op(0, w, &[0x0f, 0x44], d, RM::Reg(asm::R11), false, 0);
                        self.a.alu_imm(w, 6, RM::Reg(d), bits as i32 - 1);
                    }
                    BitOp::CtzBsf => {
                        self.a.op(0, w, &[0x0f, 0xbc], d, rm, false, 0);
                        self.a.mov_imm(asm::R11, bits as u64, true);
                        self.a
                            .op(0, w, &[0x0f, 0x44], d, RM::Reg(asm::R11), false, 0);
                    }
                }
            }
            MInst::MovX { ext, dst, src } => {
                let d = self.r(*dst);
                let rm = self.rm(*src);
                self.movx(*ext, d, rm);
            }
            MInst::Load { kind, dst, addr } => {
                let d = self.r(*dst);
                let m = self.amode(addr);
                match kind {
                    LoadKind::Plain(s) => self.a.mov_load(s.w(), d, m),
                    LoadKind::Ext(e) => self.movx(*e, d, m),
                    LoadKind::F32 => self.a.op(0xf3, false, &[0x0f, 0x10], d, m, false, 0),
                    LoadKind::F64 => self.a.op(0xf2, false, &[0x0f, 0x10], d, m, false, 0),
                    LoadKind::V128 => self.a.op(0, false, &[0x0f, 0x10], d, m, false, 0),
                }
            }
            MInst::SymbolAddr { dst, id } => {
                let d = self.r(*dst);
                self.a
                    .bytes(&[0x48 | ((d >> 3) << 2), 0x8b, 0x05 | ((d & 7) << 3)]);
                self.symbol_loads.push(Reloc {
                    offset: self.a.pos(),
                    func_id: *id,
                });
                self.a.u32(0);
            }
            MInst::Store { kind, src, addr } => {
                let s = self.r(*src);
                let m = self.amode(addr);
                self.store(*kind, s, m);
            }
            MInst::StoreImm { kind, imm, addr } => {
                let m = self.amode(addr);
                match kind {
                    StoreKind::B8 => self.a.byte_imm(0xc6, 0, m, *imm as u8),
                    _ => {
                        self.a.op(0, *kind == StoreKind::B64, &[0xc7], 0, m, false, 4);
                        self.a.u32(*imm as u32);
                    }
                }
            }
            MInst::UsualNan { dst, src, nan } => {
                let (d, s) = (self.r(*dst), self.r(*src));
                self.a.op(0x66, true, &[0x0f, 0x7e], s, RM::Reg(d), false, 0);
                self.usual_nan(s, RM::Reg(d), *nan);
            }
            MInst::StoreUsualNan { src, addr, nan } => {
                let s = self.r(*src);
                let m = self.amode(addr);
                self.movsd_store(s, m);
                self.usual_nan(s, m, *nan);
            }
            MInst::Lea { size, dst, addr } => {
                let d = self.r(*dst);
                let m = self.amode(addr);
                self.a.op(0, size.w(), &[0x8d], d, m, false, 0);
            }
            MInst::Setcc { cc, dst } => {
                let d = self.r(*dst);
                let set = |a: &mut Asm, c: CC, r: u8| {
                    a.op(0, false, &[0x0f, 0x90 + c.code()], 0, RM::Reg(r), true, 0)
                };
                match cc {
                    CC::FEq => {
                        set(&mut self.a, CC::E, d);
                        set(&mut self.a, CC::NP, asm::R11);
                        self.a.op(0, false, &[0x20], asm::R11, RM::Reg(d), true, 0);
                    }
                    CC::FNe => {
                        set(&mut self.a, CC::NE, d);
                        set(&mut self.a, CC::P, asm::R11);
                        self.a.op(0, false, &[0x08], asm::R11, RM::Reg(d), true, 0);
                    }
                    c => set(&mut self.a, *c, d),
                }
                self.a.op(0, false, &[0x0f, 0xb6], d, RM::Reg(d), true, 0);
            }
            MInst::Cmov { cc, size, dst, src } => {
                let d = self.r(*dst);
                let rm = self.rm(*src);
                let w = size.w();
                match cc {
                    CC::FNe => {
                        self.a
                            .op(0, w, &[0x0f, 0x40 + CC::NE.code()], d, rm, false, 0);
                        self.a
                            .op(0, w, &[0x0f, 0x40 + CC::P.code()], d, rm, false, 0);
                    }
                    CC::FEq => {
                        let skip = self.a.new_label();
                        self.a.jcc(CC::P.code(), skip);
                        self.a
                            .op(0, w, &[0x0f, 0x40 + CC::E.code()], d, rm, false, 0);
                        self.a.bind(skip);
                    }
                    c => self.a.op(0, w, &[0x0f, 0x40 + c.code()], d, rm, false, 0),
                }
            }
            MInst::XmmMov { dst, src, .. } => {
                let (s, d) = (self.place(*src), self.loc(*dst));
                if d == Loc::None || (is_reg(s) || is_reg(d)) && !self.rewritten(d) {
                    self.move_loc(s, d, RegClass::Float);
                } else {
                    let r = self.scratch(RegClass::Float, 0);
                    self.move_loc(s, Loc::Reg(r), RegClass::Float);
                    self.post.push((r, d));
                }
            }
            MInst::VConst { dst, lo, hi } => {
                let d = self.r(*dst);
                if *lo == 0 && *hi == 0 {
                    self.xorps(d, d);
                } else {
                    let l = self.constant(*lo, *hi);
                    self.a.op(0, false, &[0x0f, 0x10], d, RM::Rip(l), false, 0); // movups
                }
            }
            MInst::XmmConst { double, dst, bits } => {
                let d = self.r(*dst);
                if *bits == 0 {
                    self.xorps(d, d);
                } else {
                    let l = self.constant(*bits, 0);
                    let pfx = if *double { 0xf2 } else { 0xf3 };
                    self.a
                        .op(pfx, false, &[0x0f, 0x10], d, RM::Rip(l), false, 0);
                }
            }
            MInst::XmmAlu {
                op,
                double,
                dst,
                src,
            } => {
                let d = self.r(*dst);
                let rm = self.rm(*src);
                self.sse(*double, *op as u8, d, rm);
            }
            MInst::XmmAluMem { op, double, dst, addr } => {
                let d = self.r(*dst);
                let m = self.amode(addr);
                self.sse(*double, *op as u8, d, m);
            }
            MInst::XmmAluConst {
                op,
                double,
                dst,
                bits,
            } => {
                let d = self.r(*dst);
                let l = self.constant(*bits, 0);
                self.sse(*double, *op as u8, d, RM::Rip(l));
            }
            MInst::XmmSqrt { double, dst, src } => {
                let d = self.r(*dst);
                let rm = self.rm(*src);
                self.sse(*double, 0x51, d, rm);
            }
            MInst::XmmMinMax {
                min,
                double,
                dst,
                src,
            } => {
                // ZF catches both ties and unordered pairs. Test PF only there.
                let (d, s) = (self.r(*dst), self.r(*src));
                let (there, back) = (self.a.new_label(), self.a.new_label());
                self.ucomis(*double, d, RM::Reg(s));
                self.a.jcc(CC::E.code(), there);
                self.sse(*double, if *min { 0x5d } else { 0x5f }, d, RM::Reg(s));
                self.a.bind(back);
                self.ties.push(MinMaxTie { there, back, min: *min, double: *double, d, s });
            }
            MInst::XmmMask { op, dst, mask, .. } => {
                let d = self.r(*dst);
                let l = self.constant(*mask, *mask);
                self.a
                    .op(0, false, &[0x0f, *op as u8], d, RM::Rip(l), false, 0);
            }
            MInst::XmmRound {
                double,
                mode,
                dst,
                src,
            } => {
                let d = self.r(*dst);
                let rm = self.rm(*src);
                let opc = if *double { 0x0b } else { 0x0a };
                self.a.op(0x66, false, &[0x0f, 0x3a, opc], d, rm, false, 1);
                self.a.byte(*mode);
            }
            MInst::Ucomis { double, a, b } => {
                let ra = self.r(*a);
                let rm = self.rm(*b);
                self.ucomis(*double, ra, rm);
            }
            MInst::UcomisConst { double, a, bits } => {
                let ra = self.r(*a);
                let l = self.constant(*bits, 0);
                self.ucomis(*double, ra, RM::Rip(l));
            }
            MInst::UcomisMem { double, a, addr } => {
                let ra = self.r(*a);
                let m = self.amode(addr);
                self.ucomis(*double, ra, m);
            }
            MInst::XmmCmov { cc, dst, src, .. } => {
                let (d, s) = (self.r(*dst), self.r(*src));
                let skip = self.a.new_label();
                self.jcc_to(cc.invert(), skip);
                self.movaps(d, s);
                self.a.bind(skip);
            }
            MInst::CvtIntToFloat {
                src_size,
                double,
                dst,
                src,
            } => {
                let d = self.r(*dst);
                let rm = self.rm(*src);
                // Break the dependency on the destination's old upper lanes.
                self.xorps(d, d);
                let pfx = if *double { 0xf2 } else { 0xf3 };
                self.a.op(pfx, src_size.w(), &[0x0f, 0x2a], d, rm, false, 0);
            }
            MInst::CvtMemToFloat { src_size, double, dst, addr } => {
                let d = self.r(*dst);
                let m = self.amode(addr);
                self.xorps(d, d);
                let pfx = if *double { 0xf2 } else { 0xf3 };
                self.a.op(pfx, src_size.w(), &[0x0f, 0x2a], d, m, false, 0);
            }
            MInst::CvtFloatToInt {
                dst_size,
                double,
                dst,
                src,
            } => {
                let d = self.r(*dst);
                let rm = self.rm(*src);
                let pfx = if *double { 0xf2 } else { 0xf3 };
                self.a.op(pfx, dst_size.w(), &[0x0f, 0x2c], d, rm, false, 0);
            }
            MInst::CvtFloatFloat {
                to_double,
                dst,
                src,
            } => {
                let d = self.r(*dst);
                let rm = self.rm(*src);
                self.xorps(d, d);
                let pfx = if *to_double { 0xf3 } else { 0xf2 };
                self.a.op(pfx, false, &[0x0f, 0x5a], d, rm, false, 0);
            }
            MInst::GprToXmm { size, dst, src } => {
                let d = self.r(*dst);
                let rm = self.rm(*src);
                self.a.op(0x66, size.w(), &[0x0f, 0x6e], d, rm, false, 0);
            }
            MInst::XmmToGpr { size, dst, src } => {
                let d = self.r(*dst);
                match self.rm(*src) {
                    RM::Reg(s) => self
                        .a
                        .op(0x66, size.w(), &[0x0f, 0x7e], s, RM::Reg(d), false, 0),
                    m => self.a.mov_load(size.w(), d, m),
                }
            }
            MInst::Call(c) => {
                let CallInfo {
                    target,
                    reg_args,
                    stack_args,
                    rets,
                    ..
                } = &**c;
                for &(v, off) in stack_args {
                    let dst = RM::mem(asm::RSP, off);
                    match (self.code.class(v), self.loc(v)) {
                        (RegClass::Int, Loc::Reg(r)) => self.a.mov_store(true, r.hw, dst),
                        (RegClass::Float, Loc::Reg(r)) => {
                            self.a.op(0xf2, false, &[0x0f, 0x11], r.hw, dst, false, 0)
                        }
                        (_, l) => {
                            self.a.mov_load(true, asm::R10, self.loc_rm(l));
                            self.a.mov_store(true, asm::R10, dst);
                        }
                    }
                }
                let moves = reg_args
                    .iter()
                    .map(|&(v, p)| Move {
                        src: self.loc(v),
                        dst: Loc::Reg(p),
                        class: p.class,
                    })
                    .collect();
                self.parallel(moves);
                match target {
                    CallTarget::Func(id) if self.short_calls => {
                        self.a.byte(0xe8);
                        self.calls.push(Reloc {
                            offset: self.a.pos(),
                            func_id: *id,
                        });
                        self.a.u32(0);
                    }
                    CallTarget::Func(id) => {
                        // mov r11, imm64 (patched); call r11
                        self.a.bytes(&[0x49, 0xbb]);
                        self.relocs.push(Reloc {
                            offset: self.a.pos(),
                            func_id: *id,
                        });
                        self.a.u64(0);
                        self.a.bytes(&[0x41, 0xff, 0xd3]);
                    }
                    CallTarget::Reg(v) => {
                        let rm = self.rm(*v);
                        self.a.op(0, false, &[0xff], 2, rm, false, 0);
                    }
                }
                let moves = rets
                    .iter()
                    .map(|&(v, p)| Move {
                        src: Loc::Reg(p),
                        dst: self.loc(v),
                        class: p.class,
                    })
                    .collect();
                self.parallel(moves);
            }
            MInst::Jmp { target, args } => {
                let params = &self.code.blocks[*target].params;
                let moves = args
                    .iter()
                    .zip(params)
                    .map(|(&a, &p)| Move {
                        src: self.loc(a),
                        dst: self.alloc.entry_loc(p),
                        class: self.code.class(a),
                    })
                    .chain(self.alloc.edits.jump(self.at).iter().map(|m| m.1))
                    .collect();
                self.parallel(moves);
                let ti = self.fwd[*target];
                if ti != self.next {
                    let l = self.blocks[ti];
                    self.a.jmp(l);
                }
            }
            MInst::Jcc {
                cc,
                taken,
                not_taken,
            } => {
                let next = Some(self.next);
                let (t, ti) = self.way(*taken);
                let (n, ni) = self.way(*not_taken);
                if ti == ni && ti.is_some() {
                    if ti != next {
                        self.a.jmp(t);
                    }
                } else if ni == next {
                    self.jcc_to(*cc, t);
                } else if ti == next {
                    self.jcc_to(cc.invert(), n);
                } else if self.code.blocks[*taken].cold && !self.code.blocks[*not_taken].cold {
                    self.jcc_to(cc.invert(), n);
                    self.a.jmp(t);
                } else {
                    self.jcc_to(*cc, t);
                    self.a.jmp(n);
                }
            }
            MInst::JccTo { cc, target } => {
                self.split = true;
                let (l, _) = self.way(*target);
                self.jcc_to(*cc, l);
            }
            MInst::BrTable {
                index,
                targets,
                default,
            } => {
                let i = self.r(*index);
                if targets.len() <= FEW {
                    return self.few_ways(i, targets, *default);
                }
                self.a.alu_imm(false, 7, RM::Reg(i), targets.len() as i32);
                let (dl, _) = self.way(*default);
                self.a.jcc(CC::AE.code(), dl);
                let table = self.a.new_label();
                // lea r11, [rip + table]; movsxd r10, [r11 + i*4]; add r10, r11; jmp r10
                self.a
                    .op(0, true, &[0x8d], asm::R11, RM::Rip(table), false, 0);
                let entry = RM::Mem {
                    base: asm::R11,
                    index: Some((i, 2)),
                    disp: 0,
                };
                self.a.op(0, true, &[0x63], asm::R10, entry, false, 0);
                self.a
                    .op(0, true, &[0x01], asm::R11, RM::Reg(asm::R10), false, 0);
                self.a.op(0, false, &[0xff], 4, RM::Reg(asm::R10), false, 0);
                let targets = targets.iter().map(|&t| self.way(t).0).collect();
                self.tables.push((table, targets));
            }
            MInst::TrapIf { cc, code } => {
                let l = self.trap_label(*code);
                self.jcc_to(*cc, l);
            }
            MInst::Trap { code } => {
                let l = self.trap_label(*code);
                self.a.jmp(l);
            }
            MInst::Ret { vals } => {
                let moves = vals
                    .iter()
                    .map(|&(v, p)| Move {
                        src: self.loc(v),
                        dst: Loc::Reg(p),
                        class: p.class,
                    })
                    .collect();
                self.parallel(moves);
                self.epilogue();
            }
        }
        self.finish_inst(inst);
        Ok(())
    }

    fn store(&mut self, kind: StoreKind, s: u8, m: RM) {
        match kind {
            StoreKind::B8 => self.a.op(0, false, &[0x88], s, m, true, 0),
            StoreKind::B16 => self.a.op(0x66, false, &[0x89], s, m, false, 0),
            StoreKind::B32 => self.a.mov_store(false, s, m),
            StoreKind::B64 => self.a.mov_store(true, s, m),
            StoreKind::F32 => self.a.op(0xf3, false, &[0x0f, 0x11], s, m, false, 0),
            StoreKind::F64 => self.a.op(0xf2, false, &[0x0f, 0x11], s, m, false, 0),
            StoreKind::V128 => self.a.op(0, false, &[0x0f, 0x11], s, m, false, 0),
        }
    }

    fn sse(&mut self, double: bool, opc: u8, d: u8, rm: RM) {
        let pfx = if double { 0xf2 } else { 0xf3 };
        self.a.op(pfx, false, &[0x0f, opc], d, rm, false, 0);
    }

    /// Write `bits` to `to` instead when the F64 in `s`, which is there, is a NaN.
    fn usual_nan(&mut self, s: u8, to: RM, bits: u64) {
        let (there, back) = (self.a.new_label(), self.a.new_label());
        self.ucomis(true, s, RM::Reg(s));
        self.a.jcc(CC::P.code(), there);
        self.a.bind(back);
        self.nans.push((there, back, to, bits));
    }

    fn ucomis(&mut self, double: bool, a: u8, rm: RM) {
        let pfx = if double { 0x66 } else { 0 };
        self.a.op(pfx, false, &[0x0f, 0x2e], a, rm, false, 0);
    }

    fn movx(&mut self, ext: Ext, d: u8, rm: RM) {
        match ext {
            Ext::S { from: 8, to } => self.a.op(0, to.w(), &[0x0f, 0xbe], d, rm, true, 0),
            Ext::S { from: 16, to } => self.a.op(0, to.w(), &[0x0f, 0xbf], d, rm, false, 0),
            Ext::S { .. } => self.a.op(0, true, &[0x63], d, rm, false, 0),
            Ext::Z { from: 8 } => self.a.op(0, false, &[0x0f, 0xb6], d, rm, true, 0),
            Ext::Z { .. } => self.a.op(0, false, &[0x0f, 0xb7], d, rm, false, 0),
        }
    }
}
