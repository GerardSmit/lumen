//! Allocated [`MInst`]s → machine code.
//!
//! Frame (the frame record at `fp` links the chain for debuggers and profilers; everything else
//! is addressed from `sp`, which is fixed after the prologue — the outgoing-argument area is
//! preallocated — so every offset is a positive scaled immediate):
//!
//! ```text
//! [fp + 16 ..]    incoming stack arguments
//! [fp + 8]        saved x30 (lr)
//! [fp]            saved x29 (caller's fp)
//!                 padding to 16
//! [sp + save]     saved callee-saved x19..x28, then d8..d15
//! [sp + ctx]      context pointer (parameter 0), for trap stubs
//! [sp + slots]    spill slots, 8 bytes each
//! [sp ..]         outgoing stack arguments
//! ```
//!
//! A spilled operand that must be in a register is reloaded into a scratch register (`x16`,
//! `x17`, `x30`, or `v30`/`v31`) and stored back after the instruction if written. `x16`/`x17`
//! also serve memory-to-memory moves and parallel-move cycles, and `x30` is free because the
//! prologue saved it.

use super::asm::{self, Asm, Cond, FInt, Label, LdSt, LogImm, PairMode, Rrr, FP, LR, SP, X16, X17, ZR};
use super::inst::*;
use super::regs::FSCRATCH;
use super::{Reloc, TrapConfig};
use crate::machinst::*;
use crate::regalloc::Allocation;

/// Largest sp-relative frame the emitter addresses with scaled 12-bit offsets.
const MAX_FRAME: u32 = 32 * 1024;

pub struct Frame {
    gprs: Vec<u8>,
    fprs: Vec<u8>,
    /// Bytes between `sp` and `fp` after the prologue (a multiple of 16).
    size: u32,
    slot_base: u32,
    ctx_off: u32,
    save_off: u32,
    needs_ctx: bool,
    wide: bool,
}

impl Frame {
    /// All of it, with the return address and the caller's frame pointer.
    pub fn bytes(&self) -> u32 {
        16 + self.size
    }

    pub fn new(
        alloc: &Allocation,
        outgoing: u32,
        needs_ctx: bool,
        wide: bool,
    ) -> Result<Frame, String> {
        let mut gprs = Vec::new();
        let mut fprs = Vec::new();
        for r in alloc.used_callee_saved.iter() {
            match r.class {
                RegClass::Int => gprs.push(r.hw),
                RegClass::Float => fprs.push(r.hw),
            }
        }
        let stride = if wide { 16 } else { 8 };
        let slot_base = outgoing.div_ceil(stride) * stride;
        let ctx_off = slot_base + stride * alloc.num_slots;
        let save_off = ctx_off + 8;
        let size = (save_off + 8 * (gprs.len() + fprs.len()) as u32).div_ceil(16) * 16;
        if size > MAX_FRAME {
            return Err(format!("aarch64: frame of {size} bytes is too large"));
        }
        Ok(Frame {
            gprs,
            fprs,
            size,
            slot_base,
            ctx_off,
            save_off,
            needs_ctx,
            wide,
        })
    }

    fn slot(&self, s: u32) -> i64 {
        (self.slot_base + (if self.wide { 16 } else { 8 }) * s) as i64
    }
}

/// `sp -= bytes` (`sub: true`) or `sp += bytes`, for any `bytes` below 16 MiB.
pub fn adjust_sp(a: &mut Asm, sub: bool, bytes: u32) {
    debug_assert!(bytes < 1 << 24);
    let (hi, lo) = (bytes >> 12, bytes & 0xfff);
    if hi != 0 {
        a.add_imm(true, sub, SP, SP, hi, true);
    }
    if lo != 0 {
        a.add_imm(true, sub, SP, SP, lo, false);
    }
}

pub struct Emitter<'a> {
    cfi: crate::unwind::Cfi,
    windows: bool,
    win: crate::unwind::ArmWindows,
    features: u64,
    loop_alignment: usize,
    code: &'a VCode<MInst>,
    alloc: &'a Allocation,
    frame: &'a Frame,
    traps: Option<&'a TrapConfig>,
    pub a: Asm,
    blocks: Vec<Label>,
    ways: Ways,
    /// The block that saves the registers, if the prologue does not, and whether they are where the code
    /// goes on.
    gate: Option<usize>,
    saved: bool,
    /// The block whose code follows.
    next: usize,
    /// The block and the instruction that are emitted.
    block: usize,
    at: usize,
    /// Tests of a bit do not rely on their short reach.
    far: bool,
    /// Some do.
    short: bool,
    trap_labels: Vec<(u32, Label)>,
    /// Literal pool: float constants (bits) and external function addresses (id).
    consts: Vec<(u64, Label)>,
    funcs: Vec<(u32, Label)>,
    tables: Vec<(Label, Vec<Label>)>,
    pub relocs: Vec<Reloc>,
    pub direct_calls: Vec<Reloc>,
    pub symbol_loads: Vec<Reloc>,
    /// Scratch registers assigned to spilled operands of the current instruction.
    map: Vec<(VReg, PReg)>,
    post: Vec<(PReg, Loc)>,
}

const INT_SCRATCH: [u8; 3] = [X16, X17, LR];

impl<'a> Emitter<'a> {
    pub fn new(
        code: &'a VCode<MInst>,
        alloc: &'a Allocation,
        frame: &'a Frame,
        traps: Option<&'a TrapConfig>,
    ) -> Emitter<'a> {
        let mut a = Asm::new();
        let blocks = (0..code.blocks.len()).map(|_| a.new_label()).collect();
        Emitter {
            cfi: Default::default(),
            windows: false,
            win: Default::default(),
            features: 0,
            loop_alignment: 4,
            code,
            alloc,
            frame,
            traps,
            a,
            blocks,
            ways: Ways::new(alloc.destinations(code)),
            gate: None,
            saved: true,
            next: 0,
            block: 0,
            at: 0,
            far: false,
            short: false,
            trap_labels: Vec::new(),
            consts: Vec::new(),
            funcs: Vec::new(),
            tables: Vec::new(),
            relocs: Vec::new(),
            direct_calls: Vec::new(),
            symbol_loads: Vec::new(),
            map: Vec::new(),
            post: Vec::new(),
        }
    }

    pub fn with_loop_alignment(mut self, alignment: usize) -> Self {
        self.loop_alignment = alignment;
        self
    }

    pub fn with_windows(mut self, windows: bool) -> Self {
        self.windows = windows;
        self
    }

    pub fn with_features(mut self, features: u64) -> Self {
        self.features = features;
        self
    }

    pub fn with_far_tests(mut self, far: bool) -> Self {
        self.far = far;
        self
    }

    pub fn with_gate(mut self, gate: Option<usize>) -> Self {
        self.gate = gate;
        self.saved = gate.is_none();
        self
    }

    /// Whether block `b` runs before the registers are saved.
    fn early(&self, b: usize) -> bool {
        self.gate.is_some() && self.code.before[b]
    }

    fn loc(&self, v: VReg) -> Loc {
        self.alloc.loc_at(v, self.at)
    }

    /// The moves that put a value from its register in its slot, or the other way round.
    fn edit<K>(&mut self, moves: &[(K, Move)]) {
        if !moves.is_empty() {
            self.parallel(moves.iter().map(|m| m.1).collect());
        }
    }

    /// Where a branch to block `to` that is not the only way there goes, and the block that is
    /// if it goes there directly.
    fn way(&mut self, to: usize) -> (Label, Option<usize>) {
        let a = &mut self.a;
        self.ways.go(to, self.alloc.edits.edge(self.block, to), &self.blocks, || a.new_label())
    }

    /// The moves on the ways to blocks, but for those to blocks that rarely run unless `all`.
    fn edge_moves(&mut self, all: bool) {
        for (moves, to, l) in self.ways.apart(all, &self.code.blocks) {
            self.a.bind(l);
            self.set_saved(!self.early(to));
            self.parallel(moves);
            self.a.b(self.blocks[to]);
        }
    }

    /// Go to `taken` or to `not_taken`, by a branch that `test` emits: to the label it gets where the
    /// condition is what it gets.
    fn two_ways(&mut self, taken: usize, not_taken: usize, test: impl FnOnce(&mut Self, bool, Label)) {
        let (yes, no) = (self.way(taken), self.way(not_taken));
        let (branch, rest) = fork(yes, no, self.next, self.usual(not_taken, taken));
        if let Some((so, to)) = branch {
            test(self, so, to);
        }
        if let Some(to) = rest {
            self.a.b(to);
        }
    }

    /// Store (`store`) or reload the registers a rare call saves.
    fn save_regs(&mut self, regs: &[PReg], store: bool) {
        for (k, &r) in regs.iter().enumerate() {
            let slot = Loc::Stack(self.alloc.save_slots + k as u32);
            let (from, to) = if store { (Loc::Reg(r), slot) } else { (slot, Loc::Reg(r)) };
            self.move_loc(from, to, r.class);
        }
    }

    // C ABI operands in x0/w1/w2; w0 is the old value. Caller-save registers
    // are already clobbered by the intrinsic's CallInfo, including retry scratch.
    fn atomic32(&mut self, id: u32) {
        self.a.mov(true, 3, 0);
        if self.features & lumen_common::target::aarch64::LSE != 0 {
            if id == crate::atomics::ADD32 {
                self.a.word(0xb8e0_0000 | (1 << 16) | (3 << 5)); // ldaddal w1,w0,[x3]
            } else {
                self.a.mov(false, 0, 1);
                self.a.word(0x88e0_fc00 | (3 << 5) | 2); // casal w0,w2,[x3]
            }
            return;
        }
        let retry = self.a.new_label();
        let mismatch = self.a.new_label();
        let done = self.a.new_label();
        self.a.bind(retry);
        self.a.word(0x885f_fc00 | (3 << 5)); // ldaxr w0,[x3]
        if id == crate::atomics::ADD32 {
            self.a.rrr(Rrr::Add, false, 4, 0, 1);
            self.a.word(0x8800_fc00 | (5 << 16) | (3 << 5) | 4); // stlxr w5,w4,[x3]
            self.a.cbz(true, false, 5, retry);
        } else {
            self.a.rrr(Rrr::Subs, false, ZR, 0, 1);
            self.a.b_cond(Cond::Ne, mismatch);
            self.a.word(0x8800_fc00 | (4 << 16) | (3 << 5) | 2); // stlxr w4,w2,[x3]
            self.a.cbz(true, false, 4, retry);
            self.a.b(done);
            self.a.bind(mismatch);
            self.a.word(0xd503_3f5f); // clrex
            self.a.bind(done);
        }
    }

    fn scratch(class: RegClass, i: usize) -> PReg {
        match class {
            RegClass::Int => PReg::int(INT_SCRATCH[i]),
            RegClass::Float => FSCRATCH[i],
        }
    }

    // ----- moves -----

    /// Whether the block `a` runs more often than `b`.
    fn usual(&self, a: usize, b: usize) -> bool {
        self.code.blocks[a].often > self.code.blocks[b].often
    }

    fn slot_of(&self, l: Loc) -> i64 {
        match l {
            Loc::Stack(s) => self.frame.slot(s),
            l => panic!("aarch64: {l:?} is not a spill slot"),
        }
    }

    fn move_loc(&mut self, src: Loc, dst: Loc, class: RegClass) {
        if src == dst || dst == Loc::None {
            return;
        }
        let (ld, st) = match class {
            RegClass::Int => (LdSt::LdrX, LdSt::StrX),
            RegClass::Float if self.frame.wide => (LdSt::LdrQ, LdSt::StrQ),
            RegClass::Float => (LdSt::LdrD, LdSt::StrD),
        };
        match (src, dst) {
            (Loc::Reg(s), Loc::Reg(d)) => match class {
                RegClass::Int => self.a.mov(true, d.hw, s.hw),
                RegClass::Float if self.frame.wide => self
                    .a
                    .word(0x4ea0_1c00 | (s.hw as u32) << 16 | (s.hw as u32) << 5 | d.hw as u32),
                RegClass::Float => self.a.fmov(d.hw, s.hw),
            },
            (Loc::Reg(s), _) => self.a.ldst(st, s.hw, SP, self.slot_of(dst)),
            (_, Loc::Reg(d)) => self.a.ldst(ld, d.hw, SP, self.slot_of(src)),
            _ => {
                if class == RegClass::Float && self.frame.wide {
                    self.a.ldst(ld, FSCRATCH[0].hw, SP, self.slot_of(src));
                    self.a.ldst(st, FSCRATCH[0].hw, SP, self.slot_of(dst));
                    return;
                }
                // Slot to slot: the raw bits through x16, for either class.
                self.a.ldst(LdSt::LdrX, X16, SP, self.slot_of(src));
                self.a.ldst(LdSt::StrX, X16, SP, self.slot_of(dst));
            }
        }
    }

    fn parallel(&mut self, moves: Vec<Move>) {
        let moves: Vec<Move> = moves.into_iter().filter(|m| m.dst != Loc::None).collect();
        let seq = sequence_parallel_moves(&moves, |c| match c {
            RegClass::Int => PReg::int(X17),
            RegClass::Float => FSCRATCH[1],
        });
        for m in seq {
            self.move_loc(m.src, m.dst, m.class);
        }
    }

    // ----- operands -----

    /// Assign scratch registers to spilled register operands and reload the ones read.
    fn prep(&mut self, inst: &MInst) {
        self.map.clear();
        self.post.clear();
        let mut ops = Vec::new();
        inst.operands(&mut ops);
        let mut used = [0usize; 2];
        for o in &ops {
            if o.constraint != Constraint::Reg || self.map.iter().any(|m| m.0 == o.vreg) {
                continue;
            }
            let l = self.loc(o.vreg);
            if matches!(l, Loc::Reg(_)) {
                continue;
            }
            let class = self.code.class(o.vreg);
            let ci = (class == RegClass::Float) as usize;
            let n = if ci == 0 {
                INT_SCRATCH.len()
            } else {
                FSCRATCH.len()
            };
            // Defs are written after every use is read, so a def may share a use's scratch.
            let r = if used[ci] == n && o.kind == OperandKind::Def {
                Self::scratch(class, 0)
            } else {
                assert!(
                    used[ci] < n,
                    "aarch64: out of scratch registers for {inst:?}"
                );
                used[ci] += 1;
                Self::scratch(class, used[ci] - 1)
            };
            self.map.push((o.vreg, r));
            if o.kind != OperandKind::Def {
                self.move_loc(l, Loc::Reg(r), class);
            }
            if o.kind != OperandKind::Use && l != Loc::None {
                self.post.push((r, l));
            }
        }
    }

    fn finish_inst(&mut self) {
        for (r, l) in std::mem::take(&mut self.post) {
            self.move_loc(Loc::Reg(r), l, r.class);
        }
    }

    /// The register holding `v` for the current instruction.
    fn r(&self, v: VReg) -> u8 {
        if let Some(m) = self.map.iter().find(|m| m.0 == v) {
            return m.1.hw;
        }
        match self.loc(v) {
            Loc::Reg(r) => r.hw,
            l => panic!("aarch64: {v:?} expected in a register, found {l:?}"),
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

    fn constant(&mut self, bits: u64) -> Label {
        if let Some(&(_, l)) = self.consts.iter().find(|c| c.0 == bits) {
            return l;
        }
        let l = self.a.new_label();
        self.consts.push((bits, l));
        l
    }

    fn func_label(&mut self, id: u32) -> Label {
        if let Some(&(_, l)) = self.funcs.iter().find(|c| c.0 == id) {
            return l;
        }
        let l = self.a.new_label();
        self.funcs.push((id, l));
        l
    }

    // ----- function -----

    /// The code, unless a test of a bit does not reach.
    pub fn emit(mut self) -> Result<Option<super::Compiled>, String> {
        self.prologue();
        let (code, alloc) = (self.code, self.alloc);
        let (order, usual) = crate::machinst::emitted(&code.blocks, &self.ways.to);
        // Blocks that something behind them goes back to.
        let mut heads = vec![false; code.blocks.len()];
        if self.loop_alignment > 4 {
            let mut there = vec![false; code.blocks.len()];
            for &b in &order {
                there[b] = true;
                for &s in &code.blocks[b].succs {
                    let to = self.ways.to[s];
                    heads[to] |= there[to];
                }
            }
        }
        for (at, &bi) in order.iter().enumerate() {
            if at == usual {
                self.edge_moves(false);
            }
            // (Moves may come between the last of the usual blocks and the first rare one.)
            self.next = order.get(at + 1).filter(|_| at + 1 != usual).map_or(usize::MAX, |&b| b);
            if heads[bi] {
                while !self.a.pos().is_multiple_of(self.loop_alignment) {
                    self.a.word(0xd503201f);
                }
            }
            self.a.bind(self.blocks[bi]);
            self.block = bi;
            self.set_saved(!self.early(bi));
            if self.gate == Some(bi) {
                self.preserve(true, 0);
                self.saved = true;
            }
            self.edit(alloc.edits.start(bi));
            for i in code.blocks[bi].start..code.blocks[bi].end {
                self.at = i;
                self.edit(alloc.edits.before(i));
                let saves = match alloc.call_saves.binary_search_by_key(&(i as u32), |s| s.0) {
                    Ok(k) => &alloc.call_saves[k].1[..],
                    Err(_) => &[],
                };
                self.save_regs(saves, true);
                self.inst(&code.insts[i])?;
                self.save_regs(saves, false);
                self.edit(alloc.edits.after(i));
            }
        }
        self.edge_moves(true);
        if self.short && self.a.pos() >= 1 << 15 {
            return Ok(None);
        }
        // Out-of-line trap stubs: unwind to the entry trampoline with the trap code, exactly as
        // the guard-page fault handler does (see `super::trampoline`).
        let traps = std::mem::take(&mut self.trap_labels);
        for (code, l) in traps {
            let tc = self.traps.ok_or("aarch64: traps need a TrapConfig")?;
            self.a.bind(l);
            self.a.ldst(LdSt::LdrX, X16, SP, self.frame.ctx_off as i64);
            self.a
                .ldst_any(LdSt::LdrX, X16, X16, tc.entry_sp_offset as i64, X17);
            self.a.ldst_post(LdSt::LdrX, X17, X16, 8);
            self.a.mov_sp(SP, X16);
            self.a.mov_imm(0, code as u64 + 1);
            self.a.br(X17);
        }
        for (table, targets) in std::mem::take(&mut self.tables) {
            self.a.bind(table);
            for t in targets {
                self.a.table_entry(t, table);
            }
        }
        if !self.consts.is_empty() || !self.funcs.is_empty() {
            self.a.align(8);
            for (bits, l) in std::mem::take(&mut self.consts) {
                self.a.bind(l);
                self.a.u64(bits);
            }
            for (id, l) in std::mem::take(&mut self.funcs) {
                self.a.bind(l);
                self.relocs.push(Reloc {
                    offset: self.a.pos(),
                    func_id: id,
                });
                self.a.u64(0);
            }
        }
        self.a.finish()?;
        let windows = if self.windows {
            self.win.finish(self.a.buf.len())?
        } else {
            Vec::new()
        };
        Ok(Some(super::Compiled {
            unwind: self.cfi.bytes,
            windows_unwind: windows,
            code: self.a.buf,
            relocs: self.relocs,
            direct_calls: self.direct_calls,
            symbol_loads: self.symbol_loads,
            stack: self.frame.bytes(),
            ..Default::default()
        }))
    }

    fn stack_adjust(&mut self, sub: bool, bytes: u32, prologue: bool, codes: &mut Vec<u8>) {
        let hi = bytes >> 12;
        let lo = bytes & 0xfff;
        for (value, shifted) in [(hi, true), (lo, false)] {
            if value == 0 {
                continue;
            }
            self.a.add_imm(true, sub, SP, SP, value, shifted);
            if self.windows {
                let code = crate::unwind::arm_alloc(if shifted { value << 12 } else { value });
                if prologue {
                    self.win.prologue.push(code);
                } else {
                    codes.extend_from_slice(&code);
                }
            }
        }
    }

    /// The registers that are the caller's, as [`Frame`] keeps them: number and whether it is a float one.
    fn preserved(&self) -> Vec<(u8, bool)> {
        let fr = self.frame;
        fr.gprs.iter().map(|&g| (g, false)).chain(fr.fprs.iter().map(|&f| (f, true))).collect()
    }

    /// Save (`store`) or load the registers that are the caller's, with the lowest `lower` bytes of the
    /// frame not there. Gives what tells Windows.
    fn preserve(&mut self, store: bool, lower: u32) -> Vec<Vec<u8>> {
        let regs = self.preserved();
        let mut codes = Vec::new();
        let mut k = 0;
        while let Some(&(r, fp)) = regs.get(k) {
            let off = (self.frame.save_off - lower) as usize + 8 * k;
            let second = regs.get(k + 1).filter(|n| n.1 == fp && !self.windows && off < 504);
            match second {
                Some(&(second, _)) => self.a.pair(!store, fp, PairMode::Offset, r, second, SP, off as i32),
                None => {
                    let op = match (store, fp) {
                        (true, false) => LdSt::StrX,
                        (true, true) => LdSt::StrD,
                        (false, false) => LdSt::LdrX,
                        (false, true) => LdSt::LdrD,
                    };
                    self.a.ldst(op, r, SP, off as i64);
                }
            }
            let count = 1 + second.is_some() as usize;
            self.tell_saved(&regs[k..k + count], k, store);
            if self.windows {
                codes.push(crate::unwind::arm_save(r, fp, off as u32));
            }
            k += count;
        }
        codes
    }

    /// From here on `regs`, of [`Self::preserved`] from number `first` on, are saved or are not.
    fn tell_saved(&mut self, regs: &[(u8, bool)], first: usize, saved: bool) {
        self.cfi.at(self.a.pos());
        for (k, &(r, fp)) in regs.iter().enumerate() {
            let r = if fp { 64 + r } else { r };
            if saved {
                self.cfi.save(r, self.frame.bytes() - self.frame.save_off - 8 * (first + k) as u32);
            } else {
                self.cfi.restore(r);
            }
        }
    }

    /// The code that follows runs with the registers saved, or without.
    fn set_saved(&mut self, saved: bool) {
        if std::mem::replace(&mut self.saved, saved) != saved {
            self.tell_saved(&self.preserved(), 0, saved);
        }
    }

    fn prologue(&mut self) {
        let fr = self.frame;
        self.a.pair(false, false, PairMode::Pre, FP, LR, SP, -16);
        self.cfi.at(self.a.pos());
        self.cfi.cfa(31, 16);
        self.cfi.save(29, 16);
        self.cfi.save(30, 8);
        if self.windows {
            self.win.prologue.push(vec![0x81]);
        }
        self.a.mov_sp(FP, SP);
        self.cfi.at(self.a.pos());
        self.cfi.cfa(29, 16);
        if self.windows {
            self.win.prologue.push(vec![0xe1]);
        }
        // Save registers before allocating the lower local area so Windows
        // save_reg/save_freg offsets stay within their 504-byte encoding.
        let lower = if self.windows { fr.save_off & !15 } else { 0 };
        let upper = fr.size - lower;
        let mut unused = Vec::new();
        if !self.windows {
            for k in 1..=upper / 4096 {
                self.a.add_imm(true, true, X16, SP, k, true);
                self.a.ldst(LdSt::LdrX, X17, X16, 0);
            }
        }
        self.stack_adjust(true, upper, true, &mut unused);
        if self.gate.is_none() {
            let codes = self.preserve(true, lower);
            self.win.prologue.extend(codes);
        }
        if self.windows {
            for k in 1..=lower / 4096 {
                self.a.add_imm(true, true, X16, SP, k, true);
                self.a.ldst(LdSt::LdrX, X17, X16, 0);
                self.win.prologue.extend([vec![0xe3], vec![0xe3]]);
            }
            self.stack_adjust(true, lower, true, &mut unused);
        }
        if fr.needs_ctx {
            self.a.ldst(LdSt::StrX, 0, SP, fr.ctx_off as i64);
        }
        if let Some(tc) = self.traps {
            if let Some((off, code)) = tc.stack_limit {
                self.a.ldst_any(LdSt::LdrX, X16, 0, off as i64, X17);
                self.a.cmp_ext(SP, X16);
                let l = self.trap_label(code);
                self.a.b_cond(Cond::Lo, l);
            }
        }
    }

    fn epilogue(&mut self) {
        self.cfi.at(self.a.pos());
        self.cfi.remember();
        let pc = self.a.pos();
        let fr = self.frame;
        let lower = if self.windows { fr.save_off & !15 } else { 0 };
        let upper = fr.size - lower;
        let mut codes = Vec::new();
        if self.windows {
            self.stack_adjust(false, lower, false, &mut codes);
        }
        if !self.early(self.block) {
            codes.extend(self.preserve(false, lower).concat());
        }
        if self.windows {
            self.stack_adjust(false, upper, false, &mut codes);
        } else {
            self.a.mov_sp(SP, FP);
        }
        // From here the CFA uses SP, because the frame pointer is about to change.
        self.cfi.at(self.a.pos());
        self.cfi.cfa(31, 16);
        self.a.pair(true, false, PairMode::Post, FP, LR, SP, 16);
        self.cfi.at(self.a.pos());
        self.cfi.cfa(31, 0);
        self.cfi.restore(29);
        self.cfi.restore(30);
        self.a.ret();
        if self.windows {
            codes.extend_from_slice(&[0x81, 0xe4]);
            self.win.epilogues.push((pc, codes));
        }
        self.cfi.at(self.a.pos());
        self.cfi.reset();
    }

    fn amode_ldst(&mut self, op: LdSt, rt: u8, addr: &Amode) {
        match *addr {
            Amode::Imm(b, off) => {
                let b = self.r(b);
                self.a.ldst(op, rt, b, off as i64);
            }
            Amode::Reg(b, i, scaled) => {
                let (b, i) = (self.r(b), self.r(i));
                self.a.ldst_reg(op, rt, b, i, scaled, false);
            }
            Amode::Sxtw(b, i, scaled) => {
                let (b, i) = (self.r(b), self.r(i));
                self.a.ldst_reg(op, rt, b, i, scaled, true);
            }
        }
    }

    fn inst(&mut self, inst: &MInst) -> Result<(), String> {
        self.prep(inst);
        match inst {
            MInst::Prefetch { addr } => self.amode_ldst(LdSt::Prfm, 0, addr),
            MInst::VZero { dst } => {
                let d = self.r(*dst) as u32;
                self.a.word(0x6e20_1c00 | d << 16 | d << 5 | d);
            }
            MInst::Vector { op, dst, a, b } => {
                use crate::ir::VectorOp::*;
                let (d, mut a, mut b) = (self.r(*dst) as u32, self.r(*a) as u32, self.r(*b) as u32);
                let opcode = match op {
                    I32x4Add => 0x4ea0_8400,
                    I32x4Mul => 0x4ea0_9c00,
                    I32x4Min => 0x4ea0_6c00,
                    I32x4Max => 0x4ea0_6400,
                    I32x4Eq => 0x6ea0_8c00,
                    I32x4Lt => {
                        std::mem::swap(&mut a, &mut b);
                        0x4ea0_3400
                    }
                    F64x2Add => 0x4e60_d400,
                    F64x2Mul => 0x6e60_dc00,
                    F64x2Min => 0x4ee0_f400,
                    F64x2Max => 0x4e60_f400,
                    F64x2Eq => 0x4e60_e400,
                    F64x2Lt => {
                        std::mem::swap(&mut a, &mut b);
                        0x6ee0_e400
                    }
                    And => 0x4e20_1c00,
                    AndNot => 0x4e60_1c00,
                    Or => 0x4ea0_1c00,
                    Xor => 0x6e20_1c00,
                    I32x4Sub => 0x6ea0_8400,
                    F64x2Sub => 0x4ee0_d400,
                    F64x2Div => 0x6e60_fc00,
                    F32x4Add => 0x4e20_d400,
                    F32x4Sub => 0x4ea0_d400,
                    F32x4Mul => 0x6e20_dc00,
                    F32x4Div => 0x6e20_fc00,
                    F32x4Min => 0x4ea0_f400,
                    F32x4Max => 0x4e20_f400,
                    F32x4Eq => 0x4e20_e400,
                    F32x4Lt => {
                        std::mem::swap(&mut a, &mut b);
                        0x6ea0_e400
                    }
                };
                self.a.word(opcode | b << 16 | a << 5 | d);
            }
            MInst::VConst { dst, lo, hi } => {
                let d = self.r(*dst) as u32;
                self.a.mov_imm(X16, *lo);
                self.a.word(0x9e67_0000 | (X16 as u32) << 5 | d); // fmov d, x16
                if *hi != 0 {
                    self.a.mov_imm(X16, *hi);
                    self.a.word(0x4e18_1c00 | (X16 as u32) << 5 | d); // ins v.d[1], x16
                }
            }
            MInst::VSplat { lane, dst, src } => {
                let (d, s) = (self.r(*dst) as u32, self.r(*src) as u32);
                let opcode = match lane {
                    crate::ir::Lane::I32 => 0x4e04_0c00, // dup v.4s, w
                    crate::ir::Lane::F32 => 0x4e04_0400, // dup v.4s, v.s[0]
                    crate::ir::Lane::F64 => 0x4e08_0400, // dup v.2d, v.d[0]
                };
                self.a.word(opcode | s << 5 | d);
            }
            MInst::VExtract { lane, idx, dst, src } => {
                let (d, s, i) = (self.r(*dst) as u32, self.r(*src) as u32, *idx as u32);
                let word = match lane {
                    crate::ir::Lane::I32 => 0x0e00_3c00 | (i << 3 | 4) << 16, // umov w, v.s[i]
                    crate::ir::Lane::F32 => 0x5e00_0400 | (i << 3 | 4) << 16, // dup s, v.s[i]
                    crate::ir::Lane::F64 => 0x5e00_0400 | (i << 4 | 8) << 16, // dup d, v.d[i]
                };
                self.a.word(word | s << 5 | d);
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
                for &(v, off, bytes) in stack {
                    let class = self.code.class(v);
                    let src = 16 + off as i64;
                    let (iop, fop) = if bytes == 4 {
                        (LdSt::LdrW, LdSt::LdrS)
                    } else {
                        (LdSt::LdrX, LdSt::LdrD)
                    };
                    match self.loc(v) {
                        Loc::Reg(r) if class == RegClass::Int => {
                            self.a.ldst_any(iop, r.hw, FP, src, X17)
                        }
                        Loc::Reg(r) => self.a.ldst_any(fop, r.hw, FP, src, X17),
                        Loc::Stack(s) => {
                            self.a.ldst_any(iop, X16, FP, src, X17);
                            self.a.ldst(LdSt::StrX, X16, SP, self.frame.slot(s));
                        }
                        Loc::None => {}
                    }
                }
            }
            MInst::Mov { size, dst, src } => {
                let (s, d) = (self.loc(*src), self.loc(*dst));
                match (size, s, d) {
                    (_, _, Loc::None) => {}
                    (Size::S64, _, _) => self.move_loc(s, d, RegClass::Int),
                    (Size::S32, Loc::Reg(s), Loc::Reg(d)) => self.a.mov(false, d.hw, s.hw),
                    (Size::S32, _, Loc::Reg(d)) => {
                        self.a.ldst(LdSt::LdrW, d.hw, SP, self.slot_of(s))
                    }
                    (Size::S32, Loc::Reg(s), _) => {
                        self.a.mov(false, X16, s.hw);
                        self.a.ldst(LdSt::StrX, X16, SP, self.slot_of(d));
                    }
                    (Size::S32, _, _) => {
                        self.a.ldst(LdSt::LdrW, X16, SP, self.slot_of(s));
                        self.a.ldst(LdSt::StrX, X16, SP, self.slot_of(d));
                    }
                }
            }
            MInst::MovImm { dst, imm } => match self.loc(*dst) {
                Loc::None => {}
                Loc::Reg(r) => self.a.mov_imm(r.hw, *imm),
                l => {
                    if *imm == 0 {
                        self.a.ldst(LdSt::StrX, ZR, SP, self.slot_of(l));
                    } else {
                        self.a.mov_imm(X16, *imm);
                        self.a.ldst(LdSt::StrX, X16, SP, self.slot_of(l));
                    }
                }
            },
            MInst::SymbolAddr { dst, id } => {
                let d = self.r(*dst);
                self.symbol_loads.push(Reloc {
                    offset: self.a.pos(),
                    func_id: *id,
                });
                self.a.word(0x9000_0010); // adrp x16, GOT page
                self.a.word(0xf940_0200 | d as u32); // ldr xd, [x16, #lo12]
            }
            MInst::FMov { dst, src } => {
                let (s, d) = (self.loc(*src), self.loc(*dst));
                self.move_loc(s, d, RegClass::Float);
            }
            MInst::FConst { double, dst, bits } => {
                let d = self.r(*dst);
                if *bits == 0 {
                    self.a.fzero(d);
                } else if let Some(imm8) = asm::fmov_imm8(*bits, *double) {
                    self.a.fmov_imm(*double, d, imm8);
                } else {
                    let l = self.constant(*bits);
                    self.a.ldr_lit(d, true, *double, l);
                }
            }
            MInst::Rrr {
                op,
                size,
                dst,
                a,
                b,
            } => {
                let (d, a, b) = (self.r(*dst), self.r(*a), self.r(*b));
                self.a.rrr(*op, size.w(), d, a, b);
            }
            MInst::AddImm {
                sub,
                size,
                dst,
                a,
                imm12,
                shift,
            } => {
                let (d, a) = (self.r(*dst), self.r(*a));
                self.a.add_imm(size.w(), *sub, d, a, *imm12 as u32, *shift);
            }
            MInst::LogImm {
                op,
                size,
                dst,
                a,
                enc,
            } => {
                let (d, a) = (self.r(*dst), self.r(*a));
                self.a.log_imm(*op, size.w(), d, a, *enc);
            }
            MInst::ShiftImm {
                op,
                size,
                dst,
                a,
                amt,
            } => {
                let (d, a, w, s) = (self.r(*dst), self.r(*a), size.w(), *amt as u32);
                match op {
                    ShiftOp::Lsl => self.a.lsl_imm(w, d, a, s),
                    ShiftOp::Lsr => self.a.lsr_imm(w, d, a, s),
                    ShiftOp::Asr => self.a.asr_imm(w, d, a, s),
                    ShiftOp::Ror => self.a.ror_imm(w, d, a, s),
                }
            }
            MInst::Neg { size, dst, src } => {
                let (d, s) = (self.r(*dst), self.r(*src));
                self.a.rrr(Rrr::Sub, size.w(), d, ZR, s);
            }
            MInst::Msub { size, dst, a, b, c } => {
                let (d, a, b, c) = (self.r(*dst), self.r(*a), self.r(*b), self.r(*c));
                self.a.msub(size.w(), d, a, b, c);
            }
            MInst::Madd { size, dst, a, b, c } => {
                let (d, a, b, c) = (self.r(*dst), self.r(*a), self.r(*b), self.r(*c));
                self.a.madd(size.w(), d, a, b, c);
            }
            MInst::Bitfield {
                size,
                dst,
                src,
                signed,
                immr,
                imms,
            } => {
                let (d, s) = (self.r(*dst), self.r(*src));
                self.a
                    .bfm(*signed, size.w(), d, s, *immr as u32, *imms as u32);
            }
            MInst::Bit { op, size, dst, src } => {
                let (d, s, w) = (self.r(*dst), self.r(*src), size.w());
                match op {
                    BitOp::Clz => self.a.clz(w, d, s),
                    BitOp::Ctz => {
                        self.a.rbit(w, d, s);
                        self.a.clz(w, d, d);
                    }
                    BitOp::Popcnt => {
                        // No scalar popcount: count bits per byte in a vector register and sum.
                        // I32 values are zero-extended, so the 64-bit move covers both widths.
                        let t = FSCRATCH[1].hw;
                        self.a.fcvt_int(FInt::FromGpr, true, true, t, s);
                        self.a.cnt8b(t, t);
                        self.a.addv8b(t, t);
                        self.a.fcvt_int(FInt::ToGpr, false, false, d, t);
                    }
                }
            }
            MInst::Sext {
                from,
                size,
                dst,
                src,
            } => {
                let (d, s) = (self.r(*dst), self.r(*src));
                self.a.sxt(size.w(), d, s, *from as u32);
            }
            MInst::Load { op, dst, addr } => {
                let d = self.r(*dst);
                self.amode_ldst(*op, d, addr);
            }
            MInst::Store { op, src, addr } => {
                let s = self.r(*src);
                self.amode_ldst(*op, s, addr);
            }
            MInst::Cmp { size, a, b } => {
                let ra = self.r(*a);
                match *b {
                    CmpRhs::Reg(b) => {
                        let rb = self.r(b);
                        self.a.rrr(Rrr::Subs, size.w(), ZR, ra, rb);
                    }
                    CmpRhs::Sxtw(b) => {
                        let rb = self.r(b);
                        self.a.cmp_sxtw(ra, rb);
                    }
                    CmpRhs::Imm { imm12, shift, neg } => {
                        self.a.cmp_imm(size.w(), neg, ra, imm12 as u32, shift)
                    }
                }
            }
            MInst::Tst { size, a, b } => {
                let a = self.r(*a);
                match *b {
                    TstRhs::Reg(b) => {
                        let b = self.r(b);
                        self.a.rrr(Rrr::Ands, size.w(), ZR, a, b);
                    }
                    TstRhs::Imm(enc) => self.a.log_imm(LogImm::Ands, size.w(), ZR, a, enc),
                }
            }
            MInst::CCmp {
                size,
                a,
                b,
                cc,
                nzcv,
            } => {
                let a = self.r(*a);
                match *b {
                    CCmpRhs::Reg(b) => {
                        let b = self.r(b);
                        self.a.ccmp(size.w(), a, b, *cc, *nzcv);
                    }
                    CCmpRhs::Imm(imm5) => self.a.ccmp_imm(size.w(), a, imm5, *cc, *nzcv),
                }
            }
            MInst::FCmp { double, a, b } => {
                let (a, b) = (self.r(*a), self.r(*b));
                self.a.fcmp(*double, a, b);
            }
            MInst::CSet { cc, dst } => {
                let d = self.r(*dst);
                self.a.cset(d, *cc);
            }
            MInst::CSel {
                size,
                op,
                cc,
                dst,
                t,
                f,
            } => {
                let (d, t, f) = (self.r(*dst), self.r(*t), self.r(*f));
                self.a.csel(size.w(), d, t, f, *cc, *op);
            }
            MInst::FCSel { cc, dst, t, f } => {
                let (d, t, f) = (self.r(*dst), self.r(*t), self.r(*f));
                self.a.fcsel(true, d, t, f, *cc);
            }
            MInst::FAlu {
                op,
                double,
                dst,
                a,
                b,
            } => {
                let (d, a, b) = (self.r(*dst), self.r(*a), self.r(*b));
                self.a.fop2(*op, *double, d, a, b);
            }
            MInst::FUn {
                op,
                double,
                dst,
                src,
            } => {
                let (d, s) = (self.r(*dst), self.r(*src));
                self.a.fop1(*op, *double, d, s);
            }
            MInst::FCvt {
                to_double,
                dst,
                src,
            } => {
                let (d, s) = (self.r(*dst), self.r(*src));
                self.a.fcvt(*to_double, d, s);
            }
            MInst::FToInt32Modulo { dst, src } => {
                let (dst, src) = (self.r(*dst), self.r(*src));
                self.a.word(0x1e7e0000 | (src as u32) << 5 | dst as u32);
            }
            MInst::IntToF {
                signed,
                src_size,
                double,
                dst,
                src,
            } => {
                let (d, s) = (self.r(*dst), self.r(*src));
                let op = if *signed { FInt::Scvtf } else { FInt::Ucvtf };
                self.a.fcvt_int(op, src_size.w(), *double, d, s);
            }
            MInst::FToInt {
                signed,
                dst_size,
                double,
                dst,
                src,
            } => {
                let (d, s) = (self.r(*dst), self.r(*src));
                let op = if *signed { FInt::Fcvtzs } else { FInt::Fcvtzu };
                self.a.fcvt_int(op, dst_size.w(), *double, d, s);
            }
            MInst::GprToFpr { size, dst, src } => {
                let (d, s) = (self.r(*dst), self.r(*src));
                self.a.fcvt_int(FInt::FromGpr, size.w(), size.w(), d, s);
            }
            MInst::FprToGpr { size, dst, src } => {
                let (d, s) = (self.r(*dst), self.r(*src));
                self.a.fcvt_int(FInt::ToGpr, size.w(), size.w(), d, s);
            }
            MInst::Call(c) => {
                let CallInfo {
                    target,
                    reg_args,
                    stack_args,
                    rets,
                    ..
                } = &**c;
                for &(v, off, bytes) in stack_args {
                    let off = off as i64;
                    let (iop, fop) = if bytes == 4 {
                        (LdSt::StrW, LdSt::StrS)
                    } else {
                        (LdSt::StrX, LdSt::StrD)
                    };
                    match (self.code.class(v), self.loc(v)) {
                        (RegClass::Int, Loc::Reg(r)) => self.a.ldst_any(iop, r.hw, SP, off, X17),
                        (RegClass::Float, Loc::Reg(r)) => self.a.ldst_any(fop, r.hw, SP, off, X17),
                        (_, l) => {
                            self.a.ldst(LdSt::LdrX, X16, SP, self.slot_of(l));
                            self.a.ldst_any(iop, X16, SP, off, X17);
                        }
                    }
                }
                let mut moves: Vec<Move> = reg_args
                    .iter()
                    .map(|&(v, p)| Move {
                        src: self.loc(v),
                        dst: Loc::Reg(p),
                        class: p.class,
                    })
                    .collect();
                let mut callee = X16;
                if let CallTarget::Reg(v) = target {
                    match self.loc(*v) {
                        Loc::Reg(r) if reg_args.iter().all(|&(_, p)| p != r) => callee = r.hw,
                        src => moves.push(Move { src, dst: Loc::Reg(PReg::int(X16)), class: RegClass::Int }),
                    }
                }
                self.parallel(moves);
                match target {
                    CallTarget::Func(id) if crate::atomics::signature(*id).is_some() => {
                        self.atomic32(*id);
                    }
                    CallTarget::Func(id) => {
                        // ldr x16, =addr (patched literal); blr x16
                        let l = self.func_label(*id);
                        self.direct_calls.push(Reloc {
                            offset: self.a.pos(),
                            func_id: *id,
                        });
                        self.a.ldr_lit(X16, false, true, l);
                        self.a.blr(X16);
                    }
                    CallTarget::Reg(_) => self.a.blr(callee),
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
                let to = self.ways.to[*target];
                if to != self.next {
                    self.a.b(self.blocks[to]);
                }
            }
            MInst::Jcc { cc, taken, not_taken } => {
                self.two_ways(*taken, *not_taken, |e, so, l| e.a.b_cond(if so { *cc } else { cc.invert() }, l));
            }
            MInst::Cbz { size, nz, reg, taken, not_taken } => {
                let r = self.r(*reg);
                self.two_ways(*taken, *not_taken, |e, so, l| e.a.cbz(so == *nz, size.w(), r, l));
            }
            MInst::TestBit { reg, bit, nz, taken, not_taken } => {
                let r = self.r(*reg);
                self.two_ways(*taken, *not_taken, |e, so, l| {
                    if e.far {
                        let mask = asm::logical_imm(1 << *bit, true).expect("one bit");
                        e.a.log_imm(LogImm::Ands, true, ZR, r, mask);
                        e.a.b_cond(if so == *nz { Cond::Ne } else { Cond::Eq }, l);
                    } else {
                        e.short = true;
                        e.a.tbz(so == *nz, *bit, r, l);
                    }
                });
            }
            MInst::BrTable {
                index,
                targets,
                default,
            } => {
                // The index may be in x16 (a reload), so the table address goes in x17.
                let i = self.r(*index);
                let n = targets.len() as u64;
                if n < 4096 {
                    self.a.cmp_imm(false, false, i, n as u32, false);
                } else {
                    self.a.mov_imm(X17, n);
                    self.a.rrr(Rrr::Subs, false, ZR, i, X17);
                }
                let (dl, _) = self.way(*default);
                self.a.b_cond(Cond::Hs, dl);
                let table = self.a.new_label();
                // adr x17, table; ldrsw x16, [x17, xi, lsl #2]; add x17, x17, x16; br x17
                self.a.adr(X17, table);
                self.a.ldst_reg(LdSt::LdrSw, X16, X17, i, true, false);
                self.a.rrr(Rrr::Add, true, X17, X17, X16);
                self.a.br(X17);
                let targets = targets.iter().map(|&t| self.way(t).0).collect();
                self.tables.push((table, targets));
            }
            MInst::TrapIf { cc, code } => {
                let l = self.trap_label(*code);
                self.a.b_cond(*cc, l);
            }
            MInst::TrapNz { reg, code } => {
                let r = self.r(*reg);
                let l = self.trap_label(*code);
                self.a.cbz(true, false, r, l);
            }
            MInst::Trap { code } => {
                let l = self.trap_label(*code);
                self.a.b(l);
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
        self.finish_inst();
        Ok(())
    }
}
