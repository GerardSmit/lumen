//! Loop memory promotion: private memory that a loop writes at fixed addresses lives in values
//! while the loop runs, inner loops first.
//!
//! The unit is a word: eight bytes at a multiple of eight from an address the loop does not
//! change. A word is promoted when
//! - the loop stores to it, always as [`writeback`](MemFlags::writeback) memory (only what later
//!   observations see matters);
//! - every access that may touch it stays inside it and starts from the same address value (see
//!   [`AliasClass`]), and no call in the loop may read or write its class;
//! - it can be read before the loop: the access is `notrap`, or `stable` with no unchanging
//!   condition on the way to it, or runs on every first iteration.
//!
//! The preheader loads it, block parameters merge it where paths meet, and every edge that leaves
//! the loop stores it. Loops with calls on rarely taken paths qualify in the fast copy that
//! [`version`](crate::version) makes of them, which leaves those paths out.

use crate::cfg::{Cfg, Loop};
use crate::ir::*;
use crate::licm::existing_preheader;
use crate::opt::memory::place;
use crate::told;

/// Stores added at a loop's exits, at most.
const MAX_EXIT_STORES: usize = 4096;

struct Word {
    base: Value,
    at: i64,
    class: AliasClass,
    /// Twice its uses as an F64, less those as an I64, which may be on the way to one. It is held
    /// as what it is used as most, and as an I64 when something uses a part of it.
    floats: i32,
    parts: bool,
    stored: bool,
    /// Every access is inside the word, every store `writeback`.
    whole: bool,
    readable: bool,
    /// The flags of its stores at the exits.
    flags: MemFlags,
}

impl Word {
    fn float(&self) -> bool {
        self.floats > 0 && !self.parts
    }

    fn ty(&self) -> Type {
        if self.float() {
            Type::F64
        } else {
            Type::I64
        }
    }

    fn kind(&self) -> MemKind {
        if self.float() {
            MemKind::F64
        } else {
            MemKind::I64
        }
    }
}

/// Promote what qualifies in every loop; whether the function changed.
pub(crate) fn promote_loops(func: &mut Function, cfg_slot: &mut Option<Cfg>) -> bool {
    if func.layout.is_empty() {
        return false;
    }
    func.resolve_aliases();
    let mut done: Vec<Block> = Vec::new();
    let mut changed = false;
    loop {
        let cfg = cfg_slot.take().unwrap_or_else(|| Cfg::new(func));
        let loops = cfg.natural_loops();
        let entry = func.entry();
        let mut header = vec![false; func.blocks.len()];
        for lp in loops {
            header[lp.header.index()] = true;
        }
        let next = loops.iter().find_map(|lp| {
            let h = lp.header;
            if h == entry || done.contains(&h) || lp.blocks[1..].iter().any(|b| header[b.index()] && !done.contains(b)) {
                return None;
            }
            done.push(h);
            let words = plan(func, &cfg, lp);
            (!words.is_empty()).then_some((lp, words))
        });
        match next {
            Some((lp, words)) => {
                apply(func, &cfg, lp, &words);
                func.resolve_aliases();
                changed = true;
            }
            None => {
                *cfg_slot = Some(cfg);
                return changed;
            }
        }
    }
}

fn plan(func: &Function, cfg: &Cfg, lp: &Loop) -> Vec<Word> {
    let mut in_loop = vec![false; func.blocks.len()];
    for &b in &lp.blocks {
        in_loop[b.index()] = true;
    }
    let inside = |b: Block| in_loop[b.index()];
    // Every block but the header after all its predecessors but the ends of its own loop.
    let ordered = lp.blocks[1..].iter().all(|&b| {
        cfg.preds[b.index()].iter().all(|&p| inside(p) && (cfg.rpo_index[p.index()] < cfg.rpo_index[b.index()] || cfg.dominates(b, p)))
    });
    if !ordered || existing_preheader(func, cfg, lp.header, inside).is_none() {
        return Vec::new();
    }
    let mut defined = vec![false; func.values.len()];
    for &b in &lp.blocks {
        for &p in &func.blocks[b.index()].params {
            defined[p.index()] = true;
        }
        for &i in &func.blocks[b.index()].insts {
            for &r in func.results(i) {
                defined[r.index()] = true;
            }
        }
    }

    // The classes something else in the loop may touch.
    let mut taken = AliasSet::NONE;
    let mut words: Vec<Word> = Vec::new();
    let mut bases: Vec<(AliasClass, Value)> = Vec::new();
    let mut calls = false;
    let mut exits = 0usize;
    let mut anchor: Option<Block> = None;
    let mut found: Vec<(usize, Block, MemFlags)> = Vec::new();
    for &b in &lp.blocks {
        for &i in &func.blocks[b.index()].insts {
            let (kind, addr, offset, store) = match *func.inst(i) {
                InstData::Load { kind, addr, offset } => (kind, addr, offset, false),
                InstData::Store { kind, addr, offset, .. } => (kind, addr, offset, true),
                InstData::Call { .. } | InstData::CallIndirect { .. } => {
                    let e = func.call_effects(i);
                    taken = taken.union(e.reads).union(e.writes);
                    calls = true;
                    continue;
                }
                InstData::Prefetch { .. } => continue,
                ref d if d.is_terminator() || d.is_pure() => continue,
                InstData::Convert { .. } | InstData::Binary { .. } => continue,
                _ => return Vec::new(),
            };
            let number = match *func.inst(i) {
                InstData::Store { value, .. } => bits_of_number(func, value),
                _ => false,
            };
            let flags = func.mem_flags(i);
            if flags.readonly && !store {
                continue;
            }
            let class = flags.class;
            if !class.is_known() {
                return Vec::new();
            }
            // Memory as a whole and its parts overlap.
            if class == AliasClass::HEAP {
                taken = taken.union(AliasSet::of(class));
            }
            taken = taken.union(AliasSet::parts(class)).union(AliasSet::around(class));
            let (base, at) = place(func, addr, offset, func.cell(class));
            if defined[base.index()] || func.value_type(base) != Type::I64 {
                taken = taken.union(AliasSet::of(class));
                continue;
            }
            match bases.iter().find(|(c, _)| *c == class) {
                Some((_, b)) if *b != base => {
                    taken = taken.union(AliasSet::of(class));
                    continue;
                }
                Some(_) => {}
                None => bases.push((class, base)),
            }
            let bytes = kind.bytes() as i64;
            let (first, last) = (at.div_euclid(8), (at + bytes - 1).div_euclid(8));
            for w in first..=last {
                let start = w * 8;
                let k = words.iter().position(|x| x.class == class && x.at == start).unwrap_or_else(|| {
                    words.push(Word {
                        base,
                        at: start,
                        class,
                        floats: 0,
                        parts: false,
                        stored: false,
                        whole: i32::try_from(start).is_ok(),
                        readable: false,
                        // The initial word can include other fields or precede a store
                        // that establishes a later load's length bound.
                        flags: MemFlags { length: false, readonly: false, scratch: false, packable: false, ..flags }.writeback(),
                    });
                    words.len() - 1
                });
                let word = &mut words[k];
                match kind {
                    MemKind::F64 if at == start => word.floats += 2,
                    MemKind::I64 if at == start && number => word.floats += 2,
                    MemKind::I64 if at == start => word.floats -= 1,
                    _ => word.parts = true,
                }
                word.stored |= store;
                word.whole &= first == last && (!store || flags.is_writeback());
                word.flags.notrap |= flags.notrap;
                word.flags.stable = word.flags.stable.max(flags.stable);
                found.push((k, b, flags));
            }
        }
        let leaving = cfg.succs[b.index()].iter().filter(|&&x| !inside(x)).count();
        exits += leaving;
        if leaving != 0 || lp.latches.contains(&b) {
            anchor = Some(anchor.map_or(b, |a| cfg.common_dominator(a, b)));
        }
    }
    let anchor = anchor.unwrap_or(lp.header);
    let mut asked: Vec<(usize, Block)> = Vec::new();
    for (k, b, flags) in found {
        let w = &mut words[k];
        if !w.readable && w.stored && w.whole {
            w.readable = flags.notrap || !calls && cfg.dominates(b, anchor);
            if flags.is_stable() && !w.readable {
                asked.push((k, b));
            }
        }
    }
    asked.retain(|a| !words[a.0].readable);
    if !asked.is_empty() {
        let kept = |i: Inst| {
            let class = func.mem_flags(i).class;
            func.mem_flags(i).readonly || !taken.may_touch(class) && !words.iter().any(|w| w.stored && w.class == class)
        };
        let settled: Vec<usize> = told::in_loop(func, cfg, lp, &|v| !defined[v.index()], &kept, |ways| {
            let runs = |&(k, b): &(usize, Block)| ways.always(b, words[k].base).then_some(k);
            asked.iter().filter_map(runs).collect()
        });
        settled.into_iter().for_each(|k| words[k].readable = true);
    }
    words.retain(|w| w.stored && w.whole && w.readable && !taken.may_touch(w.class));
    if exits * words.len() > MAX_EXIT_STORES {
        return Vec::new();
    }
    words
}

/// Whether `v` is the bits of an F64.
fn bits_of_number(func: &Function, v: Value) -> bool {
    let ValueDef::Result(i, 0) = func.values[func.resolve(v).index()].def else { return false };
    matches!(*func.inst(i), InstData::Convert { op: ConvOp::Bitcast, to: Type::I64, arg } if func.value_type(arg) == Type::F64)
}

/// Appends instructions to a block under construction.
struct Out<'a> {
    func: &'a mut Function,
    insts: InstList,
}

impl Out<'_> {
    fn push(&mut self, data: InstData) -> Value {
        let i = self.func.make_inst(data);
        self.insts.push(i);
        self.func.results(i)[0]
    }

    fn int(&mut self, ty: Type, imm: i64) -> Value {
        self.push(InstData::Iconst { ty, imm })
    }

    fn binary(&mut self, op: BinaryOp, a: Value, imm: i64) -> Value {
        let ty = self.func.value_type(a);
        let b = self.int(ty, imm);
        self.push(InstData::Binary { op, args: [a, b] })
    }

    fn convert(&mut self, op: ConvOp, to: Type, arg: Value) -> Value {
        self.push(InstData::Convert { op, to, arg })
    }

    /// What a load of `kind` at byte `at` of a word holding `word` gives.
    fn read(&mut self, word: Value, at: i64, kind: MemKind) -> Value {
        if kind.ty() == self.func.value_type(word) && kind.bytes() == 8 {
            return word;
        }
        if kind.bytes() == 8 {
            return self.convert(ConvOp::Bitcast, kind.ty(), word);
        }
        let bits = kind.bytes() as i64 * 8;
        if kind.ty().is_int() && !kind.is_signed() {
            if let Some(v) = known_bits(self.func, word, at as u32 * 8, bits as u32, 8) {
                return self.int(kind.ty(), v as i64);
            }
        }
        let x = if at == 0 { word } else { self.binary(BinaryOp::Ushr, word, at * 8) };
        if kind == MemKind::F32 {
            let low = self.convert(ConvOp::Wrap, Type::I32, x);
            return self.convert(ConvOp::Bitcast, Type::F32, low);
        }
        let ty = kind.ty();
        let x = if ty == Type::I32 { self.convert(ConvOp::Wrap, Type::I32, x) } else { x };
        let spare = ty.bits() as i64 - bits;
        if spare == 0 {
            x
        } else if kind.is_signed() {
            let up = self.binary(BinaryOp::Ishl, x, spare);
            self.binary(BinaryOp::Sshr, up, spare)
        } else {
            self.binary(BinaryOp::Band, x, ((1u64 << bits) - 1) as i64)
        }
    }

    /// A word holding `word` after a store of `value` as `kind` at byte `at`.
    fn write(&mut self, word: Value, at: i64, kind: MemKind, value: Value) -> Value {
        if kind.bytes() == 8 {
            let ty = self.func.value_type(word);
            return if self.func.value_type(value) == ty {
                value
            } else {
                self.convert(ConvOp::Bitcast, ty, value)
            };
        }
        let mask = (1u64 << (kind.bytes() * 8)) - 1;
        let v = if kind == MemKind::F32 { self.convert(ConvOp::Bitcast, Type::I32, value) } else { value };
        let v = if self.func.value_type(v) == Type::I32 { self.convert(ConvOp::Uext, Type::I64, v) } else { v };
        let v = self.binary(BinaryOp::Band, v, mask as i64);
        let v = if at == 0 { v } else { self.binary(BinaryOp::Ishl, v, at * 8) };
        let rest = self.binary(BinaryOp::Band, word, !(mask << (at * 8)) as i64);
        self.push(InstData::Binary { op: BinaryOp::Bor, args: [rest, v] })
    }
}

/// The `width` bits of `v` from bit `from`, when what computes `v` settles them.
fn known_bits(func: &Function, v: Value, from: u32, width: u32, depth: u32) -> Option<u64> {
    let v = func.resolve(v);
    let size = func.value_type(v).bits();
    let mask = if width >= 64 { u64::MAX } else { (1 << width) - 1 };
    if from >= size {
        return Some(0);
    }
    if let Some(c) = crate::opt::const_of(func, v) {
        return Some(c >> from & mask);
    }
    let ValueDef::Result(i, 0) = func.values[v.index()].def else { return None };
    if depth == 0 {
        return None;
    }
    let part = |v: Value, from: u32| known_bits(func, v, from, width, depth - 1);
    let amount = |v: Value| crate::opt::const_of(func, v).map(|k| k as u32 & (size - 1));
    match *func.inst(i) {
        InstData::IntCmp { .. } | InstData::FloatCmp { .. } if from > 0 => Some(0),
        InstData::Convert { op: ConvOp::Uext, arg, .. } if from + width <= 32 || from >= 32 => part(arg, from),
        InstData::Convert { op: ConvOp::Wrap, arg, .. } if from + width <= 32 => part(arg, from),
        InstData::Binary { op: BinaryOp::Bor, args: [a, b] } => match (part(a, from), part(b, from)) {
            (Some(a), Some(b)) => Some(a | b),
            _ => None,
        },
        InstData::Binary { op: BinaryOp::Band, args: [a, b] } => match (part(a, from), part(b, from)) {
            (Some(0), _) | (_, Some(0)) => Some(0),
            (Some(a), Some(b)) => Some(a & b),
            _ => None,
        },
        InstData::Binary { op: BinaryOp::Ishl, args: [a, b] } => {
            let k = amount(b)?;
            if from + width <= k {
                Some(0)
            } else if from >= k {
                part(a, from - k)
            } else {
                None
            }
        }
        InstData::Binary { op: BinaryOp::Ushr, args: [a, b] } if from + width <= size => part(a, from + amount(b)?),
        _ => None,
    }
}

fn apply(func: &mut Function, cfg: &Cfg, lp: &Loop, words: &[Word]) {
    let mut in_loop = vec![false; func.blocks.len()];
    for &b in &lp.blocks {
        in_loop[b.index()] = true;
    }
    let h = lp.header;
    // Memory lags behind in here: the blocks that leave the loops inside do not catch up alone.
    for &b in lp.blocks.iter().filter(|&&b| b != h) {
        func.blocks[b.index()].leaves = None;
    }
    let ph = existing_preheader(func, cfg, h, |b| in_loop[b.index()]).expect("checked by the plan");
    let add_args = |func: &mut Function, from: Block, to: Block, args: &[Value]| {
        let t = func.terminator(from).expect("a predecessor ends in a branch");
        func.insts[t.index()].for_each_successor_mut(|c| {
            if c.block == to {
                c.args.extend(args.iter().copied());
            }
        });
    };

    let mut loads = Vec::new();
    let mut initial = Vec::new();
    for w in words {
        let i = func.make_inst(InstData::Load { kind: w.kind(), addr: w.base, offset: w.at as i32 });
        func.set_mem_flags(i, MemFlags { store: StoreTo::Any, ..w.flags });
        loads.push(i);
        initial.push(func.results(i)[0]);
    }
    let at = func.blocks[ph.index()].insts.len() - 1;
    func.blocks[ph.index()].insts.splice(at..at, loads);
    add_args(func, ph, h, &initial);

    // The words each loop inside writes: they change from one of its iterations to the next.
    let mut written: Vec<(Block, Vec<bool>)> = Vec::new();
    for inner in cfg.natural_loops().iter().filter(|l| l.header != h && in_loop[l.header.index()]) {
        let mut own = vec![false; words.len()];
        for &i in inner.blocks.iter().flat_map(|b| &func.blocks[b.index()].insts) {
            if let InstData::Store { addr, offset, .. } = *func.inst(i) {
                let class = func.mem_flags(i).class;
                let (base, at) = place(func, addr, offset, func.cell(class));
                for (k, w) in words.iter().enumerate() {
                    own[k] |= w.class == class && w.base == base && w.at == at.div_euclid(8) * 8;
                }
            }
        }
        written.push((inner.header, own));
    }
    let mut again: Vec<(Block, Block, usize)> = Vec::new();

    let mut ends: Vec<Vec<Value>> = vec![Vec::new(); func.blocks.len()];
    let mut leaving: Vec<(Block, usize)> = Vec::new();
    for &b in &lp.blocks {
        let (preds, back): (Vec<Block>, Vec<Block>) =
            cfg.preds[b.index()].iter().partition(|p| b == h || cfg.rpo_index[p.index()] < cfg.rpo_index[b.index()]);
        let changes = written.iter().find(|(x, _)| *x == b).map(|(_, own)| &own[..]);
        let mut now: Vec<Value> = if b == h {
            words.iter().map(|w| func.append_block_param(h, w.ty())).collect()
        } else {
            let mut now = ends[preds[0].index()].clone();
            for (k, v) in now.iter_mut().enumerate() {
                if changes.is_some_and(|own| own[k]) || preds.iter().any(|p| ends[p.index()][k] != *v) {
                    *v = func.append_block_param(b, words[k].ty());
                    for &p in &preds {
                        let a = ends[p.index()][k];
                        add_args(func, p, b, &[a]);
                    }
                    again.extend(back.iter().map(|&p| (p, b, k)));
                }
            }
            now
        };
        let insts = std::mem::take(&mut func.blocks[b.index()].insts);
        let mut out = Out { insts: InstList::new(), func };
        for i in insts {
            let (kind, addr, offset, value) = match *out.func.inst(i) {
                InstData::Load { kind, addr, offset } => (kind, addr, offset, None),
                InstData::Store { kind, addr, offset, value } => (kind, addr, offset, Some(value)),
                _ => {
                    out.insts.push(i);
                    continue;
                }
            };
            let class = out.func.mem_flags(i).class;
            let hit = words.iter().any(|w| w.class == class).then(|| {
                let (base, at) = place(out.func, addr, offset, out.func.cell(class));
                words
                    .iter()
                    .position(|w| w.class == class && w.base == base && w.at == at.div_euclid(8) * 8)
                    .map(|k| (k, at.rem_euclid(8)))
            });
            let Some((k, at)) = hit.flatten() else {
                out.insts.push(i);
                continue;
            };
            match value {
                Some(v) => {
                    let v = out.func.resolve(v);
                    now[k] = out.write(now[k], at, kind, v);
                }
                None => {
                    let v = out.read(now[k], at, kind);
                    let r = out.func.results(i)[0];
                    out.func.replace_uses(r, v);
                }
            }
        }
        let insts = out.insts;
        func.blocks[b.index()].insts = insts;
        let t = func.terminator(b).expect("a loop block ends in a branch");
        for (slot, c) in func.inst(t).successors().iter().enumerate() {
            if !in_loop[c.block.index()] {
                leaving.push((b, slot));
            }
        }
        ends[b.index()] = now;
    }
    for (p, b, k) in again {
        let a = ends[p.index()][k];
        add_args(func, p, b, &[a]);
    }
    for &l in &lp.latches {
        let end = std::mem::take(&mut ends[l.index()]);
        add_args(func, l, h, &end);
        ends[l.index()] = end;
    }

    for (b, slot) in leaving {
        let t = func.terminator(b).expect("a loop block ends in a branch");
        let e = func.create_block();
        let to = std::mem::replace(func.insts[t.index()].successor_mut(slot), BlockCall { block: e, args: ValueList::new() });
        func.blocks[e.index()].cold = func.blocks[to.block.index()].cold;
        for (k, w) in words.iter().enumerate() {
            let i = func.make_inst(InstData::Store {
                kind: w.kind(),
                addr: w.base,
                value: ends[b.index()][k],
                offset: w.at as i32,
            });
            func.set_mem_flags(i, w.flags);
            func.blocks[e.index()].insts.push(i);
        }
        let j = func.make_inst(InstData::Jump { dest: to });
        func.blocks[e.index()].insts.push(j);
        let at = func.layout.iter().position(|&x| x == b).map_or(func.layout.len(), |k| k + 1);
        func.layout.insert(at, e);
    }
}
