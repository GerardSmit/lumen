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
}

impl Part {
    /// Whether a branch on what `self` is a part of may say what kind of address `other` is a part of. All that
    /// is asked of the address itself does. Of where that was read from, only what lies next to it, like a tag,
    /// which is memory of the same class: not what is found through another address there.
    fn tells_of(&self, other: &Part) -> bool {
        let apart = self.class.is_known() && other.class.is_known() && !self.class.may_alias(other.class);
        self.value == other.value && (self.loads == 0 || other.loads == 0 || self.loads == 1 && !apart)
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
                c.f.blocks[b.index()].insts.remove(k);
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
            Left::Unknown => return None,
            Left::Same => {}
        }
        let read = self.search(b, i, &place)?;
        for p in read {
            let new = self.f.make_inst(self.f.inst(i).clone());
            self.f.copy_inst_meta(i, new);
            self.inst_block.resize(self.f.insts.len(), Block(u32::MAX));
            self.inst_block[new.index()] = p;
            let at = self.f.blocks[p.index()].insts.len() - 1;
            self.f.blocks[p.index()].insts.insert(at, new);
        }
        Some(self.start(b, &place))
    }

    /// What the first `n` instructions of `b` leave at `place`.
    fn left(&self, b: Block, n: usize, place: &Place) -> Left {
        let f = &*self.f;
        for &i in f.blocks[b.index()].insts[..n].iter().rev() {
            let (kind, addr, offset, value) = match *f.inst(i) {
                InstData::Load { kind, addr, offset } => (kind, addr, offset, f.results(i)[0]),
                InstData::Store { kind, addr, value, offset } => (kind, addr, offset, value),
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
            if (addr, offset, kind) == (place.addr, place.offset, place.kind) && flags.class == place.class && (!stores || store_forwards(f, kind, value)) {
                return Left::Value(f.resolve(value));
            }
            if stores && !memory::spares(f, &flags, (addr, offset, kind), (place.addr, place.offset, place.kind, place.class)) {
                return Left::Unknown;
            }
        }
        Left::Same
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
                if matches!(left, Left::Value(_)) {
                    continue;
                }
                if head && !self.cfg.dominates(x, p) && self.reads_ahead(x, p, b, i) {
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
    fn reads_ahead(&self, h: Block, p: Block, b: Block, i: Inst) -> bool {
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
        if !flags.stable {
            return false;
        }
        // No branch on the way may ask anything of what the address is computed from: it was not asked in front
        // of the loop.
        let Some(of) = self.made_of(addr) else { return false };
        let mut x = b;
        while x != h {
            let Some(d) = self.cfg.idom[x.index()].filter(|&d| d != x) else { return false };
            x = d;
            let asked = match f.terminator(x).map(|t| f.inst(t)) {
                Some(InstData::Jump { .. }) => continue,
                Some(&InstData::Brif { cond, .. }) => self.made_of(cond),
                _ => None,
            };
            if asked.is_none_or(|on| on.iter().any(|x| of.iter().any(|y| x.tells_of(y)))) {
                return false;
            }
        }
        true
    }

    /// What `v` is computed and read from, itself a part of that, but for constants; `None` for more than is
    /// looked at.
    fn made_of(&self, v: Value) -> Option<Vec<Part>> {
        let f = &*self.f;
        let mut all = vec![Part { value: f.resolve(v), loads: 0, class: AliasClass::UNKNOWN }];
        let mut next = 0;
        while let Some(&part) = all.get(next) {
            next += 1;
            let v = part.value;
            let (loads, class) = match f.values[v.index()].def {
                ValueDef::Result(i, _) if matches!(f.inst(i), InstData::Load { .. }) => ((part.loads + 1).min(2), f.mem_flags(i).class),
                _ => (part.loads, part.class),
            };
            let mut add = |a: Value| {
                let a = Part { value: f.resolve(a), loads, class };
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
            _ => self.start(b, place),
        }
    }
}
