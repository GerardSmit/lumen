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

/// A column per observed class whose version can change. Classes with no
/// writers follow identical paths, including joins on edges to the entry.
/// Keep one column for that path so convergence takes the same rounds.
struct Versions {
    column: [u8; CLASSES],
    width: usize,
    rows: Vec<u32>,
}

impl Versions {
    fn new(writes: &[u64]) -> Self {
        let mut active = writes.iter().fold(0, |all, &set| all | set);
        let mut column = [0; CLASSES];
        let mut width = usize::from(active != u64::MAX);
        while active != 0 {
            column[active.trailing_zeros() as usize] = width as u8;
            width += 1;
            active &= active - 1;
        }
        Self { column, width, rows: vec![0; writes.len() * width] }
    }

    fn row(&self, block: Block) -> std::ops::Range<usize> {
        let start = block.index() * self.width;
        start..start + self.width
    }
}

#[test]
fn version_columns_coalesce_only_classes_that_nothing_writes() {
    for active in [0, 1, 1u64 << 63, 1 | (1 << 63), u64::MAX - 1, u64::MAX] {
        let v = Versions::new(&[active & 1, active & !1]);
        assert_eq!(v.width, active.count_ones() as usize + usize::from(active != u64::MAX));
        for (c, &column) in v.column.iter().enumerate() {
            assert!((column as usize) < v.width);
            for (d, &other) in v.column[..c].iter().enumerate() {
                assert_eq!(other == column, active & ((1 << c) | (1 << d)) == 0);
            }
        }
    }
}

/// The classes `inst` writes; bit 0 (memory of no known class) with any.
fn written(func: &Function, inst: Inst) -> u64 {
    let set = match func.inst(inst) {
        InstData::Load { .. } | InstData::Prefetch { .. } | InstData::TrapIf { .. } => return 0,
        InstData::Store { .. } | InstData::Call { .. } | InstData::CallIndirect { .. } => func.writes(inst).0,
        d if d.is_pure() || d.is_terminator() => return 0,
        _ => u64::MAX,
    };
    set | (set != 0) as u64
}

/// The version of class `c` a join at `b` makes, and the one the last write in `b` leaves.
fn joined(b: usize, c: usize) -> u32 {
    (1 + 2 * b * CLASSES + c) as u32
}

fn left(b: usize, c: usize) -> u32 {
    joined(b, c) + CLASSES as u32
}

/// The versions at the start of every block.
fn versions(func: &Function, cfg: &Cfg, writes: &[u64]) -> Option<Versions> {
    let mut at = Versions::new(writes);
    let mut seen = vec![false; func.blocks.len()];
    let mut first = [0; CLASSES];
    let mut other = [0; CLASSES];
    let now = &mut first[..at.width];
    let out = &mut other[..at.width];
    // Those that a way in may tell something new.
    let mut open = vec![true; func.blocks.len()];
    for _ in 0..ROUNDS {
        let mut changed = false;
        for &b in &cfg.rpo {
            if !std::mem::take(&mut open[b.index()]) {
                continue;
            }
            let mut incoming = false;
            for &p in &cfg.preds[b.index()] {
                if !seen[p.index()] {
                    continue;
                }
                let row = if incoming { &mut *out } else { &mut *now };
                row.copy_from_slice(&at.rows[at.row(p)]);
                let mut set = writes[p.index()];
                while set != 0 {
                    let c = at.column[set.trailing_zeros() as usize] as usize;
                    row[c] = left(p.index(), c);
                    set &= set - 1;
                }
                if incoming {
                    for (c, current) in now.iter_mut().enumerate() {
                        if *current != out[c] {
                            *current = joined(b.index(), c);
                        }
                    }
                }
                incoming = true;
            }
            // The function starts with version 0 of everything, also where a loop is entered.
            if !incoming {
                now.fill(0);
            } else if b == func.entry() {
                for (c, current) in now.iter_mut().enumerate() {
                    *current = joined(b.index(), c);
                }
            }
            let range = at.row(b);
            let old = &mut at.rows[range];
            if seen[b.index()] {
                for (c, current) in now.iter_mut().enumerate() {
                    if old[c] == joined(b.index(), c) {
                        *current = old[c];
                    }
                }
            }
            if !seen[b.index()] || old != now {
                old.copy_from_slice(now);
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
    // A call can write all classes. Only the ones read here need versions.
    // written() has already expanded aliases, including unknown memory.
    let mut read = 0u64;
    for &b in &cfg.rpo {
        let mut set = 0;
        for &i in &func.blocks[b.index()].insts {
            if let InstData::Load { .. } = func.inst(i) {
                read |= 1 << func.mem_flags(i).class.clamped().0;
            } else {
                set |= written(func, i);
            }
        }
        writes[b.index()] = set;
    }
    for set in &mut writes {
        *set &= read;
    }
    let Some(mut at) = versions(func, &cfg, &writes) else {
        *cfg_slot = Some(cfg);
        return false;
    };
    use crate::cfg::DomVisit;
    // Versions within a block, which no other block sees.
    let mut fresh = left(func.blocks.len(), CLASSES);
    let mut known: FastMap<Key, Value> = FastMap::default();
    let mut computed = Computed::default();
    let mut log: Vec<Key> = Vec::new();
    let mut removed: Vec<Inst> = Vec::new();
    let mut changed = false;
    // Every class written below has its last position set by the
    // backwards scan of this block. Other entries are never consulted.
    let mut last = [usize::MAX; CLASSES];
    let mut walk = cfg.dom_walk::<usize>();
    while let Some(step) = walk.next() {
        let b = match step {
            DomVisit::Enter(b) => b,
            DomVisit::Leave(mark) => {
                for k in log.drain(mark..) {
                    known.remove(&k);
                }
                continue;
            }
        };
        let mark = log.len();
        // The fixed point is complete. Each row is consumed exactly once.
        let range = at.row(b);
        let now = &mut at.rows[range];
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
            let mut set = written(func, inst) & read;
            while set != 0 {
                let c = set.trailing_zeros() as usize;
                let column = at.column[c] as usize;
                now[column] = if last[c] == k { left(b.index(), column) } else { fresh };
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
            let key = if flags.readonly {
                (addr, offset, kind, u8::MAX, 0)
            } else {
                (addr, offset, kind, class, now[at.column[class as usize] as usize])
            };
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
                let wide = memory::WIDE.iter().copied().filter(|&k| k != kind)
                    .find_map(|k| known.get(&(key.0, key.1, k, key.3, key.4)).map(|&v| (k, v)));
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
        if log.len() != mark {
            walk.save(mark);
        }
    }
    func.resolve_aliases();
    *cfg_slot = Some(cfg);
    changed
}
