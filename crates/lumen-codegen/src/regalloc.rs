//! Linear-scan register allocation over [`VCode`].
//!
//! Each virtual register gets one location for its whole lifetime — a physical register or a
//! stack slot — which is RyuJIT's single-def spill rule applied to SSA (docs/jit-notes/lsra.md):
//! a spilled value is stored once at its def and reloaded (or used from memory) at each use, and
//! no edge ever needs resolution moves except for block parameters, which the emitter handles as
//! parallel moves at the jump.
//!
//! Lifetimes are single ranges `[first position, last position]` over the linear block order,
//! extended across every block the value is live into or out of, so loop-carried values keep
//! their register through the whole loop. Registers overwritten by an instruction (clobbers, and
//! every fixed-register operand) block the ranges of values live across it; that is how values
//! live across calls end up in callee-saved registers or on the stack.
//!
//! Selection follows the RyuJIT order in simplified form: the hinted register (move source,
//! fixed operand) if free, then the allocation order (caller-saved first). When nothing is free, a
//! value takes the register of values that are together used less often than it is (a use counts
//! `8^loop_depth`, and next to nothing in cold blocks), or of ones that are used less often for the
//! time they are live: one register serves many short values of a loop. Values that lose their
//! register look for another one. What has none in the end goes to the stack.

use crate::machinst::*;

/// A target's allocatable registers.
pub struct RegInfo {
    /// Allocation order per class (index by `RegClass as usize`): caller-saved first.
    pub order: [Vec<PReg>; 2],
    pub callee_saved: RegSet,
}

pub struct Allocation {
    pub locs: Vec<Loc>,
    pub num_slots: u32,
    /// Callee-saved registers the function must preserve.
    pub used_callee_saved: RegSet,
    /// Calls in cold blocks (instruction index, sorted) and the registers holding values live
    /// across each that the call overwrites: the emitter stores the `k`th register of the set to
    /// spill slot save_slots + k before the call and reloads it after.
    pub call_saves: Vec<(u32, RegSet)>,
    /// The first spill slot of the call save area.
    pub save_slots: u32,
    /// The operands of all instructions, and where each one's start.
    ops: Vec<Operand>,
    op_start: Vec<u32>,
}

impl Allocation {
    pub fn loc(&self, v: VReg) -> Loc {
        self.locs[v.index()]
    }

    /// The operands of instruction `i`.
    pub fn operands(&self, i: usize) -> &[Operand] {
        &self.ops[self.op_start[i] as usize..self.op_start[i + 1] as usize]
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

/// Pairs grouped by key (`0..n`) into one allocation, each group in input order.
struct Groups<T> {
    offsets: Vec<u32>,
    items: Vec<T>,
}

impl<T: Copy + Default> Groups<T> {
    fn new(n: usize, pairs: impl Iterator<Item = (u32, T)> + Clone) -> Groups<T> {
        // Counted two further on, so that filling a group moves its start to where the next one's is.
        let mut offsets = vec![0u32; n + 2];
        let mut len = 0;
        for (k, _) in pairs.clone() {
            offsets[k as usize + 2] += 1;
            len += 1;
        }
        let mut sum = 0;
        for o in &mut offsets {
            sum += *o;
            *o = sum;
        }
        let mut items = vec![T::default(); len];
        for (k, t) in pairs {
            let at = &mut offsets[k as usize + 1];
            items[*at as usize] = t;
            *at += 1;
        }
        Groups { offsets, items }
    }

    #[inline]
    fn of(&self, k: usize) -> &[T] {
        &self.items[self.offsets[k] as usize..self.offsets[k + 1] as usize]
    }
}

/// What a register is taken for: from, to and by which value. A register's are sorted and disjoint.
type Held = (u32, u32, u32);

/// The first of `list` that ends at `s` or later. (Values come mostly in the order they start in, which
/// puts it near the end.)
fn seek(list: &[Held], s: u32) -> usize {
    let (mut end, mut step) = (list.len(), 1);
    while end > 0 {
        let at = end.saturating_sub(step);
        if list[at].1 < s {
            return at + 1 + list[at + 1..end].partition_point(|x| x.1 < s);
        }
        end = at;
        step *= 2;
    }
    0
}

/// The first of `list` from `at` on that ends at `s` or later.
fn seek_on(list: &[Held], mut at: usize, s: u32) -> usize {
    let mut step = 1;
    while at < list.len() && list[at].1 < s {
        let far = at + step;
        if far >= list.len() || list[far].1 >= s {
            return at + 1 + list[at + 1..far.min(list.len())].partition_point(|x| x.1 < s);
        }
        at = far;
        step *= 2;
    }
    at
}

/// Whether one of `list` overlaps one of `segs`.
fn overlaps(list: &[Held], segs: &[(u32, u32)]) -> bool {
    let mut at = seek(list, segs[0].0);
    for &(s, e) in segs {
        at = seek_on(list, at, s);
        match list.get(at) {
            Some(x) if x.0 <= e => return true,
            Some(_) => {}
            None => return false,
        }
    }
    false
}

/// Put the `segs` of value `v`, which overlap nothing there, into `list`.
fn hold(list: &mut Vec<Held>, segs: &[(u32, u32)], v: u32) {
    let mut end = list.len();
    let mut to = end + segs.len();
    list.resize(to, (0, 0, 0));
    for &(s, e) in segs.iter().rev() {
        let at = seek(&list[..end], s);
        list.copy_within(at..end, to - (end - at));
        to -= end - at + 1;
        list[to] = (s, e, v);
        end = at;
    }
}

const NONE: u32 = u32::MAX;
/// How often a value that lost its register may look for another one.
const MAX_LOST: u8 = 4;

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
    // The last block that defined each value, and the last one that read it first.
    let mut seen = vec![(NONE, NONE); nv];
    for (bi, b) in code.blocks.iter().enumerate() {
        let bu = bi as u32;
        for &p in &b.params {
            if std::mem::replace(&mut seen[p.index()].0, bu) != bu {
                kill_pairs.push((bu, p.0));
            }
        }
        for i in b.start..b.end {
            debug_assert_eq!(op_start.len(), i);
            op_start.push(ops.len() as u32);
            let first = ops.len();
            code.insts[i].operands(&mut ops);
            let these = &ops[first..];
            for o in these.iter().filter(|o| o.kind != OperandKind::Def) {
                let s = &mut seen[o.vreg.index()];
                if s.0 != bu && s.1 != bu {
                    s.1 = bu;
                    gen_pairs.push((bu, o.vreg.0));
                }
            }
            for o in these.iter().filter(|o| o.kind != OperandKind::Use) {
                if std::mem::replace(&mut seen[o.vreg.index()].0, bu) != bu {
                    kill_pairs.push((bu, o.vreg.0));
                }
            }
        }
    }
    op_start.push(ops.len() as u32);
    drop(seen);
    // Liveness per global value by path exploration: from each block where it is upward-exposed,
    // walk predecessors (live out of each) until a block that defines it. Linear in the total
    // size of the live ranges, where dense per-block bitsets were blocks x globals per pass.
    let edges = code.blocks.iter().enumerate().flat_map(|(bi, b)| b.succs.iter().map(move |&s| (s as u32, bi as u32)));
    let preds = Groups::new(nb, edges);
    let gen_of = Groups::new(nv, gen_pairs.iter().map(|&(b, v)| (v, b)));
    let mut globals: Vec<u32> = Vec::new();
    // Each value once, in the order of its first block.
    for &(b, v) in &gen_pairs {
        if gen_of.of(v as usize)[0] == b {
            globals.push(v);
        }
    }
    let kill_of = Groups::new(nv, kill_pairs.iter().filter(|&&(_, v)| !gen_of.of(v as usize).is_empty()).map(|&(b, v)| (v, b)));
    drop((gen_pairs, kill_pairs));
    let mut live_in_pairs: Vec<(u32, u32)> = Vec::new();
    let mut live_out_pairs: Vec<(u32, u32)> = Vec::new();
    // By block, the last value that was found live into it, live out of it, and defined in it.
    let mut marks = vec![[0u32; 3]; nb];
    let mut work: Vec<u32> = Vec::new();
    for (gi, &v) in globals.iter().enumerate() {
        let stamp = gi as u32 + 1;
        for &b in kill_of.of(v as usize) {
            marks[b as usize][2] = stamp;
        }
        for &b in gen_of.of(v as usize) {
            if std::mem::replace(&mut marks[b as usize][0], stamp) != stamp {
                live_in_pairs.push((b, v));
                work.push(b);
            }
        }
        while let Some(b) = work.pop() {
            for &p in preds.of(b as usize) {
                let m = &mut marks[p as usize];
                if m[1] == stamp {
                    continue;
                }
                m[1] = stamp;
                live_out_pairs.push((p, v));
                if m[2] != stamp && m[0] != stamp {
                    m[0] = stamp;
                    live_in_pairs.push((p, v));
                    work.push(p);
                }
            }
        }
    }
    let live_in = Groups::new(nb, live_in_pairs.iter().copied());
    let live_out = Groups::new(nb, live_out_pairs.iter().copied());
    drop((gen_of, kill_of, preds, marks));
    drop((live_in_pairs, live_out_pairs));

    // ----- intervals: per-block live segments (lifetime holes) -----
    // Segments per value as linked entries (value-order is block order, so each list arrives
    // sorted; adjacent ones merge), flattened once complete.
    #[derive(Clone)]
    struct Life {
        /// Where it is live in the current block.
        lo: u32,
        hi: u32,
        /// Its first and last segment.
        head: u32,
        tail: u32,
        weight: f64,
        /// How long it is live: positions, by how often they run.
        length: f64,
    }
    let mut lives = vec![Life { lo: NONE, hi: 0, head: NONE, tail: NONE, weight: 0.0, length: 0.0 }; nv];
    let mut seg_pool: Vec<(u32, u32, u32)> = Vec::with_capacity(nv + nv / 2);
    let mut hint: Vec<Option<PReg>> = vec![None; nv];
    // Values that want to share a register: copy source/destination, jump argument/parameter.
    let mut related_pairs: Vec<(u32, VReg)> = Vec::new();
    // The registers that instructions overwrite, but for the calls below, and how many such
    // instructions there are before each one.
    let mut clobbers: Vec<RegSet> = Vec::new();
    let mut before: Vec<u32> = Vec::with_capacity(code.insts.len() + 1);
    // Cold calls whose clobbers are saved around them instead: (instruction, clobbers).
    let mut cold_calls: Vec<(u32, RegSet)> = Vec::new();
    let mut touched: Vec<VReg> = Vec::new();
    for (bi, b) in code.blocks.iter().enumerate() {
        let w = if b.cold { 8f64.powi(b.loop_depth.min(3) as i32) / 1024.0 } else { 8f64.powi(b.loop_depth.min(6) as i32) };
        let entry = use_pos(b.start);
        let exit = def_pos(b.end - 1);
        let mut touch = |v: VReg, from: u32, to: u32, w: f64| {
            let l = &mut lives[v.index()];
            if l.lo == NONE {
                touched.push(v);
            }
            l.lo = l.lo.min(from);
            l.hi = l.hi.max(to);
            l.weight += w;
        };
        for &p in &b.params {
            touch(p, entry, entry, w);
        }
        for &v in live_in.of(bi) {
            touch(VReg(v), entry, entry, 0.0);
        }
        for &v in live_out.of(bi) {
            touch(VReg(v), exit, exit, 0.0);
        }
        for i in b.start..b.end {
            let inst = &code.insts[i];
            let mut clob = inst.clobbers();
            if b.cold && inst.is_call() {
                cold_calls.push((i as u32, clob));
                clob = RegSet::EMPTY;
            }
            for o in &ops[op_start[i] as usize..op_start[i + 1] as usize] {
                let (from, to) = match o.kind {
                    OperandKind::Use if !o.late => (use_pos(i), use_pos(i)),
                    OperandKind::Mod => (use_pos(i), def_pos(i)),
                    _ => (def_pos(i), def_pos(i)),
                };
                touch(o.vreg, from, to, w);
                if let Constraint::Fixed(r) = o.constraint {
                    clob.insert(r);
                    hint[o.vreg.index()].get_or_insert(r);
                }
            }
            if let Some((dst, src)) = inst.as_move() {
                related_pairs.push((dst.0, src));
                related_pairs.push((src.0, dst));
            }
            if let Some((t, args)) = inst.jump_args() {
                for (&a, &p) in args.iter().zip(&code.blocks[t].params) {
                    related_pairs.push((a.0, p));
                    related_pairs.push((p.0, a));
                }
            }
            before.push(clobbers.len() as u32);
            if !clob.is_empty() {
                clobbers.push(clob);
            }
        }
        for v in touched.drain(..) {
            let life = &mut lives[v.index()];
            let (l, h) = (life.lo, life.hi);
            (life.lo, life.hi) = (NONE, 0);
            life.length += (h - l + 1) as f64 * w;
            if life.tail != NONE && seg_pool[life.tail as usize].1 + 1 >= l {
                let last = &mut seg_pool[life.tail as usize];
                last.1 = last.1.max(h);
                continue;
            }
            let at = seg_pool.len() as u32;
            seg_pool.push((l, h, NONE));
            match life.tail {
                NONE => life.head = at,
                tail => seg_pool[tail as usize].2 = at,
            }
            life.tail = at;
        }
    }
    before.push(clobbers.len() as u32);
    drop((live_in, live_out));
    let related = Groups::new(nv, related_pairs.iter().copied());
    drop(related_pairs);
    let mut seg_offsets = Vec::with_capacity(nv + 1);
    let mut seg_items: Vec<(u32, u32)> = Vec::with_capacity(seg_pool.len());
    for life in &lives {
        seg_offsets.push(seg_items.len() as u32);
        let mut at = life.head;
        while at != NONE {
            let (l, h, next) = seg_pool[at as usize];
            seg_items.push((l, h));
            at = next;
        }
    }
    seg_offsets.push(seg_items.len() as u32);
    drop(seg_pool);
    let segs = |v: usize| &seg_items[seg_offsets[v] as usize..seg_offsets[v + 1] as usize];
    // How often each value is used, and that per position covered: a short value is costly to spill
    // and frees little.
    let weights: Vec<(f64, f64)> = lives.iter().map(|l| (l.weight, l.weight / l.length.max(f64::MIN_POSITIVE))).collect();
    drop(lives);

    // Values by first position (ties by number): a counting sort over the positions.
    let order: Vec<u32> = {
        let live = |&v: &u32| seg_offsets[v as usize] != seg_offsets[v as usize + 1];
        let first = |v: u32| seg_items[seg_offsets[v as usize] as usize].0;
        Groups::new(2 * code.insts.len() + 1, (0..nv as u32).filter(live).map(|v| (first(v), v))).items
    };

    // The registers overwritten strictly inside `(s, e]` of one of `v`'s segments.
    const MANY: usize = 64;
    let many: Vec<u64> = clobbers.chunks(MANY).map(|c| c.iter().fold(0, |all, s| all | s.0)).collect();
    let every = many.iter().fold(0, |all, s| all | s);
    let clobbered = |v: usize| -> RegSet {
        let mut set = 0u64;
        for &(s, e) in segs(v) {
            // Those from the first instruction that writes after `s` up to the first that does after `e`.
            let mut k = before[s.div_ceil(2) as usize] as usize;
            let end = before[e.div_ceil(2) as usize] as usize;
            while k < end && set != every {
                if k % MANY == 0 && k + MANY <= end {
                    set |= many[k / MANY];
                    k += MANY;
                } else {
                    set |= clobbers[k].0;
                    k += 1;
                }
            }
        }
        RegSet(set)
    };
    // The owners of what overlaps value `v` in `list`, and how often they are used together; `None`
    // when they are used more than `v` and one is denser than `dense`.
    let overlapping = |list: &[Held], v: usize, dense: f64, out: &mut Vec<u32>| -> Option<f64> {
        out.clear();
        let (mut sum, mut top) = (0.0, 0.0f64);
        let mut from = seek(list, segs(v)[0].0);
        for &(s, e) in segs(v) {
            from = seek_on(list, from, s);
            let mut i = from;
            while i < list.len() && list[i].0 <= e {
                let o = list[i].2;
                if out.last() != Some(&o) && !out.contains(&o) {
                    out.push(o);
                    sum += weights[o as usize].0;
                    top = top.max(weights[o as usize].1);
                    if sum >= weights[v].0 && top >= dense {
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
    let mut assigned: Vec<Vec<Held>> = vec![Vec::new(); 64];
    let mut queue = order.clone();
    let mut next = 0;
    let mut lost = vec![0u8; nv];
    let mut spilled: Vec<u32> = Vec::new();
    let (mut owners, mut fewest) = (Vec::new(), Vec::new());
    let mut last = false;
    loop {
        let Some(&v) = queue.get(next) else {
            // Registers may have become free since these were looked at.
            if std::mem::replace(&mut last, true) || spilled.is_empty() {
                break;
            }
            spilled.sort_by(|&a, &b| weights[b as usize].0.total_cmp(&weights[a as usize].0).then(a.cmp(&b)));
            queue.clear();
            next = 0;
            queue.append(&mut spilled);
            continue;
        };
        next += 1;
        let v = v as usize;
        let ci = class_index(code.class(VReg(v as u32)));
        let usable = RegSet(allowed[ci].0 & !clobbered(v).0);
        // What was found taken for it.
        let mut taken = RegSet::EMPTY;
        let mut free = |r: PReg| {
            if !usable.contains(r) || taken.contains(r) {
                return false;
            }
            let free = !overlaps(&assigned[r.bit() as usize], segs(v));
            if !free {
                taken.insert(r);
            }
            free
        };
        let related_reg = related.of(v).iter().find_map(|s| match locs[s.index()] {
            Loc::Reg(r) if free(r) => Some(r),
            _ => None,
        });
        let mut choice = related_reg
            .or_else(|| hint[v].filter(|&r| free(r)))
            .or_else(|| info.order[ci].iter().copied().find(|&r| free(r)));
        if choice.is_none() && !last {
            // (A value that lost its register twice only takes one from what is used less.)
            let dense = if lost[v] < 2 { weights[v].1 } else { 0.0 };
            let mut best: Option<(PReg, f64)> = None;
            for &r in info.order[ci].iter().filter(|&&r| usable.contains(r)) {
                let most = best.map_or(f64::MAX, |b| b.1);
                match overlapping(&assigned[r.bit() as usize], v, dense, &mut owners) {
                    Some(sum) if sum < most => {
                        best = Some((r, sum));
                        std::mem::swap(&mut owners, &mut fewest);
                    }
                    _ => {}
                }
            }
            if let Some((r, _)) = best {
                let list = &mut assigned[r.bit() as usize];
                let starts = fewest.iter().map(|&o| (segs(o as usize)[0].0, segs(o as usize).last().unwrap().0));
                let (first, end) = starts.fold((NONE, 0), |(a, b), (first, end)| (a.min(first), b.max(end)));
                let (mut to, end) = (seek(list, first), seek(list, end) + 1);
                for i in to..end {
                    if !fewest.contains(&list[i].2) {
                        list[to] = list[i];
                        to += 1;
                    }
                }
                list.drain(to..end);
                for &o in &fewest {
                    locs[o as usize] = Loc::None;
                    lost[o as usize] = lost[o as usize].saturating_add(1);
                    if lost[o as usize] <= MAX_LOST {
                        queue.push(o);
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
                hold(&mut assigned[r.bit() as usize], segs(v), v as u32);
            }
            None => spilled.push(v as u32),
        }
    }
    for v in spilled {
        locs[v as usize] = Loc::Stack(u32::MAX);
    }

    // Spill slots: a value takes the slot of a related value (a block parameter and its
    // arguments, a copy's ends) when their segments are disjoint, which turns the edge move
    // between two spilled values into nothing; otherwise a slot whose values all ended before
    // it starts.
    let mut slots: Vec<Vec<Held>> = Vec::new();
    let mut slot_end: Vec<u32> = Vec::new();
    let mut slot_free: Vec<bool> = Vec::new();
    let mut busy: std::collections::BinaryHeap<std::cmp::Reverse<(u32, u32)>> =
        std::collections::BinaryHeap::new();
    let mut free_slots: Vec<u32> = Vec::new();
    for v in order.iter().map(|&v| v as usize) {
        if !matches!(locs[v], Loc::Stack(_)) {
            continue;
        }
        let (start, end) = (segs(v)[0].0, segs(v).last().unwrap().1);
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
        let mut slot = related.of(v).iter().find_map(|r| match locs[r.index()] {
            Loc::Stack(s) if s != u32::MAX && !overlaps(&slots[s as usize], segs(v)) => Some(s),
            _ => None,
        });
        if slot.is_none() {
            while let Some(s) = free_slots.pop() {
                if slot_free[s as usize] {
                    slot = Some(s);
                    break;
                }
            }
        }
        let slot = slot.unwrap_or_else(|| {
            slots.push(Vec::new());
            slot_end.push(0);
            slot_free.push(false);
            slots.len() as u32 - 1
        });
        let si = slot as usize;
        slot_free[si] = false;
        hold(&mut slots[si], segs(v), v as u32);
        slot_end[si] = slot_end[si].max(end);
        busy.push(std::cmp::Reverse((slot_end[si], slot)));
        locs[v] = Loc::Stack(slot);
    }
    let mut num_slots = slots.len() as u32;

    // A value is saved around a cold call when it is live both before and after it in a
    // register the call overwrites (fixed operands still blocked such registers above).
    let mut call_saves = Vec::new();
    let mut save_area = 0;
    let mut at_call = [0usize; 64];
    for (i, clob) in cold_calls {
        let at = def_pos(i as usize);
        let mut regs = RegSet::EMPTY;
        for r in clob.iter() {
            let list = &assigned[r.bit() as usize];
            let k = &mut at_call[r.bit() as usize];
            *k = seek_on(list, *k, at + 1);
            if *k < list.len() && list[*k].0 < at {
                regs.insert(r);
            }
        }
        if !regs.is_empty() {
            save_area = save_area.max(regs.0.count_ones());
            call_saves.push((i, regs));
        }
    }
    let save_slots = num_slots;
    num_slots += save_area;

    Allocation {
        locs,
        num_slots,
        used_callee_saved,
        call_saves,
        save_slots,
        ops,
        op_start,
    }
}
