//! Linear-scan register allocation over [`VCode`].
//!
//! Each virtual register gets one location for its whole lifetime — a physical register or a
//! stack slot — which is RyuJIT's single-def spill rule applied to SSA (docs/jit-notes/lsra.md):
//! a spilled value is stored once at its def and reloaded (or used from memory) at each use, and
//! no edge ever needs resolution moves except for block parameters, which the emitter handles as
//! parallel moves at the jump.
//!
//! Lifetimes are the ranges of positions of the linear block order in which the value is live, one
//! per run of blocks, so loop-carried values keep their register through the whole loop. Registers overwritten by an instruction (clobbers, and
//! every fixed-register operand) block the ranges of values live across it; that is how values
//! live across calls end up in callee-saved registers or on the stack.
//!
//! Selection follows the RyuJIT order in simplified form: the hinted register (move source,
//! fixed operand) if free, then the allocation order (caller-saved first). When nothing is free, a
//! value takes the register of values that are together used less often than it is (a use counts
//! as often as its block runs, see [`crate::cfg::frequencies`]), or of ones that are used less often for the
//! time they are live: one register serves many short values of a loop. Values that lose their
//! register look for another one. What has none in the end goes to the stack, and gets
//! registers for parts of its life ([`split`]), on targets whose emitter knows of them.

use crate::machinst::*;

mod check;
pub mod split;
use split::{Edits, Piece};

/// A target's allocatable registers.
pub struct RegInfo {
    /// Allocation order per class (index by `RegClass as usize`): caller-saved first.
    pub order: [Vec<PReg>; 2],
    pub callee_saved: RegSet,
    /// The emitter knows of [`Allocation::pieces`] and [`Allocation::edits`].
    pub split: bool,
}

pub struct Allocation {
    pub locs: Vec<Loc>,
    pub num_slots: u32,
    /// Callee-saved registers the function must preserve.
    pub used_callee_saved: RegSet,
    /// Calls in cold blocks (instruction index, sorted) and the registers holding values live
    /// across each that the call overwrites: the emitter stores register k of the list to
    /// spill slot save_slots + k before the call and reloads it after.
    pub call_saves: Vec<(u32, Vec<PReg>)>,
    /// The first spill slot of the call save area.
    pub save_slots: u32,
    /// Where spilled values are in registers, by value: `pieces[of[v]..of[v + 1]]`, in order.
    pieces: Vec<Piece>,
    of: Vec<u32>,
    /// The moves that takes.
    pub edits: Edits,
}

impl Allocation {
    pub fn loc(&self, v: VReg) -> Loc {
        self.locs[v.index()]
    }

    /// Where the instruction `inst` finds `v`, or leaves it.
    pub fn loc_at(&self, v: VReg, inst: usize) -> Loc {
        let home = self.locs[v.index()];
        let Some(&[from, to]) = self.of.get(v.index()..v.index() + 2) else { return home };
        let list = &self.pieces[from as usize..to as usize];
        let k = list.partition_point(|p| p.end < use_pos(inst));
        list.get(k).filter(|p| p.start <= def_pos(inst)).map_or(home, |p| Loc::Reg(p.reg))
    }

    fn pieces_of(&self, v: VReg) -> &[Piece] {
        self.of.get(v.index()..v.index() + 2).map_or(&[], |r| &self.pieces[r[0] as usize..r[1] as usize])
    }

    /// Where a jump leaves the block parameter `v`.
    pub fn entry_loc(&self, v: VReg) -> Loc {
        self.edits.param(v).map_or(self.locs[v.index()], Loc::Reg)
    }

    /// Whether nothing before the gate of `code` is in one of the registers `saved`.
    pub(crate) fn leaves_alone<I: MachInst>(&self, code: &VCode<I>, saved: RegSet) -> bool {
        let free = |l: Loc| !matches!(l, Loc::Reg(r) if saved.contains(r));
        let edits = &self.edits;
        let mut ops = Vec::new();
        (0..code.blocks.len()).filter(|&b| code.before[b]).all(|b| {
            let block = &code.blocks[b];
            // The moves in the gate itself come behind its saves.
            let last = code.gate == Some(b);
            block.params.iter().all(|&p| free(self.entry_loc(p)))
                && (last || edits.start(b).iter().all(|m| free(m.1.dst)))
                && (last || block.succs.iter().all(|&s| edits.edge(b, s).iter().all(|m| free(m.1.dst))))
                && (block.start..block.end).all(|i| {
                    ops.clear();
                    code.insts[i].operands(&mut ops);
                    let moves = || edits.before(i).iter().chain(edits.after(i)).chain(edits.jump(i));
                    ops.iter().all(|o| free(self.loc_at(o.vreg, i))) && (last || moves().all(|m| free(m.1.dst)))
                })
        })
    }

    /// Where a branch to each block ends up: past the blocks that do nothing but go on to another one.
    pub(crate) fn destinations<I: MachInst>(&self, code: &VCode<I>) -> Vec<usize> {
        let still = |from: Loc, to: Loc| to == Loc::None || to == from;
        let hop = |b: usize| {
            if code.gate == Some(b) {
                return None;
            }
            let block = &code.blocks[b];
            let edits = &self.edits;
            let moves = |i: usize| !edits.before(i).is_empty() || !edits.after(i).is_empty() || !edits.jump(i).is_empty();
            if !edits.start(b).is_empty() || (block.start..block.end).any(moves) {
                return None;
            }
            let (last, before) = code.insts[block.start..block.end].split_last()?;
            let (target, args) = last.jump_args()?;
            let empty = before.iter().enumerate().all(|(k, i)| i.as_move().is_some_and(|(to, from)| still(self.loc_at(from, block.start + k), self.loc_at(to, block.start + k))))
                && args.iter().zip(&code.blocks[target].params).all(|(&a, &p)| still(self.loc_at(a, block.end - 1), self.entry_loc(p)));
            empty.then_some(target)
        };
        let past = |b: usize| {
            let mut t = b;
            for _ in 0..code.blocks.len() {
                match hop(t) {
                    Some(n) if n != b => t = n,
                    _ => break,
                }
            }
            // A cycle of empty blocks (an empty infinite loop) stays as it is.
            if hop(t).is_some() { b } else { t }
        };
        (0..code.blocks.len()).map(past).collect()
    }
}

fn class_index(c: RegClass) -> usize {
    match c {
        RegClass::Int => 0,
        RegClass::Float => 1,
    }
}

/// Instruction `i`'s use and def positions.
fn use_pos(i: usize) -> u32 {
    2 * i as u32
}
fn def_pos(i: usize) -> u32 {
    2 * i as u32 + 1
}

/// `pairs` grouped by key (`0..n`) into one allocation, each group in input order.
struct Groups<T> {
    offsets: Vec<u32>,
    items: Vec<T>,
}

impl<T: Copy + Default> Groups<T> {
    fn new(n: usize, pairs: &[(u32, T)]) -> Groups<T> {
        let mut offsets = vec![0u32; n + 1];
        for &(k, _) in pairs {
            offsets[k as usize + 1] += 1;
        }
        for i in 0..n {
            offsets[i + 1] += offsets[i];
        }
        let mut items = vec![T::default(); pairs.len()];
        let mut next = offsets.clone();
        for &(k, t) in pairs {
            items[next[k as usize] as usize] = t;
            next[k as usize] += 1;
        }
        Groups { offsets, items }
    }

    #[inline]
    fn of(&self, k: usize) -> &[T] {
        &self.items[self.offsets[k] as usize..self.offsets[k + 1] as usize]
    }
}

/// The most segments of a value that are looked for one by one to take it out of its register.
const FEW_SEGMENTS: usize = 8;
const NONE: u32 = u32::MAX;

/// The values met in the current pass over some.
struct Seen {
    pass: u32,
    /// The last pass each was met in.
    last: Vec<u32>,
}

impl Seen {
    fn start(&mut self) {
        self.pass += 1;
    }

    /// Whether this is the first time `v` is met.
    fn insert(&mut self, v: u32) -> bool {
        std::mem::replace(&mut self.last[v as usize], self.pass) != self.pass
    }

    fn contains(&self, v: u32) -> bool {
        self.last[v as usize] == self.pass
    }
}

/// What a use of a value of [`VCode::cheap`] counts next to one of another value.
const CHEAP: f64 = 0.25;
/// How often a value that lost its register may look for another one.
const MAX_LOST: u8 = 4;
/// Rounds of values changing to the registers of those they are moved from and to.
const REJOIN: usize = 3;

pub fn allocate<I: MachInst>(code: &VCode<I>, info: &RegInfo) -> Allocation {
    let nv = code.vreg_class.len();
    let nb = code.blocks.len();

    // ----- per-block gen/kill and liveness -----
    // Upward-exposed uses (gen) and defs (kill) per block, as (block, value) pairs in block
    // order. Only a value in some block's gen can be live into (and so out of) any block:
    // liveness is solved over those "global" values alone (most values are block-local).
    // Every instruction's operands are collected once and read again below.
    let mut ops: Vec<Operand> = Vec::with_capacity(code.insts.len() * 3);
    let mut op_start: Vec<u32> = Vec::with_capacity(code.insts.len() + 1);
    let mut gen_pairs: Vec<(u32, u32)> = Vec::new();
    let mut kill_pairs: Vec<(u32, u32)> = Vec::new();
    let mut kill_at = vec![NONE; nv];
    let mut gen_at = vec![NONE; nv];
    for (bi, b) in code.blocks.iter().enumerate() {
        let bu = bi as u32;
        for &p in &b.params {
            if kill_at[p.index()] != bu {
                kill_at[p.index()] = bu;
                kill_pairs.push((bu, p.0));
            }
        }
        for i in b.start..b.end {
            debug_assert_eq!(op_start.len(), i);
            op_start.push(ops.len() as u32);
            let first = ops.len();
            code.insts[i].operands(&mut ops);
            let these = &ops[first..];
            for o in these {
                let v = o.vreg.index();
                if o.kind != OperandKind::Def && kill_at[v] != bu && gen_at[v] != bu {
                    gen_at[v] = bu;
                    gen_pairs.push((bu, o.vreg.0));
                }
            }
            for o in these {
                let v = o.vreg.index();
                if o.kind != OperandKind::Use && kill_at[v] != bu {
                    kill_at[v] = bu;
                    kill_pairs.push((bu, o.vreg.0));
                }
            }
        }
    }
    op_start.push(ops.len() as u32);
    drop((kill_at, gen_at));
    // Liveness per global value by path exploration: from each block where it is upward-exposed,
    // walk predecessors (live out of each) until a block that defines it. Linear in the total
    // size of the live ranges, where dense per-block bitsets were blocks x globals per pass.
    let mut pred_pairs: Vec<(u32, u32)> = Vec::new();
    for (bi, b) in code.blocks.iter().enumerate() {
        for &s in &b.succs {
            pred_pairs.push((s as u32, bi as u32));
        }
    }
    let preds = Groups::new(nb, &pred_pairs);
    drop(pred_pairs);
    let mut is_global = vec![false; nv];
    let mut globals: Vec<u32> = Vec::new();
    for &(_, v) in &gen_pairs {
        if !std::mem::replace(&mut is_global[v as usize], true) {
            globals.push(v);
        }
    }
    let gen_of = Groups::new(
        nv,
        &gen_pairs.iter().map(|&(b, v)| (v, b)).collect::<Vec<_>>(),
    );
    let kill_of = Groups::new(
        nv,
        &kill_pairs
            .iter()
            .filter(|&&(_, v)| is_global[v as usize])
            .map(|&(b, v)| (v, b))
            .collect::<Vec<_>>(),
    );
    drop((gen_pairs, kill_pairs, is_global));
    let mut live_in_pairs: Vec<(u32, u32)> = Vec::new();
    let mut live_out_pairs: Vec<(u32, u32)> = Vec::new();
    // `mark[b] == stamp` flags for the value being walked (one stamp per value).
    let (mut in_mark, mut out_mark) = (vec![0u32; nb], vec![0u32; nb]);
    let mut kill_mark = vec![0u32; nb];
    let mut work: Vec<u32> = Vec::new();
    for (gi, &v) in globals.iter().enumerate() {
        let stamp = gi as u32 + 1;
        for &b in kill_of.of(v as usize) {
            kill_mark[b as usize] = stamp;
        }
        for &b in gen_of.of(v as usize) {
            if in_mark[b as usize] != stamp {
                in_mark[b as usize] = stamp;
                live_in_pairs.push((b, v));
                work.push(b);
            }
        }
        while let Some(b) = work.pop() {
            for &p in preds.of(b as usize) {
                let pi = p as usize;
                if out_mark[pi] == stamp {
                    continue;
                }
                out_mark[pi] = stamp;
                live_out_pairs.push((p, v));
                if kill_mark[pi] != stamp && in_mark[pi] != stamp {
                    in_mark[pi] = stamp;
                    live_in_pairs.push((p, v));
                    work.push(p);
                }
            }
        }
    }
    let live_in = Groups::new(nb, &live_in_pairs);
    let live_out = Groups::new(nb, &live_out_pairs);
    drop((gen_of, kill_of, preds, in_mark, out_mark, kill_mark));
    drop((live_in_pairs, live_out_pairs));

    // ----- intervals: per-block live segments (lifetime holes) -----
    // Segments per value as linked entries (value-order is block order, so each list arrives
    // sorted; adjacent ones merge), flattened once complete.
    let mut seg_head = vec![NONE; nv];
    let mut seg_tail = vec![NONE; nv];
    let mut seg_pool: Vec<(u32, u32, u32)> = Vec::with_capacity(nv + nv / 2);
    let mut weight = vec![0f64; nv];
    // How long each value is live: positions, by how often they run.
    let mut length = vec![0f64; nv];
    let mut hint: Vec<Option<PReg>> = vec![None; nv];
    // Values that want to share a register: copy source/destination, jump argument/parameter.
    let mut related_pairs: Vec<(u32, (VReg, f32))> = Vec::new();
    // Those that rather do not: when a jump gives the parameter `p` a new value and its old one to `q`, a new
    // one in the register of `q` would have to change places with it.
    let mut apart_pairs: Vec<(u32, (VReg, f32))> = Vec::new();
    let mut place_of = vec![0u32; nv];
    for b in &code.blocks {
        for (k, p) in b.params.iter().enumerate() {
            place_of[p.index()] = k as u32;
        }
    }
    // Clobber positions per physical register (sorted, since instructions are visited in order).
    let mut clobbers: Vec<Vec<u32>> = vec![Vec::new(); 64];
    // Cold calls whose clobbers are saved around them instead: (instruction, clobbers).
    let mut cold_calls: Vec<(u32, RegSet)> = Vec::new();
    // Per block: the (lo, hi) of each value touched in it, then flushed into the segments.
    let mut lo = vec![u32::MAX; nv];
    let mut hi = vec![0u32; nv];
    let mut touched: Vec<VReg> = Vec::new();
    let touch = |v: VReg, p: u32, lo: &mut Vec<u32>, hi: &mut Vec<u32>, t: &mut Vec<VReg>| {
        if lo[v.index()] == u32::MAX {
            t.push(v);
        }
        lo[v.index()] = lo[v.index()].min(p);
        hi[v.index()] = hi[v.index()].max(p);
    };
    for (bi, b) in code.blocks.iter().enumerate() {
        let w = b.often;
        let entry = use_pos(b.start);
        let exit = def_pos(b.end - 1);
        for &p in &b.params {
            touch(p, entry, &mut lo, &mut hi, &mut touched);
            weight[p.index()] += w;
        }
        for (set, pos) in [(live_in.of(bi), entry), (live_out.of(bi), exit)] {
            for &v in set {
                touch(VReg(v), pos, &mut lo, &mut hi, &mut touched);
            }
        }
        for i in b.start..b.end {
            let inst = &code.insts[i];
            let mut clob = inst.clobbers();
            if b.cold && inst.is_call() {
                cold_calls.push((i as u32, clob));
                clob = RegSet::EMPTY;
            }
            for o in &ops[op_start[i] as usize..op_start[i + 1] as usize] {
                let v = o.vreg;
                weight[v.index()] += w;
                match o.kind {
                    OperandKind::Use => {
                        let p = if o.late { def_pos(i) } else { use_pos(i) };
                        touch(v, p, &mut lo, &mut hi, &mut touched);
                    }
                    OperandKind::Def => touch(v, def_pos(i), &mut lo, &mut hi, &mut touched),
                    OperandKind::Mod => {
                        touch(v, use_pos(i), &mut lo, &mut hi, &mut touched);
                        touch(v, def_pos(i), &mut lo, &mut hi, &mut touched);
                    }
                }
                if let Constraint::Fixed(r) = o.constraint {
                    clob.insert(r);
                    hint[v.index()].get_or_insert(r);
                }
            }
            if let Some((dst, src)) = inst.as_move() {
                related_pairs.push((dst.0, (src, w as f32)));
                related_pairs.push((src.0, (dst, w as f32)));
            }
            if let Some((t, args)) = inst.jump_args() {
                let params = &code.blocks[t].params;
                for (&a, &p) in args.iter().zip(params) {
                    related_pairs.push((a.0, (p, w as f32)));
                    related_pairs.push((p.0, (a, w as f32)));
                    let k = place_of[a.index()] as usize;
                    if a != p && params.get(k) == Some(&a) && args[k] != a {
                        apart_pairs.push((args[k].0, (p, w as f32)));
                        apart_pairs.push((p.0, (args[k], w as f32)));
                    }
                }
            }
            for r in clob.iter() {
                clobbers[r.bit() as usize].push(def_pos(i));
            }
            if code.gate.is_some() && code.before[bi] {
                for r in info.callee_saved.iter() {
                    clobbers[r.bit() as usize].extend([use_pos(i), def_pos(i)]);
                }
            }
        }
        for v in touched.drain(..) {
            let vi = v.index();
            let (l, h) = (lo[vi], hi[vi]);
            length[vi] += (h - l + 1) as f64 * w;
            let tail = seg_tail[vi];
            if tail != NONE && seg_pool[tail as usize].1 + 1 >= l {
                let last = &mut seg_pool[tail as usize];
                last.1 = last.1.max(h);
            } else {
                let at = seg_pool.len() as u32;
                seg_pool.push((l, h, NONE));
                if tail == NONE {
                    seg_head[vi] = at;
                } else {
                    seg_pool[tail as usize].2 = at;
                }
                seg_tail[vi] = at;
            }
            lo[vi] = u32::MAX;
            hi[vi] = 0;
        }
    }
    drop((live_in, live_out));
    let related = Groups::new(nv, &related_pairs);
    let apart = Groups::new(nv, &apart_pairs);
    drop((related_pairs, apart_pairs, place_of));
    let mut seg_offsets = Vec::with_capacity(nv + 1);
    let mut seg_items: Vec<(u32, u32)> = Vec::with_capacity(seg_pool.len());
    for &head in &seg_head {
        seg_offsets.push(seg_items.len() as u32);
        let mut at = head;
        while at != NONE {
            let (l, h, next) = seg_pool[at as usize];
            seg_items.push((l, h));
            at = next;
        }
    }
    seg_offsets.push(seg_items.len() as u32);
    drop((seg_head, seg_tail, seg_pool));
    let segs = |v: usize| &seg_items[seg_offsets[v] as usize..seg_offsets[v + 1] as usize];
    for v in &code.cheap {
        weight[v.index()] *= CHEAP;
    }
    // Spill weight per position covered: a short value is costly to spill and frees little.
    let density: Vec<f64> = weight.iter().zip(&length).map(|(w, l)| w / l.max(f64::MIN_POSITIVE)).collect();

    // Values by first position (ties by number): a counting sort over the positions.
    let order: Vec<usize> = {
        let positions = 2 * code.insts.len() + 2;
        let mut count = vec![0u32; positions + 1];
        let mut n = 0;
        for v in 0..nv {
            if !segs(v).is_empty() {
                count[segs(v)[0].0 as usize + 1] += 1;
                n += 1;
            }
        }
        for i in 0..positions {
            count[i + 1] += count[i];
        }
        let mut order = vec![0usize; n];
        for v in 0..nv {
            if !segs(v).is_empty() {
                let at = &mut count[segs(v)[0].0 as usize];
                order[*at as usize] = v;
                *at += 1;
            }
        }
        order
    };

    // Registers a call clobbers all share one position list: look each distinct list up once
    // per value.
    let clobber_class: Vec<u8> = (0..64)
        .map(|r| (0..=r).find(|&q| clobbers[q] == clobbers[r]).unwrap() as u8)
        .collect();
    let clobber_memo: [std::cell::Cell<(u32, bool)>; 64] =
        [const { std::cell::Cell::new((0, false)) }; 64];
    // Whether register `r` is overwritten strictly inside `(s, e]` of one of `v`'s segments.
    let clobbered = |r: PReg, v: usize| -> bool {
        let class = clobber_class[r.bit() as usize] as usize;
        let (stamp, known) = clobber_memo[class].get();
        if stamp == v as u32 + 1 {
            return known;
        }
        let list = &clobbers[class];
        let hit = segs(v).iter().any(|&(s, e)| {
            let i = list.partition_point(|&p| p <= s);
            i < list.len() && list[i] <= e
        });
        clobber_memo[class].set((v as u32 + 1, hit));
        hit
    };
    // Whether any of register `r`'s segments overlaps value `v`.
    let overlaps = |assigned: &[Vec<(u32, u32, u32)>], r: PReg, v: usize| -> bool {
        let list = &assigned[r.bit() as usize];
        segs(v).iter().any(|&(s, e)| {
            let i = list.partition_point(|x| x.1 < s);
            i < list.len() && list[i].0 <= e
        })
    };
    // Owners of register `r`'s segments that overlap value `v`, how often they are used together, and
    // the greatest of their densities; `None` when they are used more than `most` and one is denser
    // than `dense`.
    let overlapping = |assigned: &[Vec<(u32, u32, u32)>], r: PReg, v: usize, most: f64, dense: f64, out: &mut Vec<u32>, seen: &mut Seen| -> Option<f64> {
        let list = &assigned[r.bit() as usize];
        out.clear();
        seen.start();
        let (mut sum, mut top) = (0.0, 0.0f64);
        for &(s, e) in segs(v) {
            let mut i = list.partition_point(|x| x.1 < s);
            while i < list.len() && list[i].0 <= e {
                let o = list[i].2;
                if seen.insert(o) {
                    out.push(o);
                    sum += weight[o as usize];
                    top = top.max(density[o as usize]);
                    if sum >= most && top >= dense {
                        return None;
                    }
                }
                i += 1;
            }
        }
        Some(sum)
    };

    // ----- allocation: greedy over values in start order, then those that lost their register;
    // registers hold disjoint segments -----
    let mut locs = vec![Loc::None; nv];
    let mut used_callee_saved = RegSet::EMPTY;
    let allowed = [RegSet::of(&info.order[0]), RegSet::of(&info.order[1])];
    // Segments assigned to each physical register, sorted and disjoint: (start, end, vreg).
    let mut assigned: Vec<Vec<(u32, u32, u32)>> = vec![Vec::new(); 64];
    let mut queue: std::collections::VecDeque<u32> = order.iter().map(|&v| v as u32).collect();
    let mut lost = vec![0u8; nv];
    let mut spilled: Vec<u32> = Vec::new();
    let (mut owners, mut fewest) = (Vec::new(), Vec::new());
    let mut seen = Seen { pass: 0, last: vec![0; nv] };
    let mut last = false;
    loop {
        let Some(v) = queue.pop_front() else {
            // Registers may have become free since these were looked at.
            if std::mem::replace(&mut last, true) || spilled.is_empty() {
                break;
            }
            spilled.sort_by(|&a, &b| weight[b as usize].total_cmp(&weight[a as usize]).then(a.cmp(&b)));
            queue.extend(spilled.drain(..));
            continue;
        };
        let v = v as usize;
        let class = code.class(VReg(v as u32));
        let ci = class_index(class);
        let usable = |r: PReg| r.class == class && allowed[ci].contains(r) && !clobbered(r, v);
        let free = |assigned: &[Vec<(u32, u32, u32)>], r: PReg| {
            usable(r) && !overlaps(assigned, r, v)
        };
        let shared = |r: PReg| apart.of(v).iter().any(|(s, _)| locs[s.index()] == Loc::Reg(r));
        let related_reg = related.of(v).iter().find_map(|(s, _)| match locs[s.index()] {
            Loc::Reg(r) if free(&assigned, r) && !shared(r) => Some(r),
            _ => None,
        });
        let mut choice = related_reg
            .or(hint[v].filter(|&r| free(&assigned, r)))
            .or_else(|| {
                let mut all = info.order[ci].iter().copied().filter(|&r| free(&assigned, r));
                let first = all.next()?;
                Some(if shared(first) { all.find(|&r| !shared(r)).unwrap_or(first) } else { first })
            });
        if choice.is_none() && !last {
            // (A value that lost its register twice only takes one from what is used less.)
            let dense = if lost[v] < 2 { density[v] } else { 0.0 };
            let mut best: Option<(PReg, f64)> = None;
            for &r in info.order[ci].iter().filter(|&&r| usable(r)) {
                let most = best.map_or(f64::MAX, |b| b.1);
                match overlapping(&assigned, r, v, weight[v], dense, &mut owners, &mut seen) {
                    Some(sum) if sum < most => {
                        best = Some((r, sum));
                        std::mem::swap(&mut owners, &mut fewest);
                    }
                    _ => {}
                }
            }
            if let Some((r, _)) = best {
                seen.start();
                for &o in &fewest {
                    seen.insert(o);
                }
                assigned[r.bit() as usize].retain(|x| !seen.contains(x.2));
                for &o in &fewest {
                    locs[o as usize] = Loc::None;
                    lost[o as usize] = lost[o as usize].saturating_add(1);
                    if lost[o as usize] <= MAX_LOST {
                        queue.push_back(o);
                    } else {
                        spilled.push(o);
                    }
                }
                choice = Some(r);
            }
        }
        match choice {
            Some(r) => {
                locs[v] = Loc::Reg(r);
                if info.callee_saved.contains(r) {
                    used_callee_saved.insert(r);
                }
                let list = &mut assigned[r.bit() as usize];
                for &(s, e) in segs(v) {
                    let i = list.partition_point(|x| x.0 < s);
                    list.insert(i, (s, e, v as u32));
                }
            }
            None => spilled.push(v as u32),
        }
    }
    for v in spilled {
        locs[v as usize] = Loc::Stack(u32::MAX);
    }
    // Values got their registers before many of those they are related to had one: with all known, one may
    // join the ones it is moved from and to most.
    for _ in 0..REJOIN {
        let mut changed = false;
        for &v in &order {
            let Loc::Reg(now) = locs[v] else { continue };
            if hint[v] == Some(now) {
                continue;
            }
            let sum = |of: &[(VReg, f32)], r: PReg| of.iter().filter(|(s, _)| locs[s.index()] == Loc::Reg(r)).map(|x| x.1).sum::<f32>();
            let same = |r: PReg| sum(related.of(v), r) - sum(apart.of(v), r);
            let mut best = (now, same(now));
            for (s, _) in related.of(v) {
                let Loc::Reg(r) = locs[s.index()] else { continue };
                if r == best.0 || same(r) <= best.1 || r.class != now.class || clobbered(r, v) || overlaps(&assigned, r, v) {
                    continue;
                }
                best = (r, same(r));
            }
            if best.0 == now {
                continue;
            }
            let list = &mut assigned[now.bit() as usize];
            if segs(v).len() <= FEW_SEGMENTS {
                for &(s, _) in segs(v) {
                    list.remove(list.partition_point(|x| x.0 < s));
                }
            } else {
                list.retain(|x| x.2 != v as u32);
            }
            let list = &mut assigned[best.0.bit() as usize];
            for &(s, e) in segs(v) {
                let i = list.partition_point(|x| x.0 < s);
                list.insert(i, (s, e, v as u32));
            }
            locs[v] = Loc::Reg(best.0);
            changed = true;
        }
        if !changed {
            break;
        }
    }

    // Spill slots: a value takes the slot of a related value (a block parameter and its
    // arguments, a copy's ends) when their segments are disjoint, which turns the edge move
    // between two spilled values into nothing; otherwise a slot whose values all ended before
    // it starts. Of the parameters of a block, those with a related slot come first, before another
    // one takes it.
    let mut spilled: Vec<usize> = order
        .iter()
        .copied()
        .filter(|&v| matches!(locs[v], Loc::Stack(_)))
        .collect();
    let mut slot_segs: Vec<Vec<(u32, u32)>> = Vec::new();
    let mut slot_end: Vec<u32> = Vec::new();
    let mut slot_free: Vec<bool> = Vec::new();
    let mut busy: std::collections::BinaryHeap<std::cmp::Reverse<(u32, u32)>> =
        std::collections::BinaryHeap::new();
    let mut free_slots: Vec<u32> = Vec::new();
    let start_of = |v: usize| segs(v)[0].0;
    let mut sorted = 0;
    for k in 0..spilled.len() {
        let start = start_of(spilled[k]);
        let slot_of = |v: usize, slot_segs: &[Vec<(u32, u32)>]| {
            let fits = |list: &Vec<(u32, u32)>| {
                segs(v).iter().all(|&(s, e)| {
                    let i = list.partition_point(|x| x.1 < s);
                    i >= list.len() || list[i].0 > e
                })
            };
            let mut best: Option<(f32, u32)> = None;
            for &(r, w) in related.of(v) {
                if let Loc::Stack(s) = locs[r.index()] {
                    if s != u32::MAX && best.is_none_or(|b| b.0 < w) && fits(&slot_segs[s as usize]) {
                        best = Some((w, s));
                    }
                }
            }
            best.map(|b| b.1)
        };
        if k >= sorted {
            sorted = k + spilled[k..].iter().take_while(|&&v| start_of(v) == start).count();
            if sorted > k + 1 {
                spilled[k..sorted].sort_by_key(|&v| slot_of(v, &slot_segs).is_none());
            }
        }
        let v = spilled[k];
        let end = segs(v).last().unwrap().1;
        while let Some(&std::cmp::Reverse((e, slot))) = busy.peek() {
            if e >= start {
                break;
            }
            busy.pop();
            if slot_end[slot as usize] == e && !slot_free[slot as usize] {
                slot_free[slot as usize] = true;
                free_slots.push(slot);
            }
        }
        let mut slot = slot_of(v, &slot_segs);
        if slot.is_none() {
            while let Some(s) = free_slots.pop() {
                if slot_free[s as usize] {
                    slot = Some(s);
                    break;
                }
            }
        }
        let slot = slot.unwrap_or_else(|| {
            slot_segs.push(Vec::new());
            slot_end.push(0);
            slot_free.push(false);
            slot_segs.len() as u32 - 1
        });
        let si = slot as usize;
        slot_free[si] = false;
        let list = &mut slot_segs[si];
        for &(s, e) in segs(v) {
            let i = list.partition_point(|x| x.0 < s);
            list.insert(i, (s, e));
        }
        slot_end[si] = slot_end[si].max(end);
        busy.push(std::cmp::Reverse((slot_end[si], slot)));
        locs[v] = Loc::Stack(slot);
    }
    let mut num_slots = slot_segs.len() as u32;

    // A value is saved around a cold call when it is live both before and after it in a
    // register the call overwrites (fixed operands still blocked such registers above).
    let mut call_saves = Vec::new();
    let mut save_area = 0;
    for (i, clob) in cold_calls {
        let at = def_pos(i as usize);
        let mut regs: Vec<PReg> = Vec::new();
        for r in clob.iter() {
            let list = &assigned[r.bit() as usize];
            let k = list.partition_point(|x| x.1 <= at);
            if k < list.len() && list[k].0 < at && matches!(locs[list[k].2 as usize], Loc::Reg(_)) {
                regs.push(r);
            }
        }
        if !regs.is_empty() {
            save_area = save_area.max(regs.len() as u32);
            call_saves.push((i, regs));
        }
    }
    let save_slots = num_slots;
    num_slots += save_area;

    let mut split = None;
    if info.split && num_slots != 0 {
        let input = split::Input {
            code,
            info,
            ops: &ops,
            op_start: &op_start,
            clobbers: &clobbers,
            locs: &locs,
            seg_offsets: &seg_offsets,
            seg_items: &seg_items,
        };
        split = Some(split::split(&input, &mut assigned, &mut used_callee_saved));
    }
    let (edits, of, pieces) = split.map_or_else(Default::default, |s| (s.edits, s.offsets, s.pieces));

    let done = Allocation {
        locs,
        num_slots,
        used_callee_saved,
        call_saves,
        save_slots,
        pieces,
        of,
        edits,
    };
    if cfg!(debug_assertions) {
        if let Err(e) = check::check(code, &done) {
            panic!("register allocation: {e}");
        }
    }
    done
}
