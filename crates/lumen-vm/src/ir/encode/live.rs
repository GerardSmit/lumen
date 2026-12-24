//! Where registers hold a value that is still read.
//!
//! Most registers are written and read within one run of instructions. Only the others take part in
//! the search over the whole function, and a register has the ranges of instructions its value is
//! kept after instead of a place in a set for every instruction, so the cost follows the size of the
//! function.
use super::rewrite::{clobbers, Work};
use crate::ir::{successors, Flow, Handler, Op, Reg};
use std::cmp::Reverse;
use std::ops::{Deref, DerefMut, Index, IndexMut};

/// A set of the registers that more than one block needs, by their numbers in [`Live::crossing`].
#[repr(transparent)]
struct Row([u64]);

impl Row {
    fn of(words: &[u64]) -> &Row {
        // SAFETY: `Row` is a transparent wrapper of `[u64]`.
        unsafe { &*(words as *const [u64] as *const Row) }
    }
    fn of_mut(words: &mut [u64]) -> &mut Row {
        // SAFETY: `Row` is a transparent wrapper of `[u64]`.
        unsafe { &mut *(words as *mut [u64] as *mut Row) }
    }
    fn insert(&mut self, i: usize) { self.0[i / 64] |= 1 << (i % 64); }
    fn remove(&mut self, i: usize) { self.0[i / 64] &= !(1 << (i % 64)); }
    fn has(&self, i: usize) -> bool { self.0[i / 64] >> (i % 64) & 1 != 0 }
    fn union(&mut self, other: &Row) { self.0.iter_mut().zip(&other.0).for_each(|(a, b)| *a |= b); }
    fn subtract(&mut self, other: &Row) { self.0.iter_mut().zip(&other.0).for_each(|(a, b)| *a &= !b); }
    fn copy(&mut self, other: &Row) { self.0.copy_from_slice(&other.0); }
    fn clear(&mut self) { self.0.fill(0); }
    fn iter(&self) -> impl Iterator<Item = usize> + '_ { self.0.iter().enumerate().flat_map(|(w, &bits)| each_bit(w, bits)) }
    /// What is in this set and not in the other.
    fn without<'a>(&'a self, other: &'a Row) -> impl Iterator<Item = usize> + 'a {
        self.0.iter().zip(&other.0).enumerate().flat_map(|(w, (&a, &b))| each_bit(w, a & !b))
    }
}

/// The numbers of the set bits in word `w` of a set.
pub(super) fn each_bit(w: usize, bits: u64) -> impl Iterator<Item = usize> {
    let mut rest = bits;
    std::iter::from_fn(move || {
        (rest != 0).then(|| {
            let b = rest.trailing_zeros() as usize;
            rest &= rest - 1;
            w * 64 + b
        })
    })
}

struct Bits(Vec<u64>);

impl Bits {
    fn new(len: usize) -> Self { Self(vec![0; len.div_ceil(64)]) }
}

impl Deref for Bits {
    type Target = Row;
    fn deref(&self) -> &Row { Row::of(&self.0) }
}

impl DerefMut for Bits {
    fn deref_mut(&mut self) -> &mut Row { Row::of_mut(&mut self.0) }
}

/// One set for every block, in one block of memory.
struct Rows {
    words: usize,
    data: Vec<u64>,
}

impl Rows {
    fn new(rows: usize, len: usize) -> Self {
        let words = len.div_ceil(64);
        Self { words, data: vec![0; rows * words] }
    }
}

impl Index<usize> for Rows {
    type Output = Row;
    fn index(&self, at: usize) -> &Row { Row::of(&self.data[at * self.words..(at + 1) * self.words]) }
}

impl IndexMut<usize> for Rows {
    fn index_mut(&mut self, at: usize) -> &mut Row { Row::of_mut(&mut self.data[at * self.words..(at + 1) * self.words]) }
}

/// A list for every instruction or register, in one block of memory.
#[derive(Default)]
pub(super) struct Lists<T> {
    starts: Vec<u32>,
    items: Vec<T>,
}

impl<T: Copy + Default> Lists<T> {
    fn with_capacity(n: usize) -> Self { Self { starts: Vec::with_capacity(n + 1), items: Vec::with_capacity(n * 2) } }
    /// Starts the next list.
    fn next(&mut self) { self.starts.push(self.items.len() as u32); }
    fn push(&mut self, item: T) { self.items.push(item); }
    fn finish(&mut self) { self.starts.push(self.items.len() as u32); }

    /// The entries by the number in front of them, each list in the order of the entries.
    pub fn group(lists: usize, entries: &[(u32, T)]) -> Self {
        let mut starts = vec![0u32; lists + 1];
        for e in entries { starts[e.0 as usize + 1] += 1; }
        for k in 0..lists { starts[k + 1] += starts[k]; }
        let mut fill = starts.clone();
        let mut items = vec![T::default(); entries.len()];
        for &(k, item) in entries {
            items[fill[k as usize] as usize] = item;
            fill[k as usize] += 1;
        }
        Self { starts, items }
    }
    /// The items of all lists.
    pub fn all(&self) -> &[T] { &self.items }
}

impl<T> Index<usize> for Lists<T> {
    type Output = [T];
    fn index(&self, at: usize) -> &[T] { &self.items[self.starts[at] as usize..self.starts[at + 1] as usize] }
}

pub(super) struct Live {
    /// By instruction.
    pub uses: Lists<Reg>,
    pub defs: Lists<Reg>,
    /// The handlers that an error in the instruction can continue at.
    pub caught: Vec<Vec<Handler>>,
    /// By register: the instructions after which its value is still read, also by a handler that an
    /// error in them continues at, as ranges of their first and last one. The last range comes first.
    pub kept: Lists<(u32, u32)>,
    /// By register: the first instruction that writes it, or that starts with a value in it that is
    /// read. The number of instructions without one.
    pub first: Vec<u32>,
    /// By block: what is read from its start on.
    entering: Rows,
    /// By the first instruction of a block: its number.
    block: Vec<u32>,
    /// The registers in the sets of blocks.
    crossing: Vec<Reg>,
}

impl Live {
    /// The registers that hold a value that is read from instruction `at` on, which control reaches
    /// by a branch or an error, or which is the first one.
    pub fn entering(&self, at: usize) -> impl Iterator<Item = Reg> + '_ {
        self.entering[self.block[at] as usize].iter().map(|c| self.crossing[c])
    }

    /// Whether the value of `r` is still read after instruction `at`.
    pub fn read_after(&self, at: usize, r: Reg) -> bool {
        let (at, ranges) = (at as u32, &self.kept[r]);
        ranges.get(ranges.partition_point(|range| range.0 > at)).is_some_and(|range| range.1 >= at)
    }

    /// Whether `r` has a value that instruction `at` does not write and that is read after it.
    pub fn survives(&self, at: usize, r: Reg) -> bool { self.read_after(at, r) && !self.defs[at].contains(&r) }
}

/// Adds the registers an instruction reads and writes.
fn effects(w: &Work, at: usize, uses: &mut Lists<Reg>, defs: &mut Lists<Reg>) {
    let op = &w.f.code[at].op;
    uses.next();
    defs.next();
    op.visit(&mut |r, written| if written { defs.push(r) } else { uses.push(r) });
    if let Some(position) = w.paired(op).map(|r| r + 1) {
        if !matches!(op, Op::Iterate { .. }) { uses.push(position); }
        if matches!(op, Op::Iterate { .. } | Op::Next { .. }) { defs.push(position); }
    }
    if let Op::ForInNext { .. } = op { clobbers(op).into_iter().for_each(|r| defs.push(r)); }
    if let Some(&a) = w.anchors.get(&at) { uses.push(a); }
    if let Some(&o) = w.outs.get(&at) { defs.push(o); }
}

const NONE: u32 = u32::MAX;

/// Variables that debuggers show keep their value as long as they are visible when `shown`.
pub(super) fn analyze(w: &Work, shown: bool) -> Result<Live, String> {
    let f = &w.f;
    let (n, regs) = (f.code.len(), f.regs);
    let flow = Flow::of(f)?;
    let mut caught: Vec<Vec<Handler>> = vec![vec![]; n];
    for &((state, at), _) in &flow.nodes {
        if let Some(h) = flow.handlers(state).last() {
            if !caught[at].contains(h) { caught[at].push(*h); }
        }
    }
    let (mut uses, mut defs) = (Lists::with_capacity(n), Lists::with_capacity(n));
    for at in 0..n { effects(w, at, &mut uses, &mut defs); }
    uses.finish();
    defs.finish();

    // Blocks are runs of instructions that only fall through to the next and share their handlers.
    let mut leader = vec![false; n + 1];
    leader[0] = true;
    for (at, i) in f.code.iter().enumerate() {
        if let Some(to) = i.op.target() {
            leader[to] = true;
            leader[at + 1] = true;
        }
        if i.op.ends() { leader[at + 1] = true; }
        if let Op::Enter { handler, .. } = i.op { leader[handler] = true; }
        for h in &caught[at] { leader[h.at] = true; }
        if at > 0 && caught[at] != caught[at - 1] { leader[at] = true; }
    }
    if let Some(h) = f.frame_handler { leader[h.at] = true; }
    let starts: Vec<usize> = (0..n).filter(|&at| leader[at]).collect();
    let nb = starts.len();
    let mut block = vec![NONE; n];
    for (b, &s) in starts.iter().enumerate() { block[s] = b as u32; }
    let end = |b: usize| starts.get(b + 1).copied().unwrap_or(n);

    // A register is of one block when that writes it first and no other one names it.
    let mut home = vec![NONE; regs];
    let mut crosses = vec![false; regs];
    for b in 0..nb {
        for at in starts[b]..end(b) {
            for &u in &uses[at] { crosses[u] |= home[u] != b as u32; }
            for &d in &defs[at] {
                crosses[d] |= home[d] != NONE && home[d] != b as u32;
                home[d] = b as u32;
            }
        }
    }
    if shown { for l in &f.locals { crosses[l.reg] = true; } }
    let crossing: Vec<Reg> = (0..regs).filter(|&r| crosses[r]).collect();
    let mut column = vec![NONE; regs];
    for (c, &r) in crossing.iter().enumerate() { column[r] = c as u32; }
    let columns = |list: &[Reg], set: &mut dyn FnMut(usize)| for &r in list { if column[r] != NONE { set(column[r] as usize); } };

    // Each block reads what it reads before writing it, what is read after it that it does not write,
    // and what a handler it continues at reads.
    let cols = crossing.len();
    let (mut gen, mut kill) = (Rows::new(nb, cols), Rows::new(nb, cols));
    for b in 0..nb {
        let (gen, kill) = (&mut gen[b], &mut kill[b]);
        for at in (starts[b]..end(b)).rev() {
            columns(&defs[at], &mut |d| { gen.remove(d); kill.insert(d); });
            columns(&uses[at], &mut |u| gen.insert(u));
        }
    }
    let mut entering = Rows::new(nb, cols);
    let (mut norm, mut exc, mut live) = (Bits::new(cols), Bits::new(cols), Bits::new(cols));
    let leaving = |b: usize, entering: &Rows, norm: &mut Row, exc: &mut Row| {
        let last = end(b) - 1;
        norm.clear();
        exc.clear();
        for s in successors(last, &f.code[last].op).filter(|&s| s < n) { norm.union(&entering[block[s] as usize]); }
        for h in &caught[starts[b]] {
            let read = &entering[block[h.at] as usize];
            let own = Some(column[h.value]).filter(|&c| c != NONE).map(|c| c as usize).filter(|&c| read.has(c) && !exc.has(c));
            exc.union(read);
            if let Some(c) = own { exc.remove(c); }
        }
    };
    let mut changed = true;
    while changed {
        changed = false;
        for b in (0..nb).rev() {
            leaving(b, &entering, &mut norm, &mut exc);
            live.copy(&norm);
            live.subtract(&kill[b]);
            live.union(&gen[b]);
            live.union(&exc);
            if live.0 != entering[b].0 {
                entering[b].copy(&live);
                changed = true;
            }
        }
    }

    // Backwards through the function: a read starts a range, whose end is the instruction in front of
    // it, and a write or a block that does not take part in it closes the range.
    let mut kept: Vec<(u32, (u32, u32))> = Vec::with_capacity(n * 2);
    let mut first = vec![n as u32; regs];
    // By register with an open range: the instruction behind its last one.
    let mut open = vec![NONE; regs];
    let none = Bits::new(cols);
    for b in (0..=nb).rev() {
        let behind: &Row = if b == nb { &none } else { &entering[b] };
        let edge = if b == nb { n } else { starts[b] } as u32;
        norm.clear();
        exc.clear();
        if b > 0 { leaving(b - 1, &entering, &mut norm, &mut exc); }
        norm.union(&exc);
        for c in behind.without(&norm) {
            let r = crossing[c];
            let to = std::mem::replace(&mut open[r], NONE);
            if to > edge { kept.push((r as u32, (edge, to - 1))); }
            first[r] = edge;
        }
        for c in norm.without(behind) { open[crossing[c]] = edge; }
        if b == 0 { break; }
        let guarded = !caught[starts[b - 1]].is_empty();
        for at in (starts[b - 1]..end(b - 1)).rev() {
            for &d in &defs[at] {
                first[d] = at as u32;
                if open[d] == NONE || guarded && column[d] != NONE && exc.has(column[d] as usize) { continue; }
                kept.push((d as u32, (at as u32, open[d] - 1)));
                open[d] = NONE;
            }
            for &u in &uses[at] {
                if open[u] != NONE { continue; }
                open[u] = at as u32;
                first[u] = at as u32;
            }
        }
    }
    if shown && !f.locals.is_empty() {
        for l in f.locals.iter().filter(|l| l.from < l.to.min(n)) {
            kept.push((l.reg as u32, (l.from as u32, l.to.min(n) as u32 - 1)));
            first[l.reg] = first[l.reg].min(l.from as u32);
            let blocks = starts.partition_point(|&s| s < l.from)..starts.partition_point(|&s| s < l.to);
            for b in blocks { entering[b].insert(column[l.reg] as usize); }
        }
        kept.sort_unstable_by_key(|&(r, (from, _))| (r, Reverse(from)));
        kept.dedup_by(|early, late| {
            let overlap = early.0 == late.0 && early.1 .1 >= late.1 .0;
            if overlap { late.1 = (early.1 .0, late.1 .1.max(early.1 .1)); }
            overlap
        });
    }
    Ok(Live { uses, defs, caught, kept: Lists::group(regs, &kept), first, entering, block, crossing })
}
