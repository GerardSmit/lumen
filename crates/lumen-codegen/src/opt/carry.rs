//! Loads of what every way to them left in a value: a store or another load of the same place, with nothing
//! after it that may write there. Where ways meet that left different values, a block parameter takes them,
//! also around a loop: what one iteration stores last is what the next one starts with, without reading it back.
//!
//! The way into a loop need not have such a value. It reads the place itself, once, where the load may run
//! there: see [`MemFlags::stable`].

use super::{memory, store_forwards};
use crate::cfg::Cfg;
use crate::ir::*;
use crate::version::{def_block, inst_blocks};
use lumen_common::fasthash::FastMap;

/// Blocks looked through for one load, and for all of them.
const BLOCKS: usize = 96;
const ALL_BLOCKS: usize = 24_000;
/// Values that an address, and what a branch asks, is made of that are looked at.
const MADE_OF: usize = 160;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Place {
    addr: Value,
    offset: i64,
    kind: MemKind,
    class: AliasClass,
}

/// What the end of a block, or the part of it before some instruction, tells of a place.
enum Left {
    Value(Value),
    /// The lower part of what this store stores.
    Part(Inst),
    /// Something may have written there.
    Unknown,
    /// What the block starts with.
    Same,
}

/// A value that another one is made of.
#[derive(Clone, Copy, PartialEq)]
struct Part {
    value: Value,
    /// How many loads, up to two, are between them: it is what their address is computed from.
    loads: u8,
    /// Of the memory that the nearest of those loads reads.
    class: AliasClass,
    /// Which [cell](Function::set_cell) off the value that is, if there are any.
    cell: Option<i64>,
    /// Whether each of those loads is of a [header](Stable::Header).
    header: bool,
}

impl Part {
    /// Whether a branch on what `self` is a part of may say what kind of address `other` is a part of. All that
    /// is asked of the address itself does. Of where that was read from, only what lies next to it, like a tag,
    /// which is memory of the same class and cell: not what is found through another address there. What only
    /// headers lead to is there whatever they hold.
    fn tells_of(&self, other: &Part) -> bool {
        let apart = self.class.is_known() && other.class.is_known() && !self.class.may_alias(other.class)
            || matches!((self.cell, other.cell), (Some(x), Some(y)) if self.class == other.class && x != y);
        let read = other.loads == 0 || self.loads == 1 && !apart;
        self.value == other.value && (self.loads == 0 || read && !other.header)
    }
}

/// The bits that a load of `kind` reads, where it makes zeros of the others.
fn unsigned(kind: MemKind) -> Option<i64> {
    match kind {
        MemKind::I32U8 | MemKind::I64U8 => Some(0xff),
        MemKind::I32U16 | MemKind::I64U16 => Some(0xffff),
        MemKind::I64U32 => Some(0xffff_ffff),
        _ => None,
    }
}

struct Carry<'a> {
    f: &'a mut Function,
    cfg: &'a Cfg,
    inst_block: Vec<Block>,
    /// What places hold where blocks start.
    starts: FastMap<(Block, Place), Value>,
    budget: usize,
}

pub(super) fn carry(func: &mut Function, slot: &mut Option<Cfg>) -> bool {
    func.resolve_aliases();
    let cfg = slot.take().unwrap_or_else(|| Cfg::new(func));
    let inst_block = inst_blocks(func);
    let mut c = Carry { f: func, cfg: &cfg, inst_block, starts: FastMap::default(), budget: ALL_BLOCKS };
    let mut changed = false;
    for &b in &cfg.rpo {
        if c.f.blocks[b.index()].cold {
            continue;
        }
        let mut k = 0;
        while k < c.f.blocks[b.index()].insts.len() {
            let i = c.f.blocks[b.index()].insts[k];
            if let Some(v) = c.known(b, k, i) {
                let result = c.f.results(i)[0];
                c.f.replace_uses(result, v);
                c.f.blocks[b.index()].insts.retain(|&x| x != i);
                changed = true;
            } else {
                k += 1;
            }
        }
    }
    func.resolve_aliases();
    *slot = Some(cfg);
    changed
}

impl Carry<'_> {
    /// What the load `i`, the instruction `k` of `b`, reads.
    fn known(&mut self, b: Block, k: usize, i: Inst) -> Option<Value> {
        let InstData::Load { kind, addr, offset } = *self.f.inst(i) else { return None };
        let flags = self.f.mem_flags(i);
        if flags.readonly {
            return None;
        }
        let (addr, offset) = memory::address(self.f, addr, offset, self.f.cell(flags.class));
        let place = Place { addr, offset, kind, class: flags.class };
        match self.left(b, k, &place) {
            Left::Value(v) => return Some(v),
            Left::Part(store) => return Some(self.part(b, store)),
            Left::Unknown => return None,
            Left::Same => {}
        }
        let read = self.search(b, i, &place)?;
        for p in read {
            if let Some(with) = self.ways_with_address(p, i, &place) {
                self.read_on_ways(p, with, i, &place);
                continue;
            }
            let new = self.f.make_inst(self.f.inst(i).clone());
            self.f.copy_inst_meta(i, new);
            self.inst_block.resize(self.f.insts.len(), Block(u32::MAX));
            self.inst_block[new.index()] = p;
            let at = self.f.blocks[p.index()].insts.len() - 1;
            self.f.blocks[p.index()].insts.insert(at, new);
        }
        Some(self.start(b, &place))
    }

    /// Where some of the ways to `p` have a zero for the address that the load `i` of `place` adds its offset to and
    /// the others an address: the last blocks of those others. None where that is not all there is to it.
    fn ways_with_address(&self, p: Block, i: Inst, place: &Place) -> Option<Vec<(Block, Value)>> {
        /// Nothing is this close to a zero.
        const NEAR: i64 = 1 << 12;
        let f = &*self.f;
        let InstData::Load { addr, offset, .. } = *f.inst(i) else { return None };
        if !(0..NEAR).contains(&place.offset) || memory::place(f, addr, offset, f.cell(place.class)) != (place.addr, place.offset) {
            return None;
        }
        let ValueDef::Param(at, k) = f.values[place.addr.index()].def else { return None };
        if at != p || matches!(place.kind.ty(), Type::F32 | Type::V128) || !matches!(self.end(p, place), Left::Same) {
            return None;
        }
        let mut with = Vec::new();
        let mut none = false;
        let from = &self.cfg.preds[p.index()];
        for (n, &q) in from.iter().enumerate() {
            if from[..n].contains(&q) {
                return None;
            }
            let last = f.inst(f.terminator(q)?);
            let is_zero = |c: &BlockCall| super::const_of(f, f.resolve(c.args[k as usize])) == Some(0);
            if last.successors().iter().filter(|c| c.block == p).all(is_zero) {
                none = true;
                continue;
            }
            // Where there is a choice, what is not on the way to `p` need not have an address.
            let InstData::Jump { dest } = last else { return None };
            let a = f.resolve(dest.args[k as usize]);
            if self.cfg.dominates(p, q) || self.may_be_nothing(a) {
                return None;
            }
            with.push((q, a));
        }
        none.then_some(with)
    }

    /// Do the load `i` of `place` on the [ways](Carry::ways_with_address) to `p` that have an address. The others
    /// bring a zero: a load there would have failed, so nothing asks for it.
    fn read_on_ways(&mut self, p: Block, with: Vec<(Block, Value)>, i: Inst, place: &Place) {
        let ty = place.kind.ty();
        let param = self.f.append_block_param(p, ty);
        for &q in &self.cfg.preds[p.index()] {
            let new = match with.iter().find(|w| w.0 == q) {
                Some(&(_, addr)) => {
                    let new = self.f.make_inst(InstData::Load { kind: place.kind, addr, offset: place.offset as i32 });
                    self.f.copy_inst_meta(i, new);
                    new
                }
                None if ty == Type::F64 => self.f.make_inst(InstData::F64const { bits: 0 }),
                None => self.f.make_inst(InstData::Iconst { ty, imm: 0 }),
            };
            let value = self.f.results(new)[0];
            self.inst_block.resize(self.f.insts.len(), Block(u32::MAX));
            self.inst_block[new.index()] = q;
            let insts = &mut self.f.blocks[q.index()].insts;
            let last = insts.len() - 1;
            insts.insert(last, new);
            let t = self.f.terminator(q).expect("it jumps");
            self.f.insts[t.index()].for_each_successor_mut(|to| {
                if to.block == p {
                    to.args.push(value);
                }
            });
        }
        self.starts.insert((p, *place), param);
    }

    /// What the first `n` instructions of `b` leave at `place`.
    fn left(&self, b: Block, n: usize, place: &Place) -> Left {
        let f = &*self.f;
        let whole = |k: MemKind| matches!(k, MemKind::I64 | MemKind::F64);
        for &i in f.blocks[b.index()].insts[..n].iter().rev() {
            let (kind, addr, offset, value) = match *f.inst(i) {
                InstData::Load { kind, addr, offset } => (kind, addr, offset, f.results(i)[0]),
                InstData::Store { kind, addr, value, offset } => match f.def_of(value) {
                    // A place that is written as the bits of a number and read as the number.
                    Some(&InstData::Convert { op: ConvOp::Bitcast, arg, .. }) if whole(kind) && whole(place.kind) && kind != place.kind => {
                        (place.kind, addr, offset, arg)
                    }
                    _ => (kind, addr, offset, value),
                },
                InstData::Prefetch { .. } | InstData::TrapIf { .. } => continue,
                InstData::Call { .. } | InstData::CallIndirect { .. } if !f.writes(i).may_touch(place.class) => continue,
                ref d if d.is_pure() || d.is_terminator() => continue,
                _ => return Left::Unknown,
            };
            let flags = f.mem_flags(i);
            let stores = matches!(f.inst(i), InstData::Store { .. });
            if !stores && kind != place.kind {
                continue;
            }
            let cell = f.cell(flags.class);
            let (addr, offset) = memory::address(f, addr, offset, cell);
            if (addr, offset, kind) == (place.addr, place.offset, place.kind) && flags.class == place.class {
                if !stores || store_forwards(f, kind, value) {
                    return Left::Value(f.resolve(value));
                }
                if unsigned(kind).is_some() && f.value_type(value) == kind.ty() {
                    return Left::Part(i);
                }
            }
            if stores && !memory::spares(f, &flags, (addr, offset, kind), (place.addr, place.offset, place.kind, place.class)) {
                return Left::Unknown;
            }
        }
        Left::Same
    }

    /// What a load reads of what `store`, in the block `b`, wrote.
    fn part(&mut self, b: Block, store: Inst) -> Value {
        let InstData::Store { kind, value, .. } = *self.f.inst(store) else { unreachable!("a store") };
        let ty = kind.ty();
        let mask = self.f.make_inst(InstData::Iconst { ty, imm: unsigned(kind).expect("an unsigned part") });
        let mask_value = self.f.results(mask)[0];
        let part = self.f.make_inst(InstData::Binary { op: BinaryOp::Band, args: [value, mask_value] });
        self.inst_block.resize(self.f.insts.len(), Block(u32::MAX));
        for i in [mask, part] {
            self.inst_block[i.index()] = b;
        }
        let insts = &mut self.f.blocks[b.index()].insts;
        let at = insts.iter().position(|&i| i == store).expect("the store is in its block");
        insts.splice(at..at, [mask, part]);
        self.f.results(part)[0]
    }

    fn end(&self, b: Block, place: &Place) -> Left {
        self.left(b, self.f.blocks[b.index()].insts.len(), place)
    }

    /// Whether all ways to `b`, where the load `i` of `place` is, leave a value there; the blocks in front of
    /// loops that have to read it for that.
    fn search(&mut self, b: Block, i: Inst, place: &Place) -> Option<Vec<Block>> {
        // (Nothing tells of a place before there is its address.)
        let made = def_block(self.f, &self.inst_block, place.addr);
        let mut read = Vec::new();
        let mut seen = vec![b];
        let mut next = 0;
        while let Some(&x) = seen.get(next) {
            next += 1;
            if self.starts.contains_key(&(x, *place)) {
                continue;
            }
            if x == self.f.entry() || made == Some(x) || seen.len() > BLOCKS || self.budget == 0 {
                return None;
            }
            self.budget -= 1;
            let head = self.cfg.heads_loop(x);
            for &p in &self.cfg.preds[x.index()] {
                let left = self.end(p, place);
                if matches!(left, Left::Value(_) | Left::Part(_)) {
                    continue;
                }
                if head && !self.cfg.dominates(x, p) && self.reads_ahead(x, p, b, i, place) {
                    if !read.contains(&p) {
                        read.push(p);
                    }
                    continue;
                }
                match left {
                    Left::Same if !seen.contains(&p) => seen.push(p),
                    Left::Same => {}
                    _ => return None,
                }
            }
        }
        Some(read)
    }

    /// Whether the load `i` of the block `b` may run at the end of `p`, which enters the loop at `h`.
    fn reads_ahead(&self, h: Block, p: Block, b: Block, i: Inst, place: &Place) -> bool {
        let f = &*self.f;
        let InstData::Load { addr, .. } = *f.inst(i) else { return false };
        let addr = f.resolve(addr);
        let flags = f.mem_flags(i);
        let there = def_block(f, &self.inst_block, addr).is_some_and(|d| self.cfg.dominates(d, p));
        let jumps = matches!(f.terminator(p).map(|t| f.inst(t)), Some(InstData::Jump { .. }));
        let entering = self.cfg.preds[h.index()].iter().filter(|&&q| !self.cfg.dominates(h, q)).count();
        let lp = self.cfg.natural_loops().iter().find(|l| l.header == h);
        if !there || !jumps || entering != 1 || f.blocks[h.index()].few_trips || !lp.is_some_and(|l| l.blocks.contains(&b)) {
            return false;
        }
        if flags.notrap {
            return true;
        }
        if !flags.is_stable() || self.may_be_nothing(addr) && self.ways_with_address(p, i, place).is_none() {
            return false;
        }
        // No branch on the way may ask anything of what the address is computed from: it was not asked in front
        // of the loop.
        let Some(of) = self.made_of(addr, flags.stable == Stable::Header) else { return false };
        let mut x = b;
        while x != h {
            let Some(d) = self.cfg.idom[x.index()].filter(|&d| d != x) else { return false };
            x = d;
            let asked = match f.terminator(x).map(|t| f.inst(t)) {
                Some(InstData::Jump { .. }) => continue,
                Some(&InstData::Brif { cond, .. }) => self.made_of(cond, false),
                _ => None,
            };
            if asked.is_none_or(|on| on.iter().any(|x| of.iter().any(|y| x.tells_of(y)))) {
                return false;
            }
        }
        true
    }

    /// Whether the address `v` is computed from a zero on one of several ways that meet. Those ways did not
    /// come by what makes it an address, and a branch tells them apart that need not ask anything of `v`.
    fn may_be_nothing(&self, v: Value) -> bool {
        let f = &*self.f;
        let mut all = vec![f.resolve(v)];
        let mut next = 0;
        while let Some(&v) = all.get(next) {
            next += 1;
            let mut from: Vec<Value> = Vec::new();
            match f.values[v.index()].def {
                ValueDef::Result(i, _) if f.inst(i).is_pure() => f.inst(i).for_each_arg(|a| from.push(a)),
                ValueDef::Param(b, k) => {
                    // (What a loop starts with is not another way.)
                    let ways = self.cfg.preds[b.index()].iter().filter(|&&p| !self.cfg.dominates(b, p));
                    for t in ways.filter_map(|&p| f.terminator(p)) {
                        from.extend(f.inst(t).successors().iter().filter(|c| c.block == b).map(|c| c.args[k as usize]));
                    }
                    if from.len() > 1 && from.iter().any(|&a| super::const_of(f, f.resolve(a)) == Some(0)) {
                        return true;
                    }
                }
                _ => {}
            }
            for a in from {
                let a = f.resolve(a);
                if !all.contains(&a) {
                    all.push(a);
                }
            }
            if all.len() > MADE_OF {
                return true;
            }
        }
        false
    }

    /// What `v` is computed and read from, itself a part of that, but for constants; `None` for more than is
    /// looked at. `header`: whether it is the address of a header.
    fn made_of(&self, v: Value, header: bool) -> Option<Vec<Part>> {
        let f = &*self.f;
        let mut all = vec![Part { value: f.resolve(v), loads: 0, class: AliasClass::UNKNOWN, cell: None, header }];
        let mut next = 0;
        while let Some(&part) = all.get(next) {
            next += 1;
            let v = part.value;
            let from = match f.values[v.index()].def {
                ValueDef::Result(i, _) => match *f.inst(i) {
                    InstData::Load { addr, offset, .. } => {
                        let flags = f.mem_flags(i);
                        let size = f.cell(flags.class);
                        let (base, at) = memory::address(f, addr, offset, size);
                        let cell = (size > 1 && f.resolve(base) == f.resolve(addr)).then(|| at.div_euclid(size));
                        Part { loads: (part.loads + 1).min(2), class: flags.class, cell, header: part.header && flags.stable == Stable::Header, ..part }
                    }
                    _ => Part { cell: None, ..part },
                },
                _ => part,
            };
            let mut add = |a: Value| {
                let a = Part { value: f.resolve(a), ..from };
                if super::const_of(f, a.value).is_none() && !all.contains(&a) {
                    all.push(a);
                }
            };
            match f.values[v.index()].def {
                ValueDef::Result(i, _) => f.inst(i).for_each_arg(add),
                ValueDef::Param(b, k) => {
                    for &p in &self.cfg.preds[b.index()] {
                        let to = f.inst(f.terminator(p)?).successors();
                        to.iter().filter(|c| c.block == b).for_each(|c| add(c.args[k as usize]));
                    }
                }
                ValueDef::Alias(_) => {}
            }
            if all.len() > MADE_OF {
                return None;
            }
        }
        Some(all)
    }

    /// The value at `place` where `b` starts, which [`Carry::search`] found that there is.
    fn start(&mut self, b: Block, place: &Place) -> Value {
        if let Some(&v) = self.starts.get(&(b, *place)) {
            return self.f.resolve(v);
        }
        let preds = &self.cfg.preds[b.index()];
        if let [p] = preds[..] {
            let v = self.finish(p, place);
            self.starts.insert((b, *place), v);
            return v;
        }
        let param = self.f.append_block_param(b, place.kind.ty());
        self.starts.insert((b, *place), param);
        for (k, &p) in preds.iter().enumerate() {
            if preds[..k].contains(&p) {
                continue;
            }
            let v = self.finish(p, place);
            let t = self.f.terminator(p).expect("a predecessor ends in a branch");
            self.f.insts[t.index()].for_each_successor_mut(|to| {
                if to.block == b {
                    to.args.push(v);
                }
            });
        }
        param
    }

    fn finish(&mut self, b: Block, place: &Place) -> Value {
        match self.end(b, place) {
            Left::Value(v) => v,
            Left::Part(store) => self.part(b, store),
            _ => self.start(b, place),
        }
    }
}
