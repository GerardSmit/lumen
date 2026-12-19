//! Which registers hold a value that is still read, before and after every instruction.
use super::rewrite::{clobbers, Work};
use crate::ir::{successors, Flow, Handler, Local, Op, Reg};
use std::ops::{Deref, DerefMut, Index, IndexMut};

/// A set of registers.
#[repr(transparent)]
pub(super) struct Row([u64]);

impl Row {
    fn of(words: &[u64]) -> &Row {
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
    pub fn union(&mut self, other: &Row) { self.0.iter_mut().zip(&other.0).for_each(|(a, b)| *a |= b); }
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
    let mut into = Rows::new(n, regs);
    let mut out = Rows::new(n, regs);
    let (mut norm, mut exc, mut live, mut read) = (Bits::new(regs), Bits::new(regs), Bits::new(regs), Bits::new(regs));
    let mut changed = true;
    while changed {
        changed = false;
        for at in (0..n).rev() {
            norm.clear();
            exc.clear();
            for s in successors(at, &f.code[at].op) { norm.union(&into[s]); }
            for h in &caught[at] {
                if into[h.at].has(h.value) {
                    read.copy(&into[h.at]);
                    read.remove(h.value);
                    exc.union(&read);
                } else {
                    exc.union(&into[h.at]);
                }
            }
            live.copy(&norm);
            defs[at].iter().for_each(|&d| live.remove(d));
            live.union(&exc);
            uses[at].iter().for_each(|&u| live.insert(u));
            norm.union(&exc);
            out[at].copy(&norm);
            if live.0 != into[at].0 {
                into[at].copy(&live);
                changed = true;
            }
        }
    }
    Ok(Live { uses, defs, into, out, caught })
}
