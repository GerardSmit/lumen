//! Writes the instructions of one function, with the registers the allocator chose.
use super::assign::Loc;
use super::live::Live;
use super::rewrite::{regs_mut, Work};
use super::{Handled, Placed, Target};
use crate::bytecode::{self as bc, Lang};
use crate::ir::infer::Types;
use crate::ir::{Const, FuncId, Function, Number, Op, Operand, Reg, Results, Rules, Type};
use std::collections::{BTreeMap, BTreeSet};
use std::ops::{Deref, DerefMut};

/// Register `r` of an operation that runs raised by `by`, as a register of the frame.
fn high(by: u32, r: usize) -> Result<u16, String> {
    u16::try_from(by as usize + r).map_err(|_| "a raised operation needs more registers than a frame has".to_string())
}

/// A branch whose target is not known until the whole function is written.
pub(super) enum Pending {
    /// `near`: the instruction cannot be replaced by a far jump.
    Label { label: bc::Label, to: usize, near: bool },
    Word { pc: usize, to: usize, how: fn(u32, usize, usize) -> u32 },
}

pub(super) enum Emit {
    /// A branch does not reach its target. The function is written again with far jumps.
    TooFar,
    Error(String),
}

impl From<String> for Emit {
    fn from(why: String) -> Self { Emit::Error(why) }
}
impl From<&str> for Emit {
    fn from(why: &str) -> Self { Emit::Error(why.to_string()) }
}
impl From<bc::VerifyError> for Emit {
    fn from(why: bc::VerifyError) -> Self { Emit::Error(why.to_string()) }
}

/// The bytecode being written, and what a language needs to write the operations it owns.
pub struct Out<'a, L: Lang> {
    pub(super) b: bc::Builder<L>,
    pub(super) target: &'a dyn Target<L>,
    pub(super) w: &'a Work,
    pub(super) live: &'a Live,
    pub(super) loc: &'a [Loc],
    pub(super) types: &'a Types,
    pub(super) protos: super::Protos<'a, L>,
    pub(super) function: &'a Function,
    pub(super) places: Vec<Option<usize>>,
    pub(super) pending: Vec<Pending>,
    /// The rules of the function being written.
    pub(super) rules: Rules,
    pub(super) far: bool,
    /// How far register 0 is raised for calls and constructions, which then take no window.
    pub(super) raise: Option<u32>,
    /// The first register for values that are moved in and out of wide registers.
    pub(super) scratch: usize,
    /// How many of them the instruction in progress holds.
    pub(super) held: usize,
    /// Operands that the instruction in progress replaced, see [`Out::changes`].
    pub(super) changed: Vec<u8>,
    pub(super) consts: BTreeMap<Vec<u8>, u32>,
    pub(super) children: BTreeMap<FuncId, u32>,
    pub(super) open: Option<u8>,
    pub(super) open_out: Option<u8>,
    pub(super) at: usize,
    pub(super) last_term: bool,
    pub(super) targets: Vec<bool>,
    /// The registers that a `Release` empties, in a language that [releases](super::Target::releases) values.
    pub(super) released: BTreeSet<Reg>,
    pub(super) handled: Vec<(usize, usize, bool)>,
    pub(super) mains: Vec<usize>,
    /// What numbers of an unknown kind usually are.
    pub(super) usual: Number,
}

impl<L: Lang> Deref for Out<'_, L> {
    type Target = bc::Builder<L>;
    fn deref(&self) -> &bc::Builder<L> { &self.b }
}
impl<L: Lang> DerefMut for Out<'_, L> {
    fn deref_mut(&mut self) -> &mut bc::Builder<L> { &mut self.b }
}

impl<L: Lang> Out<'_, L> {
    /// Where the code of an instruction starts, when it has been written. Branch targets of the
    /// operation being written are indexes of the instructions of the function it belongs to.
    pub fn place(&self, at: usize) -> Option<usize> { self.places.get(at).copied().flatten() }

    /// The word at `pc` branches to instruction `at`. Once that has a place, the word becomes
    /// `how(word, pc, place)`.
    pub fn refer(&mut self, pc: usize, at: usize, how: fn(u32, usize, usize) -> u32) { self.pending.push(Pending::Word { pc, to: at, how }); }

    /// The rules that the operation being written follows when they are others than those of its function.
    pub fn own_rules(&self) -> Option<Rules> { self.w.f.code[self.at].rules }

    /// The rules that the operation being written follows.
    pub fn rules(&self) -> Rules { self.w.f.code[self.at].rules.unwrap_or(self.rules) }

    /// Whether a value that is read after the operation being written lives in the bytecode
    /// register `place`. A language that releases values deterministically takes the others.
    pub fn kept(&self, place: u8) -> bool {
        self.live.out(self.at).iter().any(|r| self.loc.get(r) == Some(&Loc::Reg(place)))
    }

    /// The bytecode registers of the values that are read after the operation being written.
    pub fn kept_places(&self) -> [u64; 4] {
        let mut all = [0; 4];
        for r in self.live.out(self.at).iter() {
            if let Some(&Loc::Reg(place)) = self.loc.get(r) {
                all[usize::from(place >> 6)] |= 1 << (place & 63);
            }
        }
        all
    }

    /// The register where the open values that the operation takes start.
    pub fn open(&self) -> Option<u8> { self.open }
    /// The register where the open values that the operation leaves start.
    pub fn open_out(&self) -> Option<u8> { self.open_out }
    /// The instruction of the module's function that the operation comes from.
    pub fn origin(&self) -> usize { self.w.origin[self.at] }

    /// How many words behind the instruction that is [`Out::origin`] itself the next word is.
    pub fn behind(&self) -> usize {
        let w = self.w;
        let main = (0..=self.at).rev().take_while(|&j| w.origin[j] == w.origin[self.at]).find(|&j| !w.helper[j]);
        main.map_or(0, |j| self.b.pc() - self.mains[j])
    }

    /// The operation in progress with the registers of the function, before they were placed. Its
    /// registers are those [`Out::known`] takes.
    pub fn unplaced(&self) -> &Op { &self.w.f.code[self.at].op }

    /// Whether register `r` of [`Out::unplaced`] holds the result of a call that comes right before,
    /// with only copies of that result in between, and nothing reads the result after the operation.
    /// The operation itself writes `into`.
    pub fn fresh_result(&self, mut r: Reg, into: Reg) -> bool {
        for before in self.w.f.code[..self.at].iter().rev() {
            if r != into && self.live.out(self.at).iter().any(|kept| kept == r) {
                return false;
            }
            match &before.op {
                Op::Copy { dst, src } if *dst == r => r = *src,
                Op::Call { results: Results::To { first, count: 1 }, .. } => return *first == r,
                _ => return false,
            }
        }
        false
    }

    /// Whether the iterator of the operation being written has a register for its position behind it
    /// (see [`Target::steps`]).
    pub fn paired(&self) -> bool { self.w.paired(self.unplaced()).is_some() }

    /// The constant that register `r` of [`Out::unplaced`] holds, when an instruction earlier in the
    /// same block loads it and nothing changes it since.
    pub fn known(&self, r: Reg) -> Option<&Const> {
        let code = &self.w.f.code;
        for k in (0..self.at).rev() {
            let mut wrote = false;
            code[k].op.visit(&mut |reg, write| wrote |= write && reg == r);
            if wrote {
                return match &code[k].op { Op::Const { value, .. } => Some(value), _ => None };
            }
            if self.targets[k] { return None; }
        }
        None
    }

    /// What is known of a register before the instruction in progress.
    pub(super) fn type_of(&self, r: Reg) -> Type {
        self.w.source(r, self.origin()).map_or(Type::Any, |source| self.types.get(self.origin(), source))
    }

    /// The index of a constant in the pool of the function. Equal constants share one.
    pub fn constant(&mut self, c: &Const) -> Result<u32, String> {
        let key = const_key(c);
        if let Some(&k) = key.as_ref().and_then(|key| self.consts.get(key)) { return Ok(k); }
        let value = self.target.constant(c)?;
        let k = self.b.konst(value);
        if let Some(key) = key { self.consts.insert(key, k); }
        Ok(k)
    }

    /// The index of the first of constants that follow each other in the pool. Equal runs share them.
    pub fn constants(&mut self, run: &[Const]) -> Result<u32, String> {
        let key = run.iter().map(const_key).try_fold(vec![b'['], |mut all: Vec<u8>, key| {
            let key = key?;
            all.extend((key.len() as u32).to_le_bytes());
            all.extend(key);
            Some(all)
        });
        if let Some(&k) = key.as_ref().and_then(|key| self.consts.get(key)) { return Ok(k); }
        let values = run.iter().map(|c| self.target.constant(c)).collect::<Result<Vec<_>, _>>()?;
        let mut first = None;
        for value in values {
            let k = self.b.konst(value);
            first.get_or_insert(k);
        }
        let first = first.ok_or("an empty run of constants")?;
        if let Some(key) = key { self.consts.insert(key, first); }
        Ok(first)
    }

    /// The instruction being written also replaces the value of operand `r`, which the operation only
    /// reads: the same object in another form.
    pub fn changes(&mut self, r: u8) { self.changed.push(r); }

    /// A register that holds nothing the instruction in progress needs. The ones an operation asks for
    /// are consecutive, and there are four.
    pub fn temp(&mut self) -> Result<u8, String> {
        // Open values have no known end.
        let first = if self.open.is_some() { self.scratch.max(256 - super::TEMPS) } else { self.scratch };
        let r = u8::try_from(first + self.held).map_err(|_| "no register left for a temporary value".to_string())?;
        self.held += 1;
        self.b.reserve_wide(usize::from(r) + 1);
        Ok(r)
    }

    /// The register that `o` is in, which is a temporary one for a constant.
    pub fn operand(&mut self, o: &Operand) -> Result<u8, String> {
        match o {
            Operand::Reg(r) => u8::try_from(*r).map_err(|_| format!("register {r} does not fit an operand")),
            Operand::Const(c) => {
                let t = self.temp()?;
                self.load_const(t, c)?;
                Ok(t)
            }
        }
    }

    fn wide_move(&mut self, op: bc::Op, narrow: u8, wide: u16) {
        self.b.abc(op, narrow, 0, 0);
        self.b.aux(u32::from(wide));
    }

    /// `dst = src` for any places.
    fn copy_reg(&mut self, dst: Reg, src: Reg) -> Result<(), String> {
        let loc = self.loc;
        match (loc[dst], loc[src]) {
            (Loc::Reg(d), Loc::Reg(s)) => if d != s { self.b.abc(bc::Op::Move, d, s, 0); },
            (Loc::Reg(d), Loc::Wide(s)) => self.wide_move(bc::Op::MoveFrom, d, s),
            (Loc::Wide(d), Loc::Reg(s)) => self.wide_move(bc::Op::MoveTo, s, d),
            (Loc::Wide(d), Loc::Wide(s)) => {
                let t = self.temp()?;
                self.wide_move(bc::Op::MoveFrom, t, s);
                self.wide_move(bc::Op::MoveTo, t, d);
            }
            _ => return Err("a copy of a register that nothing uses".into()),
        }
        Ok(())
    }

    /// Set registers to NIL, those in consecutive places with one instruction.
    pub(super) fn clear_regs(&mut self, first: Reg, count: usize) -> Result<(), String> {
        let loc = self.loc;
        let mut run: Option<(u8, usize)> = None;
        let flush = |s: &mut Self, run: &mut Option<(u8, usize)>| {
            if let Some((a, len)) = run.take() {
                let mut done = 0;
                while done < len {
                    let n = (len - done).min(256);
                    s.b.abc(bc::Op::LoadNil, a + done as u8, (n - 1) as u8, 0);
                    done += n;
                }
            }
        };
        for v in first..first + count {
            match loc[v] {
                Loc::Reg(c) => {
                    let extends = run.is_some_and(|(a, len)| usize::from(a) + len == usize::from(c));
                    match run.as_mut() {
                        Some(r) if extends => r.1 += 1,
                        _ => {
                            flush(self, &mut run);
                            run = Some((c, 1));
                        }
                    }
                }
                Loc::Wide(wd) => {
                    flush(self, &mut run);
                    let t = self.temp()?;
                    self.b.abc(bc::Op::LoadNil, t, 0, 0);
                    self.wide_move(bc::Op::MoveTo, t, wd);
                }
                Loc::Unused => {}
            }
        }
        flush(self, &mut run);
        Ok(())
    }

    /// The operation with every register replaced by its place, and the wide registers it uses:
    /// `(register, wide place, read, written)`. Those take narrow ones while the operation runs.
    fn narrow(&mut self, op: &Op) -> Result<(Op, Vec<(Reg, u16, bool, bool)>), String> {
        let loc = self.loc;
        let mut wide: Vec<(Reg, u16, bool, bool)> = vec![];
        op.visit(&mut |r, written| {
            if let Loc::Wide(place) = loc[r] {
                match wide.iter_mut().find(|s| s.0 == r) {
                    Some(s) => { s.2 |= !written; s.3 |= written; }
                    None => wide.push((r, place, !written, written)),
                }
            }
        });
        if self.scratch + wide.len() > 256 { return Err("too many wide registers in one operation".into()); }
        self.held = wide.len();
        let mut m = op.clone();
        let (scratch, mut unused) = (self.scratch, None);
        regs_mut(&mut m, &mut |r| {
            *r = match loc[*r] {
                Loc::Reg(c) => usize::from(c),
                Loc::Wide(_) => scratch + wide.iter().position(|s| s.0 == *r).unwrap_or(0),
                Loc::Unused => { unused = Some(*r); 0 }
            };
        });
        if let Some(r) = unused { return Err(format!("register {r} is used but was given no place")); }
        Ok((m, wide))
    }

    /// Write a branch to instruction `to`.
    pub(super) fn branch_to(&mut self, op: bc::Op, a: u8, cmp: Option<(u8, bool)>, to: usize) -> Result<(), Emit> {
        let write = |s: &mut Self| match cmp {
            Some((b, negate)) => s.b.cmp_jump(op, a, b, negate),
            None => s.b.jump(op, a),
        };
        if !self.far {
            let label = write(self);
            self.pending.push(Pending::Label { label, to, near: false });
            return Ok(());
        }
        let near = write(self);
        let skip = self.b.jump(bc::Op::Jump, 0);
        self.b.here(near)?;
        let far = self.b.jump_far();
        self.b.here(skip)?;
        self.pending.push(Pending::Label { label: far, to, near: false });
        Ok(())
    }

    pub(super) fn goto(&mut self, from: usize, to: usize) -> Result<(), Emit> {
        if to == from + 1 { return Ok(()); }
        let label = match (self.far, to <= from) {
            (true, false) => self.b.jump_far(),
            // A loop turns with a `JumpBack`, here to the jump that goes the rest of the way.
            (true, true) => {
                let skip = self.b.jump(bc::Op::Jump, 0);
                let (head, far) = (self.b.pc(), self.b.jump_far());
                self.b.here(skip)?;
                self.b.jump_to(bc::Op::JumpBack, 0, None, head)?;
                far
            }
            (false, true) => self.b.jump(bc::Op::JumpBack, 0),
            (false, false) => self.b.jump(bc::Op::Jump, 0),
        };
        self.pending.push(Pending::Label { label, to, near: false });
        self.last_term = true;
        Ok(())
    }

    /// `Compare` followed by a `Branch` on its result, which nothing reads afterwards.
    fn fusion(&self, i: usize) -> Option<Op> {
        let code = &self.w.f.code;
        let Op::Compare { dst, op, lhs, rhs } = &code[i].op else { return None };
        let Op::Branch { test, when, to } = code.get(i + 1)?.op else { return None };
        let fits = super::ops::compare(*op).is_some() && self.target.compares(*op);
        (fits && test == *dst && !self.targets[i + 1] && !self.live.out(i + 1).has(*dst))
            .then_some(Op::BranchCompare { op: *op, lhs: *lhs, rhs: *rhs, when, to })
    }

    fn instruction(&mut self, i: usize, op: &Op) -> Result<(), Emit> {
        self.last_term = false;
        let place = |r: Option<&Reg>| r.map(|&r| self.narrow_reg(r)).transpose().map_err(|why| format!("{op:?}: {why}"));
        (self.open, self.open_out) = (place(self.w.anchors.get(&i))?, place(self.w.outs.get(&i))?);
        match op {
            Op::Copy { dst, src } => {
                self.held = 0;
                self.mains[i] = self.b.pc();
                self.copy_reg(*dst, *src)?;
                let ends = || self.released.contains(dst) || self.w.f.locals.iter().any(|l| l.reg == *dst && l.from <= i + 1 && i < l.to);
                if self.target.releases() && ends() && !matches!(self.types.get(i, *src), Type::Bool | Type::Int | Type::Int32 | Type::Num) {
                    if let (Loc::Reg(d), Loc::Reg(s)) = (self.loc[*dst], self.loc[*src]) {
                        if d != s && !self.kept(s) { self.b.abc(bc::Op::LoadNil, s, 0, 0); }
                    }
                }
                return Ok(());
            }
            Op::Clear { first, count } => {
                self.held = 0;
                self.mains[i] = self.b.pc();
                return Ok(self.clear_regs(*first, *count)?);
            }
            Op::Line { line, .. } => {
                self.b.line(*line);
                return Ok(());
            }
            _ => {}
        }
        let (m, wide) = self.narrow(op)?;
        for (n, &(_, place, read, _)) in wide.iter().enumerate() {
            if read { self.wide_move(bc::Op::MoveFrom, (self.scratch + n) as u8, place); }
        }
        let raised = self.raise.filter(|_| matches!(op, Op::Call { .. } | Op::Construct { .. }));
        if let Some(by) = raised {
            // The operation finds what it reads where its registers are once raised.
            let mut reads = BTreeSet::new();
            m.visit(&mut |r, write| { if !write { reads.insert(r); } });
            for r in reads { self.wide_move(bc::Op::MoveTo, r as u8, high(by, r)?); }
            self.b.abc(bc::Op::Raise, 0, 0, 0);
            self.b.aux(by);
        }
        self.mains[i] = self.b.pc();
        let (target, function) = (self.target, self.function);
        if target.takes(function, &m) || !self.core(i, op, &m)? {
            if !target.operation(function, &m, self)? {
                return Err(Emit::Error(format!("no instruction for {m:?}")));
            }
            // The verifier sizes the frame from shared instructions only.
            let mut top = 0;
            m.visit(&mut |r, _| top = top.max(r + 1));
            self.b.reserve_wide(top + usize::from(self.paired()));
            self.last_term = false;
        }
        if let Some(by) = raised {
            self.b.abc(bc::Op::Lower, 0, 0, 0);
            self.b.aux(by);
            let mut writes: BTreeSet<usize> = self.changed.iter().map(|&r| usize::from(r)).collect();
            m.visit(&mut |r, write| { if write { writes.insert(r); } });
            for r in writes { self.wide_move(bc::Op::MoveFrom, r as u8, high(by, r)?); }
        }
        for (n, &(_, place, _, written)) in wide.iter().enumerate() {
            let narrow = (self.scratch + n) as u8;
            if written || self.changed.contains(&narrow) { self.wide_move(bc::Op::MoveTo, narrow, place); }
        }
        self.changed.clear();
        Ok(())
    }

    fn narrow_reg(&self, r: Reg) -> Result<u8, String> {
        match self.loc[r] {
            Loc::Reg(c) => Ok(c),
            _ => Err(format!("register {r} needs a narrow place and has none")),
        }
    }

    fn patch_all(&mut self) -> Result<(), Emit> {
        for p in std::mem::take(&mut self.pending) {
            match p {
                Pending::Label { label, to, near } => {
                    let pc = self.places[to].ok_or("a branch to code that was not written")?;
                    if let Err(why) = self.b.patch(label, pc) {
                        return Err(if self.far || near { Emit::Error(why.to_string()) } else { Emit::TooFar });
                    }
                }
                Pending::Word { pc, to, how } => {
                    let place = self.places[to].ok_or("a branch to code that was not written")?;
                    let word = self.b.word_at(pc);
                    self.b.set_word(pc, how(word, pc, place));
                }
            }
        }
        Ok(())
    }

    /// Write every instruction. The builder, where the code of each instruction starts, and what
    /// languages store with the function.
    pub(super) fn run(mut self, params: usize) -> Result<Written<L>, Emit> {
        let n = self.w.f.code.len();
        let entry: Vec<Reg> = self.live.entering(0).iter().filter(|&v| v >= params).collect();
        for v in entry {
            self.held = 0;
            self.clear_regs(v, 1)?;
        }
        let mut skip = false;
        for i in 0..n {
            self.at = i;
            self.places[i] = Some(self.b.pc());
            self.mains[i] = self.b.pc();
            if std::mem::take(&mut skip) { continue; }
            let inst = &self.w.f.code[i];
            if inst.at.line != 0 { self.b.line(inst.at.line); }
            let op = match self.fusion(i) {
                Some(fused) => {
                    skip = true;
                    fused
                }
                None => inst.op.clone(),
            };
            self.instruction(i, &op).map_err(|e| match e {
                Emit::Error(why) => Emit::Error(format!("line {}, at {}: {why}", self.w.f.code[i].at.line, self.w.origin[i])),
                other => other,
            })?;
        }
        self.places[n] = Some(self.b.pc());
        if !self.last_term { self.b.abc(bc::Op::Return, 0, 1, 0); }
        self.patch_all()?;
        let end = self.b.pc();
        let places: Vec<usize> = self.places.iter().map(|p| p.unwrap_or(end)).collect();
        let w = self.w;
        let count = self.function.code.len();
        let mut start = vec![usize::MAX; count + 1];
        let mut main = vec![usize::MAX; count + 1];
        for (j, &o) in w.origin.iter().enumerate() {
            if start[o] == usize::MAX { start[o] = places[j]; }
            if !w.helper[j] { main[o] = self.mains[j]; }
        }
        start[count] = end;
        main[count] = end;
        for o in (0..count).rev() {
            if start[o] == usize::MAX { start[o] = start[o + 1]; }
            if main[o] == usize::MAX { main[o] = start[o]; }
        }
        let loc = self.loc;
        let mut places_of: Vec<BTreeSet<u16>> = vec![BTreeSet::new(); self.function.regs];
        for (r, &source) in w.sources.iter().enumerate().chain(w.earlier.iter().map(|(&r, (_, source))| (r, source))) {
            let Some(places) = places_of.get_mut(source) else { continue };
            match loc.get(r) {
                Some(Loc::Reg(c)) => places.insert(u16::from(*c)),
                Some(Loc::Wide(wd)) => places.insert(*wd),
                _ => continue,
            };
        }
        let registers = places_of.iter().map(|p| p.first().copied().filter(|_| p.len() == 1)).collect();
        let handlers = self.handled.iter().map(|&(enter, at, cleanup)| Handled { enter, at: places[at], cleanup }).collect();
        let frame_handler = match w.f.frame_handler {
            Some(h) => Some((places[h.at], self.narrow_reg(h.value)?)),
            None => None,
        };
        let placed = Placed { start, main, end, frame_handler, handlers, registers };
        Ok(Written { b: self.b, placed, places })
    }
}

/// A function written as bytecode, before its debug data and language data.
pub(super) struct Written<L: Lang> {
    pub b: bc::Builder<L>,
    pub placed: Placed,
    /// Where each instruction of the work list starts.
    pub places: Vec<usize>,
}

/// A key that equal simple constants share, or none for those that are not shared.
fn const_key(c: &Const) -> Option<Vec<u8>> {
    fn key(tag: u8, bytes: &[u8]) -> Vec<u8> {
        let mut v = vec![tag];
        v.extend_from_slice(bytes);
        v
    }
    Some(match c {
        Const::Nil => key(0, &[]),
        Const::Null => key(1, &[]),
        Const::Hole => key(2, &[]),
        Const::Bool(b) => key(3, &[u8::from(*b)]),
        Const::Int(i) => key(4, &i.to_le_bytes()),
        Const::Num(f) => key(5, &f.to_bits().to_le_bytes()),
        Const::Int32(i) => key(6, &i.to_le_bytes()),
        Const::Float32(f) => key(7, &f.to_bits().to_le_bytes()),
        Const::Text(t) => key(8, t),
        Const::Bytes(t) => key(9, t),
        Const::Symbol(t) => key(11, t),
        Const::Big { negative, magnitude } => {
            let mut v = key(10, &[u8::from(*negative)]);
            v.extend_from_slice(magnitude);
            v
        }
        Const::Value(value) => {
            let mut v = key(12, value.prototype.as_bytes());
            for (name, field) in &value.fields {
                let field = const_key(field)?;
                for part in [name.as_bytes(), &field] {
                    v.extend_from_slice(&(part.len() as u32).to_le_bytes());
                    v.extend_from_slice(part);
                }
            }
            v
        }
        _ => return None,
    })
}
