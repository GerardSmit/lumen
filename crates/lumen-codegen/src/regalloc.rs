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
//! Simple temporary bodies use the same liveness and operand constraints,
//! covering gaps between live segments to choose locations in one forward scan.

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
    /// Only stack homes can need scratch registers at emission time.
    spills: SpillRefs,
    /// Where spilled values are in registers, by value: `pieces[of[v]..of[v + 1]]`, in order.
    pieces: Vec<Piece>,
    of: Vec<u32>,
    /// The moves that takes.
    pub edits: Edits,
}

#[derive(Clone, Copy)]
pub(crate) struct Spill {
    inst: u32,
    pub(crate) op: Operand,
}

/// References in instruction order, shared by live-range splitting and
/// emission. A reference can still have a register in a split piece.
#[derive(Default)]
struct SpillRefs {
    offsets: Vec<u32>,
    all: Vec<Spill>,
}

impl SpillRefs {
    fn new(slots: u32, locs: &[Loc], ops: &[Operand], starts: &[u32]) -> Self {
        if slots == 0 {
            return Self::default();
        }
        let mut offsets = Vec::with_capacity(starts.len());
        let mut all = Vec::new();
        offsets.push(0);
        for (i, pair) in starts.windows(2).enumerate() {
            for &op in &ops[pair[0] as usize..pair[1] as usize] {
                if matches!(locs[op.vreg.index()], Loc::Stack(_)) {
                    all.push(Spill { inst: i as u32, op });
                }
            }
            offsets.push(all.len() as u32);
        }
        Self { offsets, all }
    }
}

impl Allocation {
    pub fn loc(&self, v: VReg) -> Loc {
        self.locs[v.index()]
    }

    /// Where the instruction `inst` finds `v`, or leaves it.
    pub fn loc_at(&self, v: VReg, inst: usize) -> Loc {
        let home = self.locs[v.index()];
        if !matches!(home, Loc::Stack(_)) {
            return home;
        }
        let Some(&[from, to]) = self.of.get(v.index()..v.index() + 2) else { return home };
        let list = &self.pieces[from as usize..to as usize];
        let k = list.partition_point(|p| p.end < use_pos(inst));
        list.get(k).filter(|p| p.start <= def_pos(inst)).map_or(home, |p| Loc::Reg(p.reg))
    }

    #[inline]
    pub(crate) fn spills_at(&self, i: usize) -> &[Spill] {
        let Some(&[start, end]) = self.spills.offsets.get(i..i + 2) else { return &[] };
        &self.spills.all[start as usize..end as usize]
    }

    #[inline]
    pub(crate) fn saves_at<I: MachInst>(&self, i: usize, inst: &I) -> &[PReg] {
        if self.call_saves.is_empty() || !inst.is_call() {
            return &[];
        }
        match self.call_saves.binary_search_by_key(&(i as u32), |s| s.0) {
            Ok(k) => &self.call_saves[k].1,
            Err(_) => &[],
        }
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
            let (last, before) = code.insts[block.start..block.end].split_last()?;
            let (target, args) = last.jump_args()?;
            // Most blocks already have real instructions. Only a jump
            // preceded by redundant copies needs a search for spill edits.
            let empty = before.iter().enumerate().all(|(k, i)| {
                i.as_move().is_some_and(|(to, from)| still(self.loc_at(from, block.start + k), self.loc_at(to, block.start + k)))
            });
            let edits = &self.edits;
            let moves = |i: usize| !edits.before(i).is_empty() || !edits.after(i).is_empty() || !edits.jump(i).is_empty();
            if !empty || !edits.start(b).is_empty() || (block.start..block.end).any(moves) {
                return None;
            }
            args.iter().zip(&code.blocks[target].params)
                .all(|(&a, &p)| still(self.loc_at(a, block.end - 1), self.entry_loc(p)))
                .then_some(target)
        };
        jump_targets(code.blocks.len(), hop)
    }
}

/// Follow each empty jump once. A chain ending at an infinite loop
/// keeps all its blocks, including the ones leading into the cycle.
fn jump_targets(blocks: usize, mut hop: impl FnMut(usize) -> Option<usize>) -> Vec<usize> {
    const UNKNOWN: usize = usize::MAX;
    const PENDING: usize = usize::MAX - 1;
    let mut to = vec![UNKNOWN; blocks];
    let mut path = Vec::new();
    for b in 0..blocks {
        if to[b] != UNKNOWN {
            continue;
        }
        let mut at = b;
        while to[at] == UNKNOWN {
            let Some(next) = hop(at) else {
                to[at] = at;
                break;
            };
            to[at] = PENDING;
            path.push(at);
            at = next;
        }
        // A pending target is on this path or led to an earlier cycle.
        let end = to[at];
        for block in path.drain(..) {
            to[block] = end;
        }
    }
    for (b, dest) in to.iter_mut().enumerate() {
        if *dest == PENDING {
            *dest = b;
        }
    }
    to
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
#[derive(Default)]
struct Groups<T> {
    offsets: Vec<u32>,
    items: Vec<T>,
}

impl<T: Copy + Default> Groups<T> {
    fn new(n: usize, pairs: &[(u32, T)]) -> Groups<T> {
        let mut groups = Self::default();
        groups.collect(n, pairs.iter().copied());
        groups
    }

    fn collect(&mut self, n: usize, pairs: impl Iterator<Item = (u32, T)> + Clone) {
        // Put each start one slot to its right. Filling that group moves
        // the cursor to its end, the start of the next group.
        self.offsets.clear();
        self.offsets.resize(n + 2, 0);
        for (k, _) in pairs.clone() {
            self.offsets[k as usize + 2] += 1;
        }
        for i in 2..self.offsets.len() {
            self.offsets[i] += self.offsets[i - 1];
        }
        self.items.clear();
        self.items.resize(self.offsets[n + 1] as usize, T::default());
        for (k, item) in pairs {
            let at = &mut self.offsets[k as usize + 1];
            self.items[*at as usize] = item;
            *at += 1;
        }
    }

    #[inline]
    fn of(&self, k: usize) -> &[T] {
        &self.items[self.offsets[k] as usize..self.offsets[k + 1] as usize]
    }
}

/// Index of the first assigned segment that has not ended before s.
/// Assigned segments are sorted and disjoint. The initial scan visits
/// values in start order, so the last segment often settles the query.
#[inline]
fn first_live(list: &[(u32, u32, u32)], s: u32) -> usize {
    let Some(&(start, end, _)) = list.last() else { return 0 };
    if s >= start {
        list.len() - usize::from(s <= end)
    } else {
        list.partition_point(|x| x.1 < s)
    }
}

#[inline]
fn overlaps(list: &[(u32, u32, u32)], s: u32, e: u32) -> bool {
    list.get(first_live(list, s)).is_some_and(|x| x.0 <= e)
}

#[inline]
fn assign(list: &mut Vec<(u32, u32, u32)>, s: u32, e: u32, v: u32) {
    if list.last().is_none_or(|x| x.0 < s) {
        list.push((s, e, v));
    } else {
        let i = list.partition_point(|x| x.0 < s);
        list.insert(i, (s, e, v));
    }
}

/// A shared position list for registers clobbered together. Split a group
/// only when an instruction distinguishes its registers. There can be at
/// most 63 splits, regardless of how many calls the function contains.
struct Clobbers {
    group: [u8; 64],
    lists: Vec<(u64, Vec<u32>)>,
}

impl Clobbers {
    fn new() -> Self {
        Self { group: [0; 64], lists: vec![(u64::MAX, Vec::new())] }
    }

    fn record(&mut self, regs: RegSet, pos: u32) {
        let mut pending = regs.0;
        while pending != 0 {
            let at = self.group[pending.trailing_zeros() as usize] as usize;
            let (mask, positions) = &mut self.lists[at];
            let hit = *mask & pending;
            pending ^= hit;
            if hit == *mask {
                positions.push(pos);
            } else {
                *mask ^= hit;
                let mut copy = Vec::with_capacity(positions.len() + 1);
                copy.extend_from_slice(positions);
                copy.push(pos);
                for r in RegSet(hit).iter() {
                    self.group[r.bit() as usize] = self.lists.len() as u8;
                }
                self.lists.push((hit, copy));
            }
        }
    }

    fn positions(&self, bit: usize) -> &[u32] {
        &self.lists[self.group[bit] as usize].1
    }
}

/// The most segments of a value that are looked for one by one to take it out of its register.
const FEW_SEGMENTS: usize = 8;
const NONE: u32 = u32::MAX;

/// Remove one owner. Evicting a short value during the initial scan
/// usually removes just the last segment of its register.
fn unassign(list: &mut Vec<(u32, u32, u32)>, segments: &[(u32, u32)], v: u32) {
    if segments.len() > FEW_SEGMENTS {
        list.retain(|x| x.2 != v);
        return;
    }
    for &(s, _) in segments.iter().rev() {
        if list.last().is_some_and(|x| x.0 == s) {
            list.pop();
        } else {
            list.remove(list.partition_point(|x| x.0 < s));
        }
    }
}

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

/// Block numbers per value, or values per block. Each row is built in
/// runs (one block, or one value, at a time). Its most recent entry is
/// both a visited flag and the common singleton case. Only put earlier
/// entries into the shared pool, so local values need no extra storage.
#[derive(Default)]
struct LiveRows {
    head: Vec<(u32, u32)>,
    older: Vec<(u32, u32)>,
}

impl LiveRows {
    fn new(rows: usize) -> Self {
        Self { head: vec![(NONE, NONE); rows], older: Vec::new() }
    }

    fn reset(&mut self, rows: usize) {
        self.head.clear();
        self.head.resize(rows, (NONE, NONE));
        self.older.clear();
    }

    fn last(&self, row: usize) -> u32 {
        self.head[row].0
    }

    /// Whether this is the first visit in the current run.
    fn add(&mut self, row: usize, item: u32) -> bool {
        let head = &mut self.head[row];
        if head.0 == item {
            return false;
        }
        if head.0 != NONE {
            let at = self.older.len();
            assert!(at < NONE as usize, "too many live ranges");
            self.older.push(*head);
            head.1 = at as u32;
        }
        head.0 = item;
        true
    }

    fn of(&self, row: usize) -> impl Iterator<Item = u32> + '_ {
        let mut current = self.head[row];
        std::iter::from_fn(move || {
            let (item, prev) = current;
            if item == NONE {
                return None;
            }
            current = self.older.get(prev as usize).copied().unwrap_or((NONE, NONE));
            Some(item)
        })
    }
}

/// Walk from each upward-exposed use through its predecessors to the
/// defining blocks. Visit globals backwards so prepending each value
/// preserves first-use order in the finished rows.
fn liveness(preds: &Groups<u32>, globals: &[u32], uses: &LiveRows, defs: &LiveRows, blocks: usize) -> (LiveRows, LiveRows) {
    let (mut live_in, mut live_out) = (LiveRows::new(blocks), LiveRows::new(blocks));
    let mut killed = vec![NONE; blocks];
    let mut work = Vec::new();
    for &v in globals.iter().rev() {
        for b in defs.of(v as usize) {
            killed[b as usize] = v;
        }
        for b in uses.of(v as usize) {
            live_in.add(b as usize, v);
            work.push(b);
        }
        while let Some(b) = work.pop() {
            for &p in preds.of(b as usize) {
                let pi = p as usize;
                if live_out.add(pi, v) && killed[pi] != v && live_in.add(pi, v) {
                    work.push(p);
                }
            }
        }
    }
    (live_in, live_out)
}

/// What a use of a value of [`VCode::cheap`] counts next to one of another value.
const CHEAP: f64 = 0.25;
/// How often a value that lost its register may look for another one.
const MAX_LOST: u8 = 4;
/// Rounds of values changing to the registers of those they are moved from and to.
const REJOIN: usize = 3;

/// Dense tables used by both allocation policies. Keep at most one
/// bounded set per compiling thread, independent of the target ISA.
#[derive(Default)]
struct Scratch {
    ops: Vec<Operand>,
    op_start: Vec<u32>,
    globals: Vec<u32>,
    uses: LiveRows,
    defs: LiveRows,
    preds: Groups<u32>,
    lo: Vec<u32>,
    hi: Vec<u32>,
    hint: Vec<Option<PReg>>,
    source: Vec<u32>,
    count: Vec<u32>,
    order: Vec<usize>,
}

impl Scratch {
    fn bytes(&self) -> usize {
        fn bytes<T>(v: &Vec<T>) -> usize {
            v.capacity() * std::mem::size_of::<T>()
        }
        bytes(&self.ops) + bytes(&self.op_start) + bytes(&self.globals)
            + bytes(&self.uses.head) + bytes(&self.uses.older)
            + bytes(&self.defs.head) + bytes(&self.defs.older)
            + bytes(&self.preds.offsets) + bytes(&self.preds.items)
            + bytes(&self.lo) + bytes(&self.hi) + bytes(&self.hint)
            + bytes(&self.source) + bytes(&self.count) + bytes(&self.order)
    }
}

thread_local! {
    static SCRATCH: std::cell::Cell<Option<Box<Scratch>>> = const { std::cell::Cell::new(None) };
}

/// Counting sort by first position, with ties in virtual register order.
fn order_values(insts: usize, nv: usize, start: impl Fn(usize) -> u32, count: &mut Vec<u32>, order: &mut Vec<usize>) {
    count.clear();
    count.resize(2 * insts + 3, 0);
    for v in 0..nv {
        let s = start(v);
        if s != NONE {
            count[s as usize + 1] += 1;
        }
    }
    for i in 1..count.len() {
        count[i] += count[i - 1];
    }
    order.clear();
    order.resize(*count.last().unwrap() as usize, 0);
    for v in 0..nv {
        let s = start(v);
        if s != NONE {
            let at = &mut count[s as usize];
            order[*at as usize] = v;
            *at += 1;
        }
    }
}

/// One active interval per register. Keep the one ending sooner under
/// pressure. This needs neither the segment lists nor the eviction queue
/// of the optimizing allocator. Calls, including cold calls, block every
/// register they overwrite so no caller saves or split edits are needed.
fn linear_scan<I: MachInst>(code: &VCode<I>, info: &RegInfo, clobbers: &Clobbers, scratch: &Scratch) -> Allocation {
    use std::cmp::Reverse;
    let Scratch { lo, hi, hint, source, order, .. } = scratch;
    let mut locs = vec![Loc::None; lo.len()];
    let mut active = [NONE; 64];
    let mut cursor = [0usize; 64];
    let allowed = [RegSet::of(&info.order[0]), RegSet::of(&info.order[1])];
    let mut used_callee_saved = RegSet::EMPTY;
    let mut spills = false;
    for &v in order {
        let (start, end) = (lo[v], hi[v]);
        let ci = class_index(code.class(VReg(v as u32)));
        // Starts never decrease. Each group advances over its clobbers
        // once, regardless of how many values cross a call.
        let mut safe = |r: PReg| {
            let group = clobbers.group[r.bit() as usize] as usize;
            let at = &mut cursor[group];
            let list = &clobbers.lists[group].1;
            while *at < list.len() && list[*at] <= start {
                *at += 1;
            }
            *at == list.len() || list[*at] > end
        };
        let free = |r: PReg| {
            let owner = active[r.bit() as usize];
            owner == NONE || hi[owner as usize] < start
        };
        let copy = match locs.get(source[v] as usize) {
            Some(&Loc::Reg(r)) => Some(r),
            _ => None,
        };
        let mut choice = copy.into_iter().chain(hint[v]).find(|&r| allowed[ci].contains(r) && free(r) && safe(r));
        if choice.is_none() {
            let mut furthest = end;
            for &r in &info.order[ci] {
                if !safe(r) {
                    continue;
                }
                if free(r) {
                    choice = Some(r);
                    break;
                }
                let until = hi[active[r.bit() as usize] as usize];
                if until > furthest {
                    furthest = until;
                    choice = Some(r);
                }
            }
        }
        if let Some(r) = choice {
            if !free(r) {
                locs[active[r.bit() as usize] as usize] = Loc::Stack(NONE);
                spills = true;
            }
            active[r.bit() as usize] = v as u32;
            locs[v] = Loc::Reg(r);
            if info.callee_saved.contains(r) {
                used_callee_saved.insert(r);
            }
        } else {
            locs[v] = Loc::Stack(NONE);
            spills = true;
        }
    }
    // Eviction changes the home for the entire interval. Assign stack
    // slots in start order only once all such decisions are final.
    let mut slots = std::collections::BinaryHeap::<Reverse<(u32, u32)>>::new();
    if spills {
        for &v in order {
            if locs[v] != Loc::Stack(NONE) {
                continue;
            }
            let slot = match slots.peek() {
                Some(&Reverse((e, s))) if e < lo[v] => {
                    slots.pop();
                    s
                }
                _ => slots.len() as u32,
            };
            slots.push(Reverse((hi[v], slot)));
            locs[v] = Loc::Stack(slot);
        }
    }
    let num_slots = slots.len() as u32;
    Allocation {
        spills: SpillRefs::new(num_slots, &locs, &scratch.ops, &scratch.op_start),
        locs,
        num_slots,
        used_callee_saved,
        call_saves: Vec::new(),
        save_slots: num_slots,
        pieces: Vec::new(),
        of: Vec::new(),
        edits: Edits::default(),
    }
}

pub fn allocate<I: MachInst>(code: &VCode<I>, info: &RegInfo) -> Allocation {
    allocate_for(code, info, false)
}

pub(crate) fn allocate_for<I: MachInst>(code: &VCode<I>, info: &RegInfo, quick: bool) -> Allocation {
    let mut scratch = SCRATCH.with(std::cell::Cell::take).unwrap_or_default();
    let live = collect_liveness(code, &mut scratch);
    let scan = quick && code.gate.is_none() && simple_body(code, info, &live);
    let done = if scan {
        allocate_inner::<_, true>(code, info, &mut scratch, live)
    } else {
        allocate_inner::<_, false>(code, info, &mut scratch, live)
    };
    if scratch.bytes() <= 512 * 1024 {
        SCRATCH.with(|slot| slot.set(Some(scratch)));
    }
    if cfg!(debug_assertions) {
        if let Err(e) = check::check(code, &done) {
            panic!("register allocation: {e}");
        }
    }
    done
}

// A loop can run many times before temporary code is replaced. Keep
// weighted allocation for repeated blocks and where values crossing a
// block boundary would already exhaust an entire register class.
fn simple_body<I: MachInst>(code: &VCode<I>, info: &RegInfo, (ins, outs): &(LiveRows, LiveRows)) -> bool {
    for (bi, b) in code.blocks.iter().enumerate() {
        if b.often > 1.0 {
            return false;
        }
        let entry = ins.of(bi).map(VReg).chain(b.params.iter().copied());
        let exit = outs.of(bi).map(VReg);
        let mut live = [[0usize; 2]; 2];
        for (end, v) in entry.map(|v| (0, v)).chain(exit.map(|v| (1, v))) {
            let ci = class_index(code.class(v));
            live[end][ci] += 1;
            if live[end][ci] >= info.order[ci].len() {
                return false;
            }
        }
    }
    true
}

fn collect_liveness<I: MachInst>(code: &VCode<I>, scratch: &mut Scratch) -> (LiveRows, LiveRows) {
    let nv = code.vreg_class.len();
    let nb = code.blocks.len();
    let Scratch { ops, op_start, globals, uses, defs, preds, .. } = scratch;

    // ----- per-block gen/kill and liveness -----
    // Upward-exposed uses (gen) and defs (kill) in block order.
    // Only a value in some block's gen can be live into (and so out of) any block:
    // liveness is solved over those "global" values alone (most values are block-local).
    // Every instruction's operands are collected once and read again below.
    ops.clear();
    ops.reserve(code.insts.len() * 3);
    op_start.clear();
    op_start.reserve(code.insts.len() + 1);
    globals.clear();
    uses.reset(nv);
    defs.reset(nv);
    for (bi, b) in code.blocks.iter().enumerate() {
        let bu = bi as u32;
        for &p in &b.params {
            defs.add(p.index(), bu);
        }
        for i in b.start..b.end {
            debug_assert_eq!(op_start.len(), i);
            op_start.push(ops.len() as u32);
            let first = ops.len();
            code.insts[i].operands(ops);
            let these = &ops[first..];
            for o in these {
                let v = o.vreg.index();
                if o.kind != OperandKind::Def && defs.last(v) != bu {
                    if uses.last(v) == NONE {
                        globals.push(o.vreg.0);
                    }
                    uses.add(v, bu);
                }
            }
            for o in these {
                if o.kind != OperandKind::Use {
                    defs.add(o.vreg.index(), bu);
                }
            }
        }
    }
    op_start.push(ops.len() as u32);
    preds.collect(nb, code.blocks.iter().enumerate().flat_map(|(b, block)| {
        block.succs.iter().map(move |&s| (s as u32, b as u32))
    }));
    liveness(preds, globals, uses, defs, nb)
}

fn allocate_inner<I: MachInst, const QUICK: bool>(
    code: &VCode<I>,
    info: &RegInfo,
    scratch: &mut Scratch,
    (live_in, live_out): (LiveRows, LiveRows),
) -> Allocation {
    let nv = code.vreg_class.len();
    let Scratch { ops, op_start, lo, hi, hint, source, count, order, preds, .. } = scratch;

    // ----- intervals: per-block live segments (lifetime holes) -----
    // Segments per value as linked entries (value-order is block order, so each list arrives
    // sorted; adjacent ones merge), flattened once complete.
    let detailed = if QUICK { 0 } else { nv };
    let mut seg_head = vec![NONE; detailed];
    let mut seg_tail = vec![NONE; detailed];
    let mut seg_pool: Vec<(u32, u32, u32)> = Vec::with_capacity(detailed + detailed / 2);
    let mut weight = vec![0f64; detailed];
    // How long each value is live: positions, by how often they run.
    let mut length = vec![0f64; detailed];
    hint.clear();
    hint.resize(nv, None);
    source.clear();
    if QUICK {
        source.resize(nv, NONE);
    }
    // Values that want to share a register: copy source/destination, jump argument/parameter.
    let mut related_pairs: Vec<(u32, (VReg, f32))> = Vec::new();
    // Those that rather do not: when a jump gives the parameter `p` a new value and its old one to `q`, a new
    // one in the register of `q` would have to change places with it.
    let mut apart_pairs: Vec<(u32, (VReg, f32))> = Vec::new();
    let mut place_of = vec![0u32; detailed];
    if !QUICK {
        for b in &code.blocks {
            for (k, p) in b.params.iter().enumerate() {
                place_of[p.index()] = k as u32;
            }
        }
    }
    let mut clobbers = Clobbers::new();
    // Cold calls whose clobbers are saved around them instead: (instruction, clobbers).
    let mut cold_calls: Vec<(u32, RegSet)> = Vec::new();
    // Per block: the (lo, hi) of each value touched in it, then flushed into the segments.
    lo.clear();
    lo.resize(nv, NONE);
    hi.clear();
    hi.resize(nv, 0);
    let mut touched: Vec<VReg> = Vec::new();
    let touch = |v: VReg, p: u32, lo: &mut Vec<u32>, hi: &mut Vec<u32>, t: &mut Vec<VReg>| {
        if !QUICK && lo[v.index()] == NONE {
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
            touch(p, entry, lo, hi, &mut touched);
            if !QUICK {
                weight[p.index()] += w;
            }
        }
        for (set, pos) in [(live_in.of(bi), entry), (live_out.of(bi), exit)] {
            for v in set {
                touch(VReg(v), pos, lo, hi, &mut touched);
            }
        }
        for i in b.start..b.end {
            let inst = &code.insts[i];
            let mut clob = inst.clobbers();
            if !QUICK && b.cold && inst.is_call() {
                cold_calls.push((i as u32, clob));
                clob = RegSet::EMPTY;
            }
            for o in &ops[op_start[i] as usize..op_start[i + 1] as usize] {
                let v = o.vreg;
                if !QUICK {
                    weight[v.index()] += w;
                }
                match o.kind {
                    OperandKind::Use => {
                        let p = if o.late { def_pos(i) } else { use_pos(i) };
                        touch(v, p, lo, hi, &mut touched);
                    }
                    OperandKind::Def => touch(v, def_pos(i), lo, hi, &mut touched),
                    OperandKind::Mod => {
                        touch(v, use_pos(i), lo, hi, &mut touched);
                        touch(v, def_pos(i), lo, hi, &mut touched);
                    }
                }
                if let Constraint::Fixed(r) = o.constraint {
                    clob.insert(r);
                    hint[v.index()].get_or_insert(r);
                }
            }
            if let Some((dst, src)) = inst.as_move() {
                if QUICK {
                    source[dst.index()] = src.0;
                } else {
                    related_pairs.push((dst.0, (src, w as f32)));
                    related_pairs.push((src.0, (dst, w as f32)));
                }
            }
            if let Some((t, args)) = inst.jump_args() {
                let params = &code.blocks[t].params;
                for (&a, &p) in args.iter().zip(params) {
                    if QUICK {
                        if source[p.index()] == NONE {
                            source[p.index()] = a.0;
                        }
                        continue;
                    }
                    related_pairs.push((a.0, (p, w as f32)));
                    related_pairs.push((p.0, (a, w as f32)));
                    let k = place_of[a.index()] as usize;
                    if a != p && params.get(k) == Some(&a) && args[k] != a {
                        apart_pairs.push((args[k].0, (p, w as f32)));
                        apart_pairs.push((p.0, (args[k], w as f32)));
                    }
                }
            }
            if !clob.is_empty() {
                clobbers.record(clob, def_pos(i));
            }
            if code.gate.is_some() && code.before[bi] {
                clobbers.record(info.callee_saved, use_pos(i));
                clobbers.record(info.callee_saved, def_pos(i));
            }
        }
        // The temporary tier keeps the enclosing interval across all
        // blocks. Liveness still extends values through back edges.
        if QUICK {
            continue;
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
    if QUICK {
        order_values(code.insts.len(), nv, |v| lo[v], count, order);
        return linear_scan(code, info, &clobbers, scratch);
    }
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
    let mut density = length;
    for (d, &w) in density.iter_mut().zip(&weight) {
        *d = w / (*d).max(f64::MIN_POSITIVE);
    }

    order_values(code.insts.len(), nv, |v| segs(v).first().map_or(NONE, |s| s.0), count, order);

    // Look up each shared position list at most once per value.
    let clobber_memo: [std::cell::Cell<(u32, bool)>; 64] =
        [const { std::cell::Cell::new((0, false)) }; 64];
    // Whether register `r` is overwritten strictly inside `(s, e]` of one of `v`'s segments.
    let clobbered = |r: PReg, v: usize| -> bool {
        let class = clobbers.group[r.bit() as usize] as usize;
        let (stamp, known) = clobber_memo[class].get();
        if stamp == v as u32 + 1 {
            return known;
        }
        let list = &clobbers.lists[class].1;
        let hit = segs(v).iter().any(|&(s, e)| {
            let i = list.partition_point(|&p| p <= s);
            i < list.len() && list[i] <= e
        });
        clobber_memo[class].set((v as u32 + 1, hit));
        hit
    };
    // Whether any of register `r`'s segments overlaps value `v`.
    let conflicts = |assigned: &[Vec<(u32, u32, u32)>], r: PReg, v: usize| -> bool {
        let list = &assigned[r.bit() as usize];
        segs(v).iter().any(|&(s, e)| overlaps(list, s, e))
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
            let mut i = first_live(list, s);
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
    // The ordered values always precede the retries. Queue only retries.
    let mut first = order.iter().map(|&v| v as u32);
    let mut queue = std::collections::VecDeque::new();
    let mut lost = vec![0u8; nv];
    let mut spilled: Vec<u32> = Vec::new();
    let (mut owners, mut fewest) = (Vec::new(), Vec::new());
    let mut seen = Seen { pass: 0, last: vec![0; nv] };
    let mut last = false;
    loop {
        let Some(v) = first.next().or_else(|| queue.pop_front()) else {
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
            usable(r) && !conflicts(assigned, r, v)
        };
        let shared = |r: PReg| apart.of(v).iter().any(|(s, _)| locs[s.index()] == Loc::Reg(r));
        let related_reg = related.of(v).iter().find_map(|(s, _)| match locs[s.index()] {
            Loc::Reg(r) if free(&assigned, r) && !shared(r) => Some(r),
            _ => None,
        });
        let mut choice = related_reg
            .or_else(|| hint[v].filter(|&r| free(&assigned, r)))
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
                let list = &mut assigned[r.bit() as usize];
                if let &[o] = &fewest[..] {
                    unassign(list, segs(o as usize), o);
                } else {
                    seen.start();
                    for &o in &fewest {
                        seen.insert(o);
                    }
                    list.retain(|x| !seen.contains(x.2));
                }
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
                    assign(list, s, e, v as u32);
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
        for &v in order.iter() {
            let Loc::Reg(now) = locs[v] else { continue };
            if hint[v] == Some(now) || related.of(v).is_empty() {
                continue;
            }
            let sum = |of: &[(VReg, f32)], r: PReg| of.iter().filter(|(s, _)| locs[s.index()] == Loc::Reg(r)).map(|x| x.1).sum::<f32>();
            let same = |r: PReg| sum(related.of(v), r) - sum(apart.of(v), r);
            let mut best = (now, same(now));
            for (s, _) in related.of(v) {
                let Loc::Reg(r) = locs[s.index()] else { continue };
                if r == best.0 || r.class != now.class {
                    continue;
                }
                let gain = same(r);
                if gain <= best.1 || clobbered(r, v) || conflicts(&assigned, r, v) {
                    continue;
                }
                best = (r, gain);
            }
            if best.0 == now {
                continue;
            }
            unassign(&mut assigned[now.bit() as usize], segs(v), v as u32);
            let list = &mut assigned[best.0.bit() as usize];
            for &(s, e) in segs(v) {
                assign(list, s, e, v as u32);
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

    let spills = SpillRefs::new(save_slots, &locs, ops, op_start);
    let mut split = None;
    if info.split && !spills.all.is_empty() {
        let input = split::Input {
            code,
            info,
            preds,
            spills: &spills.all,
            clobbers: &clobbers,
            locs: &locs,
            seg_offsets: &seg_offsets,
            seg_items: &seg_items,
        };
        split = Some(split::split(&input, &mut assigned, &mut used_callee_saved));
    }
    let (edits, of, pieces) = split.map_or_else(Default::default, |s| (s.edits, s.offsets, s.pieces));

    Allocation {
        spills,
        locs,
        num_slots,
        used_callee_saved,
        call_saves,
        save_slots,
        pieces,
        of,
        edits,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clobber_groups_preserve_the_history_of_every_register() {
        let mut c = Clobbers::new();
        let mut expected = vec![Vec::new(); 64];
        let calls = [u64::MAX, u64::MAX, 0, 7, 7, !7, 0xff00_ff00_ff00_ff00, 0x8000_0000_0000_0001];
        for (i, mask) in calls.into_iter().chain((0..64).map(|k| 1u64 << k)).enumerate() {
            let pos = i as u32;
            c.record(RegSet(mask), pos);
            if i == 4 {
                assert_eq!(c.lists.len(), 2);
            }
            let mut covered = 0;
            for &(members, _) in &c.lists {
                assert_eq!(members & covered, 0);
                covered |= members;
            }
            assert_eq!(covered, u64::MAX);
            for (bit, list) in expected.iter_mut().enumerate() {
                if mask >> bit & 1 != 0 {
                    list.push(pos);
                }
                assert_eq!(c.positions(bit), list.as_slice());
                assert_ne!(c.lists[c.group[bit] as usize].0 >> bit & 1, 0);
            }
        }
        assert_eq!(c.lists.len(), 64);
    }

    #[test]
    fn clobbers_are_in_register_order_across_classes() {
        for mask in [0, 1, 1u64 << 63, 0x80000001_80000001, 0x0102_0304_0506_0708, u64::MAX] {
            let set = RegSet(mask);
            let expected = (0..64).filter(|&bit| mask & (1u64 << bit) != 0);
            assert!(set.iter().map(PReg::bit).eq(expected));
        }
    }

    #[test]
    fn grouping_preserves_input_order_and_resets_empty_ranges() {
        let mut g = Groups::new(5, &[(2, 1u32), (0, 5), (2, 3), (2, 1), (4, 9)]);
        assert_eq!(g.of(0), &[5]);
        assert!(g.of(1).is_empty());
        assert_eq!(g.of(2), &[1, 3, 1]);
        assert!(g.of(3).is_empty());
        assert_eq!(g.of(4), &[9]);
        g.collect(2, [(1, 7)].into_iter());
        assert!(g.of(0).is_empty());
        assert_eq!(g.of(1), &[7]);
    }

    #[test]
    fn empty_chains_keep_cycles_and_the_paths_leading_into_them() {
        let next = [Some(1), Some(2), None, Some(0), Some(5), Some(4), Some(5), Some(7), Some(3)];
        let mut visits = [0; 9];
        let to = jump_targets(next.len(), |b| {
            visits[b] += 1;
            next[b]
        });
        assert_eq!(to, [2, 2, 2, 2, 4, 5, 6, 7, 2]);
        assert_eq!(visits, [1; 9]);
    }

    #[test]
    fn assigned_ranges_include_both_endpoints_and_exclude_gaps() {
        let mut list = Vec::new();
        assert!(!overlaps(&list, 0, u32::MAX));
        for (start, end, v) in [(7, 9, 3), (3, 3, 4), (12, 18, 8), (5, 6, 1)] {
            assign(&mut list, start, end, v);
        }
        assert_eq!(list, [(3, 3, 4), (5, 6, 1), (7, 9, 3), (12, 18, 8)]);
        for s in 0..=20 {
            let first = list.iter().position(|x| x.1 >= s).unwrap_or(list.len());
            assert_eq!(first_live(&list, s), first);
            for e in s..=20 {
                let hit = list.iter().any(|&(from, to, _)| from <= e && s <= to);
                assert_eq!(overlaps(&list, s, e), hit);
            }
        }
    }

    #[test]
    fn liveness_preserves_order_at_joins_redefinitions_and_back_edges() {
        // 0 -> {1, 2} -> 3 -> {1, 4}. Include a repeated predecessor.
        let preds = Groups::new(5, &[(1, 0), (1, 0), (2, 0), (3, 1), (3, 2), (1, 3), (4, 3)]);
        let (mut uses, mut defs) = (LiveRows::new(4), LiveRows::new(4));
        for (v, b) in [(0, 0), (1, 0), (0, 1), (1, 1), (2, 2), (3, 3)] {
            assert!(defs.add(v, b));
            assert!(!defs.add(v, b));
        }
        // Value 1 is read before being redefined in block 1. Value 2 stays local.
        for (v, b) in [(1, 1), (0, 3), (1, 4), (0, 4), (3, 4)] {
            assert!(uses.add(v, b));
            assert!(!uses.add(v, b));
        }
        let (ins, outs) = liveness(&preds, &[1, 0, 3], &uses, &defs, 5);
        let incoming: [&[u32]; 5] = [&[], &[1], &[1, 0], &[1, 0], &[1, 0, 3]];
        let outgoing: [&[u32]; 5] = [&[1, 0], &[1, 0], &[1, 0], &[1, 0, 3], &[]];
        for b in 0..5 {
            assert!(ins.of(b).eq(incoming[b].iter().copied()));
            assert!(outs.of(b).eq(outgoing[b].iter().copied()));
        }
    }

    #[test]
    fn removing_an_owner_leaves_the_other_segments_in_order() {
        let mut list = Vec::new();
        for i in 0..22 {
            assign(&mut list, 2 * i, 2 * i + 1, i % 2);
        }
        let many: Vec<_> = (0..11).map(|k| (4 * k, 4 * k + 1)).collect();
        unassign(&mut list, &many, 0);
        assert_eq!(list.len(), 11);
        assert!(list.iter().all(|x| x.2 == 1));
        assign(&mut list, 0, 1, 2);
        assign(&mut list, 8, 8, 2);
        assign(&mut list, 44, 44, 2);
        unassign(&mut list, &[(0, 1), (8, 8), (44, 44)], 2);
        assert!(list.iter().copied().eq((0..11).map(|k| (4 * k + 2, 4 * k + 3, 1))));
    }

    #[test]
    fn temporary_intervals_cover_loops_clobbers_and_late_uses() {
        #[derive(Clone, Debug)]
        struct Step(Vec<Operand>, RegSet);
        impl MachInst for Step {
            fn operands(&self, out: &mut Vec<Operand>) { out.extend_from_slice(&self.0); }
            fn clobbers(&self) -> RegSet { self.1 }
            fn is_call(&self) -> bool { !self.1.is_empty() }
        }

        let mut code = VCode::new();
        let [a, b, c, d, unused] = [(); 5].map(|_| code.new_vreg(RegClass::Int));
        let (r, s) = (PReg::int(0), PReg::int(1));
        let regs = RegInfo { order: [vec![r, s], vec![]], callee_saved: RegSet::of(&[s]), split: true };
        let none = RegSet::EMPTY;
        code.insts = vec![
            Step(vec![Operand::def_reg(a)], none),
            Step(vec![Operand::use_reg(a), Operand::def_fixed(b, r)], none),
            Step(vec![Operand::use_late(b), Operand::def_reg(c)], none),
            Step(vec![Operand::use_reg(c)], RegSet::of(&[r])),
            Step(vec![Operand::def_reg(d)], none),
            Step(vec![Operand::use_reg(d)], none),
        ];
        for (start, end, succs) in [(0, 1, vec![1]), (1, 4, vec![1, 2]), (4, 6, vec![])] {
            code.blocks.push(VBlock { params: vec![], start, end, succs, often: 1.0, cold: start == 1 });
        }
        let live = collect_liveness(&code, &mut Scratch::default());
        assert!(simple_body(&code, &regs, &live));
        code.blocks[1].often = 8.0;
        assert!(!simple_body(&code, &regs, &live));
        let weighted = allocate(&code, &regs);
        let temporary = allocate_for(&code, &regs, true);
        assert_eq!(weighted.locs, temporary.locs);
        assert_eq!(weighted.call_saves, temporary.call_saves);
        code.blocks[1].often = 1.0;
        // Alternate policies on the same thread to exercise scratch reuse.
        for quick in [true, false, true] {
            let alloc = allocate_for(&code, &regs, quick);
            check::check(&code, &alloc).unwrap();
            for (i, inst) in code.insts.iter().enumerate() {
                let expected = inst.0.iter().copied().filter(|o| matches!(alloc.loc(o.vreg), Loc::Stack(_)));
                assert!(alloc.spills_at(i).iter().map(|s| s.op).eq(expected));
                let saved = alloc.call_saves.iter().find(|x| x.0 == i as u32).map_or(&[][..], |x| &x.1[..]);
                assert_eq!(alloc.saves_at(i, inst), saved);
            }
            assert_ne!(alloc.loc_at(b, 2), alloc.loc_at(c, 2));
            assert_eq!(alloc.loc(unused), Loc::None);
            if quick {
                assert_ne!(alloc.loc(a), Loc::Reg(r));
                assert_eq!(alloc.num_slots, 1);
                assert!(alloc.call_saves.is_empty() && alloc.pieces.is_empty());
            }
        }
    }

    #[test]
    fn upward_exposed_modify_reads_the_value_from_the_preceding_block() {
        #[derive(Clone, Debug)]
        struct Step(Operand);
        impl MachInst for Step {
            fn operands(&self, out: &mut Vec<Operand>) {
                out.push(self.0);
            }
        }

        let mut code = VCode::new();
        let a = code.new_vreg(RegClass::Int);
        let b = code.new_vreg(RegClass::Int);
        code.insts = vec![
            Step(Operand::def_reg(a)), Step(Operand::def_reg(b)), Step(Operand::mod_reg(b)),
            Step(Operand::use_reg(a)), Step(Operand::use_reg(b)),
        ];
        for i in 0..code.insts.len() {
            let next = i + 1;
            let succs = if next < code.insts.len() { vec![next] } else { Vec::new() };
            code.blocks.push(VBlock { params: Vec::new(), start: i, end: next, succs, often: 1.0, cold: false });
        }
        let regs = RegInfo { order: [vec![PReg::int(0), PReg::int(1)], vec![]], callee_saved: RegSet::EMPTY, split: true };
        let live = collect_liveness(&code, &mut Scratch::default());
        assert!(!simple_body(&code, &regs, &live));
        for quick in [false, true] {
            let alloc = allocate_for(&code, &regs, quick);
            assert_eq!(alloc.loc(a), Loc::Reg(PReg::int(0)));
            assert_eq!(alloc.loc(b), Loc::Reg(PReg::int(1)));
            check::check(&code, &alloc).unwrap();
        }
    }
}
