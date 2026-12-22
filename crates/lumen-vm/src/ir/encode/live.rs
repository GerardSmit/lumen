//! Which registers hold a value that is still read, before and after every instruction.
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

/// One set of registers for every instruction, in one block of memory.
pub(super) struct Rows {
    words: usize,
    data: Vec<u64>,
}

impl Rows {
    fn new(rows: usize, regs: usize) -> Self {
        let words = regs.div_ceil(64);
        Self { words, data: vec![0; rows * words] }
    }
    pub fn len(&self) -> usize { if self.words == 0 { 0 } else { self.data.len() / self.words } }
}

impl Index<usize> for Rows {
    type Output = Row;
    fn index(&self, at: usize) -> &Row { Row::of(&self.data[at * self.words..(at + 1) * self.words]) }
}

impl IndexMut<usize> for Rows {
    fn index_mut(&mut self, at: usize) -> &mut Row { Row::of_mut(&mut self.data[at * self.words..(at + 1) * self.words]) }
}

impl Live {
    /// Variables that debuggers show keep their value as long as they are visible.
    pub fn show(&mut self, locals: &[Local]) {
        for l in locals {
            for at in l.from..l.to.min(self.out.len()) {
                self.into[at].insert(l.reg);
                self.out[at].insert(l.reg);
            }
        }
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
    pub into: Rows,
    /// What is read after the instruction, also by a handler that an error in it continues at.
    pub out: Rows,
    /// The handlers that an error in the instruction can continue at.
    pub caught: Vec<Vec<Handler>>,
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

pub(super) fn analyze(w: &Work) -> Result<Live, String> {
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
        if at > 0 && caught[at] != caught[at - 1] { leader[at] = true; }
    }
    let starts: Vec<usize> = (0..n).filter(|&at| leader[at]).collect();
    let nb = starts.len();
    let mut block = vec![0u32; n];
    for (b, &s) in starts.iter().enumerate() { block[s] = b as u32; }
    let end = |b: usize| starts.get(b + 1).copied().unwrap_or(n);
    let (mut gen, mut kill) = (Rows::new(nb, regs), Rows::new(nb, regs));
    for b in 0..nb {
        for at in (starts[b]..end(b)).rev() {
            for &d in &defs[at] { gen[b].remove(d); kill[b].insert(d); }
            for &u in &uses[at] { gen[b].insert(u); }
        }
    }
    let mut into_block = Rows::new(nb, regs);
    let (mut norm, mut exc, mut live) = (Bits::new(regs), Bits::new(regs), Bits::new(regs));
    let leaving = |b: usize, into_block: &Rows, norm: &mut Row, exc: &mut Row| {
        let last = end(b) - 1;
        norm.clear();
        exc.clear();
        for s in successors(last, &f.code[last].op).filter(|&s| s < n) { norm.union(&into_block[block[s] as usize]); }
        for h in &caught[starts[b]] {
            let read = &into_block[block[h.at] as usize];
            if read.has(h.value) {
                let had = exc.has(h.value);
                exc.union(read);
                if !had { exc.remove(h.value); }
            } else {
                exc.union(read);
            }
        }
    };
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
                changed = true;
            }
        }
    }
    let mut into = Rows::new(n, regs);
    let mut out = Rows::new(n, regs);
    for b in 0..nb {
        leaving(b, &into_block, &mut norm, &mut exc);
        for at in (starts[b]..end(b)).rev() {
            live.copy(&norm);
            defs[at].iter().for_each(|&d| live.remove(d));
            live.union(&exc);
            uses[at].iter().for_each(|&u| live.insert(u));
            norm.union(&exc);
            out[at].copy(&norm);
            into[at].copy(&live);
            norm.copy(&live);
        }
    }
    Ok(Live { uses, defs, into, out, caught })
}
