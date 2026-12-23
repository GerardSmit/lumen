//! Loads of what a load or store that dominates them left in a value, across joins and loops.
//!
//! Every write gives the memory of the classes it may touch a new version, and so does a join (or
//! a loop entry) whose ways in differ. Two loads of one address and version read the same. Unlike
//! `forward_loads` this does not look at the address of a write, only at its class. An address that is
//! computed from what one of these loads reads is the same as one computed from the value it left, so that
//! all of a chain of fields goes at once.

use super::{const_of, memory, store_forwards};
use crate::cfg::Cfg;
use crate::ir::*;
use lumen_common::fasthash::FastMap;

const CLASSES: usize = AliasClass::LAST as usize + 1;
/// Rounds the versions get to settle in.
const ROUNDS: usize = 12;

type Versions = [u32; CLASSES];

/// The classes `inst` writes; bit 0 (memory of no known class) with any.
fn written(func: &Function, inst: Inst) -> u32 {
    let set = match func.inst(inst) {
        InstData::Load { .. } | InstData::Prefetch { .. } | InstData::TrapIf { .. } => return 0,
        InstData::Store { .. } | InstData::Call { .. } | InstData::CallIndirect { .. } => func.writes(inst).0,
        d if d.is_pure() || d.is_terminator() => return 0,
        _ => u32::MAX,
    };
    set | (set != 0) as u32
}

/// The version of class `c` a join at `b` makes, and the one the last write in `b` leaves.
fn joined(b: usize, c: usize) -> u32 {
    (1 + 2 * b * CLASSES + c) as u32
}

fn left(b: usize, c: usize) -> u32 {
    joined(b, c) + CLASSES as u32
}

/// The versions at the start of every block.
fn versions(func: &Function, cfg: &Cfg, writes: &[u32]) -> Option<Vec<Versions>> {
    let mut at = vec![[0; CLASSES]; func.blocks.len()];
    let mut seen = vec![false; func.blocks.len()];
    // Those that a way in may tell something new.
    let mut open = vec![true; func.blocks.len()];
    for _ in 0..ROUNDS {
        let mut changed = false;
        for &b in &cfg.rpo {
            if !std::mem::take(&mut open[b.index()]) {
                continue;
            }
            let mut now: Option<Versions> = None;
            for &p in &cfg.preds[b.index()] {
                if !seen[p.index()] {
                    continue;
                }
                let mut out = at[p.index()];
                let mut set = writes[p.index()];
                while set != 0 {
                    let c = set.trailing_zeros() as usize;
                    out[c] = left(p.index(), c);
                    set &= set - 1;
                }
                match &mut now {
                    None => now = Some(out),
                    Some(now) => {
                        for c in 0..CLASSES {
                            if now[c] != out[c] {
                                now[c] = joined(b.index(), c);
                            }
                        }
                    }
                }
            }
            // The function starts with version 0 of everything, also where a loop is entered.
            let mut now = match now {
                Some(now) if b != func.entry() => now,
                Some(_) => std::array::from_fn(|c| joined(b.index(), c)),
                None => [0; CLASSES],
            };
            if seen[b.index()] {
                for c in 0..CLASSES {
                    if at[b.index()][c] == joined(b.index(), c) {
                        now[c] = joined(b.index(), c);
                    }
                }
            }
            if !seen[b.index()] || at[b.index()] != now {
                at[b.index()] = now;
                seen[b.index()] = true;
                changed = true;
                for &s in &cfg.succs[b.index()] {
                    open[s.index()] = true;
                }
            }
        }
        if !changed {
            return Some(at);
        }
    }
    None
}

type Key = (Value, i64, MemKind, u8, u32);

/// How deep the computation of an address is looked into.
const DEPTH: u32 = 4;

/// Addresses by how they are computed: two are the same once the pass finds that what they are computed
/// from is.
#[derive(Default)]
struct Computed(FastMap<(BinaryOp, Value, Result<u64, Value>), Value>);

impl Computed {
    /// The first of the values that are computed like `v`. It need not be known where `v` is.
    fn first(&mut self, f: &Function, v: Value, depth: u32) -> Value {
        let v = f.resolve(v);
        let ValueDef::Result(i, 0) = f.values[v.index()].def else { return v };
        let InstData::Binary { op, args: [a, b] } = *f.inst(i) else { return v };
        if depth == 0 || !f.value_type(v).is_int() {
            return v;
        }
        let a = self.first(f, a, depth - 1);
        let b = const_of(f, b).ok_or_else(|| self.first(f, b, depth - 1));
        *self.0.entry((op, a, b)).or_insert(v)
    }
}

pub(super) fn reload(func: &mut Function, cfg_slot: &mut Option<Cfg>) -> bool {
    if !func.layout.iter().any(|b| func.blocks[b.index()].insts.iter().any(|&i| matches!(func.inst(i), InstData::Load { .. }))) {
        return false;
    }
    let cfg = cfg_slot.take().unwrap_or_else(|| Cfg::new(func));
    let mut writes = vec![0; func.blocks.len()];
    for &b in &cfg.rpo {
        writes[b.index()] = func.blocks[b.index()].insts.iter().fold(0, |set, &i| set | written(func, i));
    }
    let Some(at) = versions(func, &cfg, &writes) else {
        *cfg_slot = Some(cfg);
        return false;
    };
    let children = cfg.cached_dom_children();
    // Versions within a block, which no other block sees.
    let mut fresh = left(func.blocks.len(), CLASSES);
    let mut known: FastMap<Key, Value> = FastMap::default();
    let mut computed = Computed::default();
    let mut log: Vec<Key> = Vec::new();
    let mut removed: Vec<Inst> = Vec::new();
    let mut changed = false;
    enum Step {
        Enter(Block),
        Leave(usize),
    }
    let mut stack = vec![Step::Enter(func.entry())];
    while let Some(step) = stack.pop() {
        let b = match step {
            Step::Enter(b) => b,
            Step::Leave(mark) => {
                for k in log.drain(mark..) {
                    known.remove(&k);
                }
                continue;
            }
        };
        stack.push(Step::Leave(log.len()));
        let mut now = at[b.index()];
        let mut last = [usize::MAX; CLASSES];
        let mut left_to_find = writes[b.index()];
        let insts = &func.blocks[b.index()].insts;
        for (k, &i) in insts.iter().enumerate().rev() {
            if left_to_find == 0 {
                break;
            }
            let mut set = written(func, i) & left_to_find;
            left_to_find &= !set;
            while set != 0 {
                last[set.trailing_zeros() as usize] = k;
                set &= set - 1;
            }
        }
        removed.clear();
        for k in 0..func.blocks[b.index()].insts.len() {
            let inst = func.blocks[b.index()].insts[k];
            let mut set = written(func, inst);
            while set != 0 {
                let c = set.trailing_zeros() as usize;
                now[c] = if last[c] == k { left(b.index(), c) } else { fresh };
                set &= set - 1;
            }
            fresh += 1;
            let (kind, addr, offset) = match *func.inst(inst) {
                InstData::Load { kind, addr, offset } | InstData::Store { kind, addr, offset, .. } => (kind, addr, offset),
                _ => continue,
            };
            let flags = func.mem_flags(inst);
            let (addr, offset) = memory::address(func, addr, offset, func.cell(flags.class));
            let addr = computed.first(func, addr, DEPTH);
            let class = flags.class.clamped().0;
            let key = if flags.readonly { (addr, offset, kind, u8::MAX, 0) } else { (addr, offset, kind, class, now[class as usize]) };
            if let InstData::Store { value, .. } = *func.inst(inst) {
                let value = func.resolve(value);
                if !flags.readonly && store_forwards(func, kind, value) && known.insert(key, value).is_none() {
                    log.push(key);
                }
                continue;
            }
            let result = func.results(inst)[0];
            if let Some(&v) = known.get(&key) {
                let v = func.resolve(v);
                func.replace_uses(result, v);
                removed.push(inst);
                changed = true;
            } else {
                let wide = memory::WIDE.iter().find_map(|&k| known.get(&(key.0, key.1, k, key.3, key.4)).map(|&v| (k, v)));
                if let Some(v) = wide.and_then(|(held, value)| memory::narrowed(func, inst, kind, (held, value), 0)) {
                    if v != result {
                        func.replace_uses(result, v);
                        removed.push(inst);
                    }
                    changed = true;
                    continue;
                }
                known.insert(key, result);
                log.push(key);
            }
        }
        super::remove_in_order(&mut func.blocks[b.index()].insts, &removed);
        for &c in children[b.index()].iter().rev() {
            stack.push(Step::Enter(c));
        }
    }
    func.resolve_aliases();
    *cfg_slot = Some(cfg);
    changed
}
