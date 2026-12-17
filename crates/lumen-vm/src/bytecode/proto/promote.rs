//! Scalar replacement of flat, private frame allocations after leaf inlining.
//!
//! The VM already knows which operands denote registers and which memory accesses
//! transfer a full numeric payload. Keep an allocation in registers only if every
//! use of every alias is accounted for. The interpreter, OSR, deoptimization and
//! both native backends then see the same ordinary register bytecode.

use super::super::{MemWidth, MemoryBase, MemoryOp};
use super::operands::{has, load_const, operands, rename, step_back};
use super::{decode, fold, insn, Builder, Insn, Lang, Op, Operand, Storage};

/// One full-width numeric payload, with a matching zero in the constant pool.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct FrameField {
    pub tag: u8,
    pub width: MemWidth,
    pub zero: u32,
}

/// A separate, densely laid out, reference-free allocation in a frame.
pub struct FrameSlot {
    pub offset: u32,
    pub fields: Vec<FrameField>,
}

/// Language-specific parts of scalar replacement. Frame operations themselves
/// are described by [`Lang::storage`] and [`Lang::jit_memory`].
pub trait FrameLayout: Lang {
    /// Exact numeric result tag given the known tags of B and C. An
    /// unknown input must not be used to assume a particular result type.
    fn scalar_tag(i: &Insn, constant: Option<&Self::Value>, inputs: [Option<u8>; 2]) -> Option<u8>;

    /// Transfer one field at a whole-value copy boundary. A store writes B
    /// to the field at A + offset. A load reads B + offset into A.
    fn frame_field(field: FrameField, offset: u32, a: u8, b: u8, store: bool) -> Option<Insn>;

    /// A pure, non-throwing reinterpretation of a full numeric field.
    /// The input and output already have identical widths. Return None if
    /// registers cannot preserve every bit for this pair of language tags.
    fn frame_bitcast(_from: u8, _to: u8, _dst: u8, _src: u8) -> Option<Insn> {
        None
    }
}

fn transfer<L: FrameLayout>(from: u8, to: u8, dst: u8, src: u8) -> Option<Insn> {
    if from != to {
        return L::frame_bitcast(from, to, dst, src);
    }
    Some(Insn {
        word: insn::abc(Op::Move as u8, dst, src, 0),
        aux: 0,
        aux2: 0,
        len: 1,
    })
}

impl FrameSlot {
    fn field(&self, base: MemoryBase, at: i32, width: MemWidth) -> Option<usize> {
        if base.header.is_some() {
            return None;
        }
        let address = base.offset.checked_add(at)?;
        let mut offset = 0;
        for (n, field) in self.fields.iter().enumerate() {
            if offset == address && field.width == width {
                return Some(n);
            }
            offset += size(field.width)?;
        }
        None
    }

    fn bytes(&self) -> Option<i32> {
        self.fields
            .iter()
            .try_fold(0, |n, f| Some(n + size(f.width)?))
    }
}

fn size(width: MemWidth) -> Option<i32> {
    match width {
        MemWidth::Word => Some(4),
        MemWidth::Wide => Some(8),
        _ => None,
    }
}

#[derive(Default, Clone, Copy)]
struct Reg {
    slot: Option<usize>,
    offset: i32,
    defined: bool,
    plain: bool,
}

#[derive(Default, Clone, Copy)]
struct State {
    seen: bool,
    escaped: bool,
    local: bool,
    first: Option<u8>,
}

#[derive(Clone, Copy)]
enum Change {
    Keep,
    Frame,
    Address(usize),
    Alias(usize),
    Load(usize, usize, u8),
    Store(usize, usize, u8),
    Copy(usize, Option<usize>),
}

struct Item {
    pc: usize,
    i: Insn,
    change: Change,
    /// Proven tag of the store source on every path reaching this instruction.
    source: Option<u8>,
    /// An elided overwrite must still release an old managed value.
    drop_old: bool,
}

fn constant<'a, L: Lang>(b: &'a Builder<L>, i: &Insn) -> Option<&'a L::Value> {
    match i.op() {
        Some(Op::LoadK) => b.consts.get(i.du()),
        Some(Op::LoadKX) => b.consts.get(i.aux as usize),
        _ => None,
    }
}

/// Keep only facts common to every predecessor. An unknown input is
/// final, even if a later iteration observes a concrete type again.
fn intersect(tags: &mut [Option<u8>], incoming: &[Option<u8>]) -> bool {
    let mut changed = false;
    for (tag, other) in tags.iter_mut().zip(incoming) {
        if tag.is_some() && tag != other {
            *tag = None;
            changed = true;
        }
    }
    changed
}

/// Prove the source type of each store before removing its conversion to
/// memory. Track permanent registers through joins. Scratch registers are
/// always local to a block, as in the separate address escape analysis.
fn store_sources<L: FrameLayout>(
    b: &Builder<L>,
    items: &mut [Item],
    entry: &[bool],
    temps: usize,
    params: &[Option<u8>],
) -> Option<()> {
    // Only branch targets need saved inputs. Fallthrough remains in regs.
    let mut incoming: Vec<Option<Box<[Option<u8>]>>> = vec![None; entry.len()];
    let nargs = temps.min(params.len());
    // Forward jumps settle in one sweep. Bound work on deeply nested or
    // irreducible loops, declining the rewrite if any proof is unfinished.
    for _ in 0..16 {
        let mut regs = [None; 256];
        regs[..nargs].copy_from_slice(&params[..nargs]);
        let mut live = true;
        let mut repeat = false;
        for item in &mut *items {
            if entry[item.pc] {
                if let Some(tags) = &incoming[item.pc] {
                    if live {
                        intersect(&mut regs[..temps], tags);
                    } else {
                        regs[..temps].copy_from_slice(tags);
                    }
                    live = true;
                }
                regs[temps..].fill(None);
            }
            if !live {
                continue;
            }
            let i = &item.i;
            item.source = regs[i.b()];
            if i.op() == Some(Op::Call) {
                regs[i.a()..].fill(None);
                continue;
            }
            let (ops, _) = operands::<L>(i)?;
            // Read all operands before killing any input aliased by A.
            let result = if ops[0] != Operand::Write {
                None
            } else if i.op() == Some(Op::Move) {
                item.source
            } else if let Some(MemoryOp::Load { tag, .. }) = i.is_ext().then(|| L::jit_memory(i)).flatten() {
                Some(tag)
            } else {
                L::scalar_tag(i, constant(b, i), [item.source, regs[i.c()]])
            };
            for (op, r) in ops.into_iter().zip([i.a(), i.b(), i.c()]) {
                match op {
                    Operand::Write => regs[r] = if r == i.a() { result } else { None },
                    Operand::Writes(n) => regs.get_mut(r..r + n as usize)?.fill(None),
                    _ => {}
                }
            }
            if let Some(target) = i.target(item.pc) {
                let changed = match &mut incoming[target] {
                    Some(tags) => intersect(tags, &regs[..temps]),
                    edge @ None => {
                        *edge = Some(regs[..temps].into());
                        true
                    }
                };
                repeat |= changed && target <= item.pc;
            }
            live = super::operands::falls_through(i);
        }
        if !repeat {
            return Some(());
        }
    }
    None
}

struct Plan<'a> {
    slots: &'a [FrameSlot],
    states: Vec<State>,
    regs: [Reg; 256],
    temps: usize,
    high: usize,
    keep_frame: bool,
}

impl Plan<'_> {
    fn escape(&mut self, reg: usize) {
        if let Some(s) = self.regs[reg].slot {
            self.states[s].escaped = true;
        }
    }

    // A transfer must cover exactly one field or a whole compatible
    // layout. Reject implicit narrowing and any unsupported bitcast here
    // so unrelated slots can still be promoted.
    fn access<L: FrameLayout>(&self, i: &Insn, mem: Option<MemoryOp>, source: Option<u8>) -> Option<Change> {
        let reg = |r: u8| self.regs[r as usize];
        match mem? {
            MemoryOp::Load {
                base,
                dst,
                tag,
                width,
            } if base.reg as usize == i.b() && dst as usize == i.a() => {
                let s = reg(base.reg).slot?;
                let n = self.slots[s].field(base, reg(base.reg).offset, width)?;
                transfer::<L>(self.slots[s].fields[n].tag, tag, 0, 0)?;
                Some(Change::Load(s, n, tag))
            }
            MemoryOp::Store {
                base,
                src,
                tag,
                width,
            } if base.reg as usize == i.a()
                && src as usize == i.b()
                && source == Some(tag) =>
            {
                let s = reg(base.reg).slot?;
                let n = self.slots[s].field(base, reg(base.reg).offset, width)?;
                transfer::<L>(tag, self.slots[s].fields[n].tag, 0, 0)?;
                Some(Change::Store(s, n, tag))
            }
            MemoryOp::Copy { dst, src, bytes }
                if dst.reg as usize == i.a() && dst.offset == 0 && dst.header.is_none() =>
            {
                let d = reg(dst.reg).slot?;
                if reg(dst.reg).offset != 0 || self.slots[d].bytes()? != i32::from(bytes) {
                    return None;
                }
                let s = if let Some(src) = src {
                    if src.reg as usize != i.b() || src.offset != 0 || src.header.is_some() {
                        return None;
                    }
                    let s = reg(src.reg).slot?;
                    let (from, to) = (&self.slots[s].fields, &self.slots[d].fields);
                    if reg(src.reg).offset != 0 || from.len() != to.len() {
                        return None;
                    }
                    for (a, b) in from.iter().zip(to) {
                        if a.width != b.width {
                            return None;
                        }
                        transfer::<L>(a.tag, b.tag, 0, 0)?;
                    }
                    Some(s)
                } else {
                    None
                };
                Some(Change::Copy(d, s))
            }
            _ => None,
        }
    }

    fn scan<L: FrameLayout>(
        &mut self,
        b: &Builder<L>,
        lang: &L,
        anchor: usize,
        params: &[Option<u8>],
    ) -> Option<(Vec<Item>, Vec<bool>)> {
        let mut items = Vec::new();
        let mut entry = vec![false; b.pc() + 1];
        let mut pc = 0;
        let mut last_backedge = 0;
        while pc < b.pc() {
            let i = decode::<L>(&b.code, pc)?;
            if i.is_ext() && L::ext_target_aux(&i).is_some() {
                return None;
            }
            if let Some(target) = i.target(pc) {
                if target <= pc {
                    last_backedge = pc;
                }
                *entry.get_mut(target)? = true;
                entry[pc + i.len as usize] = true;
            }
            items.push(Item {
                pc,
                i,
                change: Change::Keep,
                source: None,
                drop_old: false,
            });
            pc += i.len as usize;
        }

        store_sources(b, &mut items, &entry, self.temps, params)?;
        let mut prologue = true;
        let mut first_owner = [usize::MAX; 256];
        let mut opened = false;
        for item in &mut items {
            let i = &item.i;
            if entry[item.pc] {
                prologue = false;
                // Only stable addresses of locals may cross a control-flow
                // edge. Reject a live-in scratch operand, including a phi
                // choosing between two different frame addresses.
                self.regs[self.temps..].fill(Reg::default());
                for r in &mut self.regs[..self.temps] {
                    r.plain = r.slot.is_some();
                }
            }
            let (ops, aux) = operands::<L>(i)?;
            let fields = ops.into_iter().zip([i.a(), i.b(), i.c()]);
            let mem = i.is_ext().then(|| L::jit_memory(i)).flatten();
            let storage = i.is_ext().then(|| lang.storage(i)).flatten();
            let mut out = Reg {
                defined: true,
                plain: lang.jit_plain(i)
                    || matches!(i.op(), Some(Op::LoadNil | Op::LoadInt | Op::LoadBool)),
                ..Reg::default()
            };
            item.drop_old = i.a() >= self.temps && !self.regs[i.a()].plain;
            let mut change = Change::Keep;
            match storage {
                Some(Storage::Open { counted, .. }) if i.a() == anchor && item.pc == 0 => {
                    opened = true;
                    self.keep_frame |= counted;
                    change = Change::Frame;
                }
                Some(Storage::Close) if i.a() == anchor => change = Change::Frame,
                Some(Storage::Address) => {
                    let Some(MemoryOp::Address {
                        base, body: None, ..
                    }) = mem
                    else {
                        return None;
                    };
                    if base.reg as usize != anchor || base.header.is_some() {
                        return None;
                    }
                    if let Some(s) = self
                        .slots
                        .iter()
                        .position(|f| f.offset as i32 == base.offset)
                    {
                        let st = &mut self.states[s];
                        st.local = i.a() < self.temps;
                        if st.seen || (st.local && (!prologue || i.a() >= anchor)) {
                            return None;
                        }
                        st.seen = true;
                        out.slot = Some(s);
                        change = Change::Address(s);
                    } else {
                        self.keep_frame = true;
                    }
                }
                Some(Storage::Take | Storage::Return) => self.keep_frame = true,
                _ if i.op() == Some(Op::Move) => {
                    out = self.regs[i.b()];
                    if let Some(s) = out.slot {
                        if i.a() < self.temps {
                            self.states[s].escaped = true;
                            out.slot = None;
                        } else {
                            change = Change::Alias(s);
                        }
                    }
                }
                _ => {
                    change = self.access::<L>(i, mem, item.source).unwrap_or(Change::Keep);
                    // Field updates such as v.X += x take a short-lived
                    // interior address. Follow only a constant offset from
                    // a known slot and recheck the full width at each use.
                    if let Some(MemoryOp::Address {
                        base,
                        body: None,
                        dst,
                        ..
                    }) = mem
                    {
                        let source = self.regs[base.reg as usize];
                        if let Some(s) = source.slot {
                            let off = source.offset.checked_add(base.offset)?;
                            if base.reg as usize == i.b()
                                && dst as usize == i.a()
                                && i.a() >= self.temps
                                && base.header.is_none()
                                && (0..self.slots[s].bytes()?).contains(&off)
                            {
                                change = Change::Alias(s);
                                out.slot = Some(s);
                                out.offset = off;
                            }
                        }
                    }
                    out.plain |= constant(b, i).is_some_and(L::trivial);
                }
            }
            for (op, r) in fields
                .clone()
                .chain(aux.map(|r| (Operand::Read, r as usize)))
            {
                let (n, read) = match op {
                    Operand::None => continue,
                    Operand::Write => (1, false),
                    Operand::Writes(n) => (n as usize, false),
                    Operand::Read => (1, true),
                    Operand::Reads(n) => (n as usize, true),
                };
                if r + n > 256 || (r < self.temps && r + n > self.temps) {
                    return None;
                }
                self.high = self.high.max(r + n);
                if read {
                    for reg in r..r + n {
                        if !self.regs[reg].defined {
                            return None;
                        }
                        if matches!(change, Change::Keep) {
                            if reg == anchor && !matches!(storage, Some(Storage::Address)) {
                                return None;
                            }
                            self.escape(reg);
                        }
                    }
                } else if r < self.temps {
                    for reg in r..r + n {
                        self.escape(reg);
                    }
                }
            }
            if i.op() == Some(Op::Call) {
                if i.a() < self.temps || i.c() > 2 {
                    return None;
                }
                self.regs[i.a()..].fill(Reg::default());
                self.regs[i.a()].defined = i.c() == 2;
                if i.c() == 2 {
                    first_owner[i.a()] = first_owner[i.a()].min(item.pc);
                }
            } else {
                for (op, r) in fields {
                    let len = match op {
                        Operand::Write => 1,
                        Operand::Writes(n) => n as usize,
                        _ => continue,
                    };
                    self.regs[r..r + len].fill(out);
                    if !out.plain {
                        for first in &mut first_owner[r..r + len] {
                            *first = (*first).min(item.pc);
                        }
                    }
                }
            }
            item.change = change;
        }
        // A handle first written after both this instruction and the final
        // backedge cannot reach this overwrite, even across a control-flow join.
        for item in &mut items {
            item.drop_old &= first_owner[item.i.a()] <= item.pc.max(last_backedge);
        }
        opened.then_some((items, entry))
    }
}

impl<L: FrameLayout> Builder<L> {
    /// Keep private frame fields in normal typed registers across inlined calls.
    ///
    /// The caller supplies independent, disjoint, reference-free slots, each
    /// with a single address definition. Permanent locals start zeroed. Scratch
    /// allocations must have an explicit whole-value initializer. `temps` is
    /// the first evaluation register, below all call windows. `high` includes
    /// any unused space reserved for the call window. No hidden
    /// entry points, register users or PC metadata may be present.
    ///
    /// Returns the number of registers inserted before `temps`. A declined
    /// rewrite leaves the builder untouched.
    pub fn promote_frame(
        &mut self,
        lang: &L,
        anchor: u8,
        temps: usize,
        high: usize,
        slots: &[FrameSlot],
        params: &[Option<u8>],
    ) -> Option<usize> {
        if slots.is_empty()
            || slots.len() > 64
            || temps > 250
            || self.pc() > 4096
            || self.vararg
            || self.bind
            || self.nupvals != 0
            || !self.locals.is_empty()
        {
            return None;
        }
        let mut plan = Plan {
            slots,
            states: vec![State::default(); slots.len()],
            regs: [Reg::default(); 256],
            temps,
            high: high.max(temps).max(self.reserve as usize),
            keep_frame: false,
        };
        for reg in &mut plan.regs[..temps] {
            reg.defined = true;
        }
        let (items, entry) = plan.scan(self, lang, anchor as usize, params)?;
        let (code, to, added) = plan.emit::<L>(&items, &entry)?;
        self.code = code;
        self.remap_lines(&to);
        self.reserve_wide(temps + added);
        Some(added)
    }
}

impl Plan<'_> {
    // A temporary may reuse its storage on a backedge. Promote it only
    // when a full copy or a straight sequence of independent stores
    // overwrites every field before any use. A single-field wrapper
    // initialized through STIND is the smallest instance of this rule.
    fn overwritten(&self, slot: usize, rest: &[Item]) -> bool {
        if let Some(Change::Copy(d, src)) = rest.first().map(|item| item.change) {
            return d == slot && src != Some(slot);
        }
        let count = self.slots[slot].fields.len();
        if count == 0 || count > 64 {
            return false;
        }
        let mut written = 0u64;
        for item in rest.iter().take(count) {
            let Change::Store(d, field, _) = item.change else { return false };
            if d != slot || written & (1 << field) != 0 {
                return false;
            }
            written |= 1 << field;
        }
        written.count_ones() as usize == count
    }

    fn allocate(&mut self, items: &[Item]) -> Option<usize> {
        for (n, item) in items.iter().enumerate() {
            if let Change::Address(s) = item.change {
                if !self.states[s].local
                    && item.i.is_ext()
                    && !self.overwritten(s, &items[n + 1..])
                {
                    self.states[s].escaped = true;
                }
            }
        }
        let mut added = 0;
        for (st, slot) in self.states.iter_mut().zip(self.slots) {
            if st.escaped || !st.seen {
                self.keep_frame = true;
                continue;
            }
            if slot.fields.is_empty() || slot.bytes()? == 0 {
                return None;
            }
            st.first = Some((self.temps + added) as u8);
            added += slot.fields.len();
            if self.high + added > 250 {
                return None;
            }
        }
        (added > 0).then_some(added)
    }

    fn emit<L: FrameLayout>(
        &mut self,
        items: &[Item],
        entry: &[bool],
    ) -> Option<(Vec<u32>, Vec<u32>, usize)> {
        let added = self.allocate(items)?;
        let first = |s: usize| self.states[s].first;
        let regs: [u8; 256] =
            std::array::from_fn(|r| (r + if r >= self.temps { added } else { 0 }) as u8);
        let mut out = Vec::with_capacity(items.len());
        let mut spans = Vec::with_capacity(items.len() + 1);
        for item in items {
            spans.push(out.len());
            let i = &item.i;
            match item.change {
                Change::Frame if !self.keep_frame => {}
                Change::Address(s) | Change::Alias(s) if first(s).is_some() => {
                    if i.a() < self.temps {
                        for (n, f) in self.slots[s].fields.iter().enumerate() {
                            out.push(load_const(first(s)? + n as u8, f.zero as usize));
                        }
                    } else if item.drop_old {
                        out.push(Insn {
                            word: insn::abc(Op::LoadNil as u8, regs[i.a()], 0, 0),
                            aux: 0,
                            aux2: 0,
                            len: 1,
                        });
                    }
                }
                Change::Load(s, n, tag) if first(s).is_some() => {
                    let from = self.slots[s].fields[n].tag;
                    out.push(transfer::<L>(from, tag, regs[i.a()], first(s)? + n as u8)?);
                }
                Change::Store(s, n, tag) if first(s).is_some() => {
                    let to = self.slots[s].fields[n].tag;
                    out.push(transfer::<L>(tag, to, first(s)? + n as u8, regs[i.b()])?);
                }
                Change::Copy(d, src) if first(d).is_some() || src.and_then(first).is_some() => {
                    // Copying a struct into an addressable argument or return
                    // buffer does not make the original struct escape.
                    let mut offset = 0;
                    for (n, f) in self.slots[d].fields.iter().enumerate() {
                        let field = |r: u8| r + n as u8;
                        let source = src.map(|s| self.slots[s].fields[n]);
                        match (first(d).map(field), src.and_then(first).map(field)) {
                            (Some(dst), Some(src)) if dst == src => {}
                            (Some(dst), Some(src)) => {
                                out.push(transfer::<L>(source?.tag, f.tag, dst, src)?)
                            }
                            (Some(dst), None) if src.is_none() => {
                                out.push(load_const(dst, f.zero as usize))
                            }
                            (Some(dst), None) => {
                                out.push(L::frame_field(*f, offset, dst, regs[i.b()], false)?)
                            }
                            (None, Some(src)) => {
                                // The source is in a register. Write its
                                // original bits to the unpromoted buffer.
                                out.push(L::frame_field(source?, offset, regs[i.a()], src, true)?)
                            }
                            (None, None) => return None,
                        }
                        offset += size(f.width)? as u32;
                    }
                }
                _ => out.push(rename::<L>(*i, &regs, 0)),
            }
        }
        spans.push(out.len());

        let (omit, added) = self.shorten::<L>(items, entry, &spans, &mut out, added)?;
        let mut code = Vec::with_capacity(entry.len());
        let mut to = vec![0; entry.len()];
        let mut branches = Vec::new();
        for (n, item) in items.iter().enumerate() {
            to[item.pc] = code.len() as u32;
            for j in spans[n]..spans[n + 1] {
                if omit[j] {
                    continue;
                }
                let i = out[j];
                if let Some(target) = item.i.target(item.pc) {
                    if item.i.op() != Some(Op::LoadBool) {
                        branches.push((code.len(), i, target));
                    }
                }
                code.extend_from_slice(&[i.word, i.aux, i.aux2][..i.len as usize]);
            }
        }
        *to.last_mut()? = code.len() as u32;
        for (pc, i, target) in branches {
            let delta = to[target] as i64 - (pc + i.len as usize) as i64;
            code[pc] = fold::branch(&i, delta)?;
        }
        Some((code, to, added))
    }

    /// A copied scalar remains interchangeable with its source until one of
    /// the two is written. Never forward into a consecutive argument window.
    /// Keeping this local also preserves the interpreter state at every join.
    fn shorten<L: Lang>(
        &self,
        items: &[Item],
        entry: &[bool],
        spans: &[usize],
        out: &mut [Insn],
        added: usize,
    ) -> Option<(Vec<bool>, usize)> {
        let private = self.temps..self.temps + added;
        let mut live_out = [0u64; 4];
        for r in 0..self.temps {
            live_out[r / 64] |= 1 << (r % 64);
        }
        for (st, slot) in self.states.iter().zip(self.slots) {
            if let Some(first) = st.first.filter(|_| st.local) {
                for r in first as usize..first as usize + slot.fields.len() {
                    live_out[r / 64] |= 1 << (r % 64);
                }
            }
        }
        let mut omit = vec![false; out.len()];
        // Removing a dead scratch write can make its previous source live
        // through a second copy, as in a returned aggregate used by a caller.
        for _ in 0..4 {
            let mut alias = [None::<usize>; 256];
            let mut write = [0usize; 256];
            for (n, item) in items.iter().enumerate() {
                if entry[item.pc] {
                    alias.fill(None);
                }
                for j in spans[n]..spans[n + 1] {
                    if omit[j] {
                        continue;
                    }
                    let i = &mut out[j];
                    if i.op() == Some(Op::Call) {
                        alias.fill(None);
                        continue;
                    }
                    let (ops, _) = operands::<L>(i)?;
                    if i.op() == Some(Op::Move) || i.op().and_then(Op::reg_type).is_some() {
                        for (r, shift) in [(i.b(), 16), (i.c(), 24)] {
                            if shift == 24 && i.op() == Some(Op::Move) {
                                break;
                            }
                            if let Some(src) = alias[r].filter(|&s| write[s] <= write[r]) {
                                i.word = (i.word & !(0xff << shift)) | ((src as u32) << shift);
                            }
                        }
                    }
                    for (op, r) in ops.into_iter().zip([i.a(), i.b(), i.c()]) {
                        let len = match op {
                            Operand::Write => 1,
                            Operand::Writes(n) => n as usize,
                            _ => continue,
                        };
                        write[r..r + len].fill(j + 1);
                        alias[r..r + len].fill(None);
                    }
                    if i.op() == Some(Op::Move) && item.i.is_ext() && i.a() != i.b() {
                        alias[i.a()] = Some(i.b());
                    }
                }
            }
            let mut live = live_out;
            let mut changed = false;
            for (n, item) in items.iter().enumerate().rev() {
                for j in (spans[n]..spans[n + 1]).rev() {
                    if omit[j] {
                        continue;
                    }
                    let i = &out[j];
                    // Only numeric stores introduced here can be dead. Leave
                    // arbitrary moves (including handles and their drops) alone.
                    if item.i.is_ext()
                        && i.a() >= self.temps
                        && (private.contains(&i.a()) || !item.drop_old)
                        && matches!(i.op(), Some(Op::LoadK | Op::LoadKX | Op::Move))
                        && (!has(&live, i.a()) || (i.op() == Some(Op::Move) && i.a() == i.b()))
                    {
                        omit[j] = true;
                        changed = true;
                    } else {
                        step_back::<L>(i, &mut live);
                    }
                }
                if entry[item.pc] {
                    live = live_out;
                }
            }
            if !changed {
                break;
            }
        }
        // Pack surviving fields immediately before the original scratch
        // window. No operation uses a range containing a generated field.
        let mut used = [false; 256];
        for (i, &skip) in out.iter().zip(&omit) {
            if skip {
                continue;
            }
            let (ops, aux) = operands::<L>(i)?;
            for (op, r) in ops.into_iter().zip([i.a(), i.b(), i.c()]) {
                if op != Operand::None {
                    used[r] = true;
                }
            }
            if let Some(r) = aux {
                used[r as usize] = true;
            }
        }
        let mut next = 0u8;
        let map: [u8; 256] = std::array::from_fn(|r| {
            let dst = next;
            if !private.contains(&r) || used[r] {
                next = next.wrapping_add(1);
            }
            dst
        });
        let count = map[private.end] as usize - self.temps;
        if count != added {
            for (i, &skip) in out.iter_mut().zip(&omit) {
                if !skip {
                    *i = rename::<L>(*i, &map, 0);
                }
            }
        }
        Some((omit, count))
    }
}
