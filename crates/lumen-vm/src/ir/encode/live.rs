//! Which registers hold a value that is still read, before every block and after every instruction.
use super::rewrite::{clobbers, Work};
use crate::ir::{successors, Flow, Handler, Local, Op, Reg};
use std::ops::{Deref, DerefMut, Index, IndexMut};

/// A set of registers.
#[repr(transparent)]
pub(super) struct Row([u64]);

impl Row {
    pub fn of(words: &[u64]) -> &Row {
        // SAFETY: `Row` is a transparent wrapper of `[u64]`.
        unsafe { &*(words as *const [u64] as *const Row) }
    }
    fn of_mut(words: &mut [u64]) -> &mut Row {
        // SAFETY: `Row` is a transparent wrapper of `[u64]`.
        unsafe { &mut *(words as *mut [u64] as *mut Row) }
    }
    pub fn insert(&mut self, i: usize) { self.0[i / 64] |= 1 << (i % 64); }
    pub fn remove(&mut self, i: usize) { self.0[i / 64] &= !(1 << (i % 64)); }
    pub fn has(&self, i: usize) -> bool { self.0[i / 64] >> (i % 64) & 1 != 0 }
    pub fn words(&self) -> &[u64] { &self.0 }
    pub fn union(&mut self, other: &Row) { self.0.iter_mut().zip(&other.0).for_each(|(a, b)| *a |= b); }
    /// Calls `f` with the registers of the set that `seen` does not have yet, and adds them to it.
    pub fn each_new(&self, seen: &mut Row, mut f: impl FnMut(usize)) {
        for (w, (&bits, s)) in self.0.iter().zip(seen.0.iter_mut()).enumerate() {
            let mut rest = bits & !*s;
            *s |= bits;
            while rest != 0 {
                f(w * 64 + rest.trailing_zeros() as usize);
                rest &= rest - 1;
            }
        }
    }
    fn subtract(&mut self, other: &Row) { self.0.iter_mut().zip(&other.0).for_each(|(a, b)| *a &= !b); }
    fn copy(&mut self, other: &Row) { self.0.copy_from_slice(&other.0); }
    pub fn clear(&mut self) { self.0.fill(0); }
    pub fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        self.0.iter().enumerate().flat_map(|(w, &bits)| {
            let mut rest = bits;
            std::iter::from_fn(move || {
                (rest != 0).then(|| {
                    let b = rest.trailing_zeros() as usize;
                    rest &= rest - 1;
                    w * 64 + b
                })
            })
        })
    }
}

/// A set of registers on its own.
pub(super) struct Bits(Vec<u64>);

impl Bits {
    pub fn new(len: usize) -> Self { Self(vec![0; len.div_ceil(64)]) }
}

impl Deref for Bits {
    type Target = Row;
    fn deref(&self) -> &Row { Row::of(&self.0) }
}

impl DerefMut for Bits {
    fn deref_mut(&mut self) -> &mut Row { Row::of_mut(&mut self.0) }
}

/// Rows of bits, in one block of memory.
struct Rows {
    words: usize,
    data: Vec<u64>,
}

impl Rows {
    fn new(rows: usize, regs: usize) -> Self {
        let words = regs.div_ceil(64);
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

/// The most registers of a function whose sets are rows of bits. A function has as many registers
/// as values, so in a long one a row of bits for every instruction takes the square of its length.
/// Few of its values are alive at once, though: its sets are sorted lists.
const DENSE: usize = 512;

/// One of the [`Sets`].
#[derive(Clone, Copy)]
pub(super) enum Set<'a> {
    Bits(&'a Row),
    /// What is in either list, both sorted.
    Lists(&'a [u32], &'a [u32]),
}

/// What is in `a` or `b`, both sorted, in order.
fn merged<'a>(mut a: &'a [u32], mut b: &'a [u32]) -> impl Iterator<Item = Reg> + 'a {
    std::iter::from_fn(move || {
        let r = match (a.first(), b.first()) {
            (Some(&x), Some(&y)) => x.min(y),
            (x, y) => *x.or(y)?,
        };
        if a.first() == Some(&r) { a = &a[1..]; }
        if b.first() == Some(&r) { b = &b[1..]; }
        Some(r as Reg)
    })
}

impl<'a> Set<'a> {
    fn parts(self) -> (&'a Row, &'a [u32], &'a [u32]) {
        match self {
            Set::Bits(row) => (row, &[], &[]),
            Set::Lists(a, b) => (Row::of(&[]), a, b),
        }
    }
    pub fn has(self, r: Reg) -> bool {
        match self {
            Set::Bits(row) => row.has(r),
            Set::Lists(a, b) => a.binary_search(&(r as u32)).is_ok() || b.binary_search(&(r as u32)).is_ok(),
        }
    }
    pub fn iter(self) -> impl Iterator<Item = Reg> + 'a {
        let (row, a, b) = self.parts();
        row.iter().chain(merged(a, b))
    }
    /// Calls `f` with the registers of the set that `seen` does not have yet, and adds them to it.
    pub fn each_new(self, seen: &mut Row, mut f: impl FnMut(Reg)) {
        let (row, a, b) = self.parts();
        row.each_new(seen, &mut f);
        for r in merged(a, b) {
            if seen.has(r) { continue; }
            seen.insert(r);
            f(r);
        }
    }
}

/// Sets of registers. They are made from the last to the first.
enum Sets {
    Bits(Rows),
    /// `starts`: where the list of a set starts in `regs`, its length, and which of `shown` is with it. Many
    /// instructions in a row show the same variables, which are in `regs` once.
    Lists { count: usize, starts: Vec<(u32, u32, u32)>, regs: Vec<u32>, shown: Vec<std::ops::Range<u32>>, turn: u32 },
}

impl Sets {
    fn new(count: usize, regs: usize, dense: bool) -> Self {
        if dense { return Sets::Bits(Rows::new(count, regs)); }
        Sets::Lists { count, starts: Vec::with_capacity(count), regs: vec![], shown: vec![], turn: 0 }
    }
    fn get(&self, at: usize) -> Set<'_> {
        match self {
            Sets::Bits(rows) => Set::Bits(&rows[at]),
            Sets::Lists { count, starts, regs, shown, .. } => {
                let (from, len, of) = starts[count - 1 - at];
                let shown = &shown[of as usize];
                Set::Lists(&regs[from as usize..(from + len) as usize], &regs[shown.start as usize..shown.end as usize])
            }
        }
    }
    fn list(&mut self, set: &[u32], visible: &Shown<'_>) {
        let Sets::Lists { starts, regs, shown, turn, .. } = self else { return };
        if shown.is_empty() || *turn != visible.turn {
            let from = regs.len() as u32;
            regs.extend_from_slice(&visible.regs);
            shown.push(from..regs.len() as u32);
            *turn = visible.turn;
        }
        starts.push((regs.len() as u32, set.len() as u32, shown.len() as u32 - 1));
        regs.extend_from_slice(set);
    }
    fn row(&mut self, at: usize, set: &Row, visible: &Shown<'_>) {
        let Sets::Bits(rows) = self else { return };
        let row = &mut rows[at];
        row.copy(set);
        visible.regs.iter().for_each(|&r| row.insert(r as usize));
    }
}

/// The variables that debuggers show, which keep their value as long as they are visible.
struct Shown<'a> {
    /// Those that end before the current instruction, the last one behind.
    rest: Vec<&'a Local>,
    here: Vec<&'a Local>,
    /// The registers of those in `here`, sorted, and how often they changed.
    regs: Vec<u32>,
    turn: u32,
}

impl<'a> Shown<'a> {
    fn new(locals: &'a [Local]) -> Self {
        let mut rest: Vec<&Local> = locals.iter().collect();
        rest.sort_by_key(|l| l.to);
        Self { rest, here: vec![], regs: vec![], turn: 0 }
    }
    /// What is visible at an instruction. Must be asked from the last to the first.
    fn at(&mut self, at: usize) -> &Self {
        let mut changed = false;
        while self.rest.last().is_some_and(|l| l.to > at) {
            self.here.extend(self.rest.pop());
            changed = true;
        }
        let before = self.here.len();
        self.here.retain(|l| l.from <= at);
        if changed || self.here.len() != before {
            self.regs.clear();
            self.regs.extend(self.here.iter().map(|l| l.reg as u32));
            self.regs.sort_unstable();
            self.regs.dedup();
            self.turn += 1;
        }
        self
    }
}

/// A list of registers for every instruction, in one block of memory.
#[derive(Default)]
pub(super) struct Lists {
    starts: Vec<u32>,
    regs: Vec<Reg>,
}

impl Lists {
    fn with_capacity(n: usize) -> Self { Self { starts: Vec::with_capacity(n + 1), regs: Vec::with_capacity(n * 2) } }
    /// Starts the list of the next instruction.
    fn next(&mut self) { self.starts.push(self.regs.len() as u32); }
    fn push(&mut self, r: Reg) { self.regs.push(r); }
    fn finish(&mut self) { self.starts.push(self.regs.len() as u32); }
}

impl Index<usize> for Lists {
    type Output = [Reg];
    fn index(&self, at: usize) -> &[Reg] { &self.regs[self.starts[at] as usize..self.starts[at + 1] as usize] }
}

pub(super) struct Live {
    pub uses: Lists,
    pub defs: Lists,
    /// The number of the block that starts at an instruction.
    block: Vec<u32>,
    into: Sets,
    out: Sets,
    /// The handlers that an error in the instruction can continue at.
    pub caught: Vec<Vec<Handler>>,
}

impl Live {
    /// A lower bound on peak liveness in a large function. The two lists may overlap.
    /// For small functions the graph allocator is cheap enough at any pressure.
    pub fn pressure(&self) -> usize {
        let Sets::Lists { starts, shown, .. } = &self.out else { return 0 };
        let used = starts.iter().map(|&(_, len, _)| len).max().unwrap_or(0);
        let visible = shown.iter().map(|range| range.end - range.start).max().unwrap_or(0);
        used.max(visible) as usize
    }

    /// What is read from an instruction on that starts a block: the first one, and every one where
    /// control arrives from elsewhere.
    pub fn entering(&self, at: usize) -> Set<'_> {
        debug_assert!(at == 0 || self.block[at] != 0, "no block starts at {at}");
        self.into.get(self.block[at] as usize)
    }
    /// What is read after the instruction, also by a handler that an error in it continues at.
    pub fn out(&self, at: usize) -> Set<'_> { self.out.get(at) }
    /// The instructions that start a block.
    pub fn starts(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.block.len()).filter(|&at| at == 0 || self.block[at] != 0)
    }
}

/// Adds the registers an instruction reads and writes.
fn effects(w: &Work, at: usize, uses: &mut Lists, defs: &mut Lists) {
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

/// The live registers of a function, and as if they were read those of `shown` where they are visible.
pub(super) fn analyze(w: &Work, shown: &[Local]) -> Result<Live, String> { sets(w, shown, w.f.regs <= DENSE) }

/// Splitting joins values only at block entries. It needs no instruction output sets or debugger roots.
pub(super) fn entries(w: &Work) -> Result<Live, String> { collect(w, None, w.f.regs <= DENSE) }

/// [`analyze`] with rows of bits, or else with lists.
pub(super) fn sets(w: &Work, shown: &[Local], dense: bool) -> Result<Live, String> {
    collect(w, Some(shown), dense)
}

fn collect(w: &Work, shown: Option<&[Local]>, dense: bool) -> Result<Live, String> {
    let f = &w.f;
    let (n, regs) = (f.code.len(), f.regs);
    let flow = Flow::of(f)?;
    let mut caught: Vec<Vec<Handler>> = vec![vec![]; n];
    if !flow.plain() {
        for &((state, at), _) in &flow.nodes {
            if let Some(h) = flow.handlers(state).last() {
                if !caught[at].contains(h) { caught[at].push(*h); }
            }
        }
    }
    let (mut uses, mut defs) = (Lists::with_capacity(n), Lists::with_capacity(n));
    for at in 0..n { effects(w, at, &mut uses, &mut defs); }
    uses.finish();
    defs.finish();
    // The fixpoint runs over blocks: runs of instructions that only fall through to the next and
    // share their handlers. Each block reads what it reads before writing it, and what is read
    // after it that it does not write, and what a handler it continues at reads.
    let mut leader = vec![false; n + 1];
    leader[0] = true;
    for at in 0..n {
        let mut falls = 0;
        let mut others = false;
        for s in successors(at, &f.code[at].op) {
            if s == at + 1 { falls += 1 } else if s < n { leader[s] = true; others = true; }
        }
        if falls != 1 || others { leader[at + 1] = true; }
        for h in &caught[at] { leader[h.at] = true; }
        match f.code[at].op {
            Op::Enter { handler, .. } => leader[handler] = true,
            ref op => if let Some(to) = op.target() { leader[to] = true; },
        }
        if at > 0 && caught[at] != caught[at - 1] { leader[at] = true; }
    }
    if let Some(h) = f.frame_handler { leader[h.at] = true; }
    let starts: Vec<usize> = (0..n).filter(|&at| leader[at]).collect();
    let nb = starts.len();
    let mut block = vec![0u32; n];
    for (b, &s) in starts.iter().enumerate() { block[s] = b as u32; }
    let end = |b: usize| starts.get(b + 1).copied().unwrap_or(n);
    // Between blocks only registers count that some block reads before writing them.
    let crossing: Vec<u32> = if dense { vec![] } else {
        let mut crosses = vec![false; regs];
        let mut written = vec![u32::MAX; regs];
        for b in 0..nb {
            for at in starts[b]..end(b) {
                for &u in &uses[at] { if written[u] != b as u32 { crosses[u] = true; } }
                for &d in &defs[at] { written[d] = b as u32; }
            }
        }
        (0..regs as u32).filter(|&r| crosses[r as usize]).collect()
    };
    let mut column = vec![u32::MAX; if dense { 0 } else { regs }];
    for (k, &r) in crossing.iter().enumerate() { column[r as usize] = k as u32; }
    let place = |r: Reg| if dense { Some(r) } else { Some(column[r] as usize).filter(|&k| k != u32::MAX as usize) };
    let width = if dense { regs } else { crossing.len() };

    let (mut gen, mut kill) = (Rows::new(nb, width), Rows::new(nb, width));
    for b in 0..nb {
        for at in (starts[b]..end(b)).rev() {
            for d in defs[at].iter().filter_map(|&d| place(d)) { gen[b].remove(d); kill[b].insert(d); }
            for u in uses[at].iter().filter_map(|&u| place(u)) { gen[b].insert(u); }
        }
    }
    let mut into_block = Rows::new(nb, width);
    let (mut norm, mut exc, mut live) = (Bits::new(width), Bits::new(width), Bits::new(width));
    let leaving = |b: usize, into_block: &Rows, norm: &mut Row, exc: &mut Row| {
        let last = end(b) - 1;
        norm.clear();
        exc.clear();
        for s in successors(last, &f.code[last].op).filter(|&s| s < n) { norm.union(&into_block[block[s] as usize]); }
        for h in &caught[starts[b]] {
            let read = &into_block[block[h.at] as usize];
            match place(h.value).filter(|&v| read.has(v)) {
                Some(value) => {
                    let had = exc.has(value);
                    exc.union(read);
                    if !had { exc.remove(value); }
                }
                None => exc.union(read),
            }
        }
    };
    // What the blocks behind a block read is known before it, so only one that an earlier or the same
    // block continues at can change what others read.
    let mut back = vec![false; nb];
    for b in 0..nb {
        let last = end(b) - 1;
        let mut enter = |to: usize| if to < n && block[to] as usize <= b { back[block[to] as usize] = true; };
        successors(last, &f.code[last].op).for_each(&mut enter);
        caught[starts[b]].iter().for_each(|h| enter(h.at));
    }
    let mut changed = true;
    while changed {
        changed = false;
        for b in (0..nb).rev() {
            leaving(b, &into_block, &mut norm, &mut exc);
            live.copy(&norm);
            live.subtract(&kill[b]);
            live.union(&gen[b]);
            live.union(&exc);
            if live.0 != into_block[b].0 {
                into_block[b].copy(&live);
                changed |= back[b];
            }
        }
    }
    drop((gen, kill));
    let Some(shown) = shown else {
        let into = if dense {
            Sets::Bits(into_block)
        } else {
            let mut into = Sets::new(nb, regs, false);
            let mut list = Vec::new();
            let hidden = Shown::new(&[]);
            for b in (0..nb).rev() {
                list.clear();
                list.extend(into_block[b].iter().map(|k| crossing[k]));
                into.list(&list, &hidden);
            }
            into
        };
        return Ok(Live { uses, defs, block, into, out: Sets::new(0, regs, dense), caught });
    };
    let (mut into, mut out) = (Sets::new(nb, regs, dense), Sets::new(n, regs, dense));
    let mut shown = Shown::new(shown);
    let mut list: Vec<u32> = vec![];
    for b in (0..nb).rev() {
        leaving(b, &into_block, &mut norm, &mut exc);
        norm.union(&exc);
        list.clear();
        if !dense { list.extend(norm.iter().map(|k| crossing[k])); }
        for at in (starts[b]..end(b)).rev() {
            if dense {
                out.row(at, &norm, shown.at(at));
                for &d in &defs[at] { if !exc.has(d) { norm.remove(d); } }
                for &u in &uses[at] { norm.insert(u); }
                continue;
            }
            out.list(&list, shown.at(at));
            for &d in &defs[at] {
                if place(d).is_some_and(|k| exc.has(k)) { continue; }
                if let Ok(k) = list.binary_search(&(d as u32)) { list.remove(k); }
            }
            for &u in &uses[at] {
                if let Err(k) = list.binary_search(&(u as u32)) { list.insert(k, u as u32); }
            }
        }
        if dense { into.row(b, &norm, shown.at(starts[b])) } else { into.list(&list, shown.at(starts[b])) }
    }
    Ok(Live { uses, defs, block, into, out, caught })
}
