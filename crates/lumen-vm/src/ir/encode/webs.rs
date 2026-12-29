//! Gives values that only share a register of the IR a register of their own.
//!
//! Frontends use a register again once nothing reads its value any more. Taken as one value, such a
//! register would be alive nearly everywhere, and whatever one of its values needs of the registers
//! around it would bind the others too.
use super::live::{self, Live};
use super::rewrite::{regs_mut, runs, Work};
use crate::ir::{Op, Reg};
use std::collections::{BTreeMap, BTreeSet};

/// Instructions times values from which a function keeps the registers of the IR. Following every
/// value of a function that big costs more memory and time than better registers save.
const HUGE: usize = 1 << 30;

/// Values that must share a register form a set, which one of them stands for.
#[derive(Default)]
struct Sets {
    parent: Vec<usize>,
    /// The register of the IR that holds the value.
    reg: Vec<Reg>,
    /// The sets in the register before and in the one behind, where some run needs them there.
    before: Vec<Option<usize>>,
    behind: Vec<Option<usize>>,
}

impl Sets {
    fn with_capacity(n: usize) -> Self {
        Self { parent: Vec::with_capacity(n), reg: Vec::with_capacity(n), before: Vec::with_capacity(n), behind: Vec::with_capacity(n) }
    }

    fn add(&mut self, reg: Reg) -> usize {
        self.parent.push(self.parent.len());
        self.reg.push(reg);
        self.before.push(None);
        self.behind.push(None);
        self.parent.len() - 1
    }

    fn find(&mut self, mut x: usize) -> usize {
        while self.parent[x] != x {
            self.parent[x] = self.parent[self.parent[x]];
            x = self.parent[x];
        }
        x
    }

    /// Two sets of the same register become one, and so do their neighbors.
    fn join(&mut self, a: usize, b: usize) {
        let mut work = vec![];
        let mut next = Some((a, b));
        while let Some((a, b)) = next.take().or_else(|| work.pop()) {
            let (a, b) = (self.find(a), self.find(b));
            if a == b { continue; }
            self.parent[b] = a;
            for side in [&mut self.before, &mut self.behind] {
                match (side[a], side[b]) {
                    (Some(x), Some(y)) => work.push((x, y)),
                    (None, other) => side[a] = other,
                    _ => {}
                }
            }
        }
    }

    /// `b` must be in the register behind that of `a`.
    fn line_up(&mut self, a: usize, b: usize) {
        let (a, b) = (self.find(a), self.find(b));
        match self.behind[a] {
            Some(old) => self.join(old, b),
            None => self.behind[a] = Some(b),
        }
        let (a, b) = (self.find(a), self.find(b));
        match self.before[b] {
            Some(old) => self.join(old, a),
            None => self.before[b] = Some(a),
        }
    }

    /// The first of the sets in consecutive registers with `x`.
    fn first(&mut self, x: usize) -> usize {
        let mut at = self.find(x);
        while let Some(before) = self.before[at] { at = self.find(before); }
        at
    }

    /// The set in the register behind that of a set.
    fn next(&mut self, x: usize) -> Option<usize> { self.behind[x].map(|x| self.find(x)) }
}

struct Split<'a> {
    live: &'a Live,
    sets: Sets,
    /// The value in every register where control arrives from more than one place.
    into: Vec<Option<Vec<usize>>>,
    work: Vec<usize>,
    /// The exceptions, by the place and register of their handler.
    caught: BTreeMap<(usize, Reg), usize>,
}

impl Split<'_> {
    fn exception(&mut self, at: usize, value: Reg) -> usize {
        if let Some(&id) = self.caught.get(&(at, value)) { return id; }
        let id = self.sets.add(value);
        self.caught.insert((at, value), id);
        id
    }

    /// Control continues at `to` with these values. `exception` replaces the one in its register.
    fn arrive(&mut self, to: usize, state: &[usize], exception: Option<(Reg, usize)>) {
        let value = |r: Reg| match exception { Some((at, id)) if at == r => id, _ => state[r] };
        let Some(old) = &self.into[to] else {
            self.into[to] = Some((0..state.len()).map(value).collect());
            self.work.push(to);
            return;
        };
        for r in self.live.entering(to).iter() {
            if old[r] != value(r) { self.sets.join(old[r], value(r)); }
        }
    }
}

fn named(names: &[(Reg, usize)], r: Reg) -> Option<usize> { names.iter().find(|n| n.0 == r).map(|n| n.1) }

/// With `only`, all values of any other register stay together.
pub(super) fn split(w: &mut Work, only: Option<&BTreeSet<Reg>>) -> Result<(), String> {
    let mut values = 0usize;
    for inst in &w.f.code { inst.op.visit(&mut |_, written| values += usize::from(written)); }
    if w.f.code.len().saturating_mul(values) >= HUGE { return Ok(()); }
    let live = live::analyze(w, &[])?;
    let (n, regs, params) = (w.f.code.len(), w.f.regs, w.f.params);
    let mut joins = vec![false; n + 1];
    for inst in &w.f.code {
        if let Some(to) = inst.op.target() { joins[to] = true; }
        if let Op::Enter { handler, .. } = inst.op { joins[handler] = true; }
    }
    if let Some(h) = w.f.frame_handler { joins[h.at] = true; }
    let mut s = Split { live: &live, sets: Sets::with_capacity(regs + values), into: vec![None; n], work: vec![0], caught: BTreeMap::new() };
    let entry: Vec<usize> = (0..regs).map(|r| s.sets.add(r)).collect();
    s.into[0] = Some(entry.clone());
    // What every instruction names: the values of its registers, in `flat` at `spans[at]`.
    let (mut flat, mut spans, mut here): (Vec<(Reg, usize)>, Vec<(u32, u32)>, Vec<(Reg, usize)>) = (vec![], vec![(0, 0); n], vec![]);
    let mut lines: Vec<(usize, usize)> = vec![];
    while let Some(start) = s.work.pop() {
        let Some(mut state) = s.into[start].clone() else { continue };
        let mut at = start;
        loop {
            let op = &w.f.code[at].op;
            for h in &live.caught[at] {
                let id = s.exception(h.at, h.value);
                s.arrive(h.at, &state, Some((h.value, id)));
            }
            here.clear();
            here.extend(live.uses[at].iter().map(|&r| (r, state[r])));
            if let Op::Enter { handler, value, .. } = *op {
                let id = s.exception(handler, value);
                here.push((value, id));
                s.arrive(handler, &state, Some((value, id)));
            } else {
                // An operation names a register it both reads and writes only once.
                for &d in &live.defs[at] {
                    let id = named(&here, d).unwrap_or_else(|| s.sets.add(d));
                    here.push((d, id));
                    state[d] = id;
                }
            }
            regs_mut(&mut w.f.code[at].op, &mut |r| if named(&here, *r).is_none() { here.push((*r, state[*r])); });
            let op = &w.f.code[at].op;
            let mut needs = runs(op);
            if let Op::ForInLoop { at, .. } = op { needs.push((*at, 4)); }
            for (first, len) in needs {
                let id = |r: Reg| named(&here, r).unwrap_or_else(|| state[r]);
                lines.extend((first..first + len - 1).map(|r| (id(r), id(r + 1))));
            }
            if let Some(&anchor) = w.anchors.get(&at) {
                let last = super::assign::fixed_end(op).filter(|last| last + 1 == anchor);
                if let (Some(a), Some(b)) = (last.and_then(|r| named(&here, r)), named(&here, anchor)) { lines.push((a, b)); }
            }
            spans[at] = (flat.len() as u32, (flat.len() + here.len()) as u32);
            flat.extend_from_slice(&here);
            if let Some(to) = op.target() { s.arrive(to, &state, None); }
            if op.ends() || at + 1 >= n { break; }
            at += 1;
            if joins[at] {
                s.arrive(at, &state, None);
                break;
            }
        }
    }
    let names = |at: usize| &flat[spans[at].0 as usize..spans[at].1 as usize];
    let mut sets = s.sets;
    if let Some(only) = only {
        for id in 0..sets.parent.len() {
            let r = sets.reg[id];
            if !only.contains(&r) { sets.join(entry[r], id); }
        }
    }
    for (a, b) in lines { sets.line_up(a, b); }

    // A variable that debuggers show stays in one register.
    let mut variables: Vec<Option<usize>> = Vec::with_capacity(w.f.locals.len());
    for l in &w.f.locals {
        let start = (l.from == 0).then(|| entry[l.reg]);
        let seen = (l.from.saturating_sub(1)..l.to.min(n)).filter_map(|at| named(names(at), l.reg));
        let mut ids = start.into_iter().chain(seen);
        let first = ids.next();
        if let Some(mut before) = first {
            for id in ids {
                if id != before { sets.join(before, id); }
                before = id;
            }
        }
        variables.push(first);
    }

    // Parameters arrive in the first registers, so a run that holds one is where it was.
    'again: loop {
        for &p in &entry[..params] {
            let mut at = Some(sets.first(p));
            while let Some(x) = at {
                let r = sets.reg[x];
                if r < params && sets.find(entry[r]) != x {
                    sets.join(entry[r], x);
                    continue 'again;
                }
                at = sets.next(x);
            }
        }
        break;
    }

    let mut number: Vec<Option<Reg>> = vec![None; sets.parent.len()];
    let mut count = params;
    for &p in &entry[..params] {
        let mut at = Some(sets.first(p));
        while let Some(x) = at {
            number[x] = Some(sets.reg[x]);
            count = count.max(sets.reg[x] + 1);
            at = sets.next(x);
        }
    }
    let caught = w.f.frame_handler.and_then(|h| s.caught.get(&(h.at, h.value)).copied());
    for id in (0..n).flat_map(|at| names(at).iter().map(|n| n.1)).chain(variables.iter().flatten().copied()).chain(caught) {
        let x = sets.find(id);
        if number[x].is_some() { continue; }
        let mut at = Some(sets.first(x));
        while let Some(y) = at {
            number[y] = Some(count);
            count += 1;
            at = sets.next(y);
        }
    }
    let mut sources = vec![0; count];
    for x in 0..number.len() { if let Some(r) = number[x] { sources[r] = sets.reg[x]; } }
    let mut place = |id: usize| { let x = sets.find(id); number[x] };

    let (own, apart) = (std::mem::take(&mut w.own), std::mem::take(&mut w.apart));
    for at in 0..n {
        let here = names(at);
        let mut lost = false;
        regs_mut(&mut w.f.code[at].op, &mut |r| match named(here, *r).and_then(&mut place) {
            Some(to) => *r = to,
            None => lost = true,
        });
        if lost { return Err(format!("line {}, at {at}: nothing reaches the operation", w.f.code[at].at.line)); }
        for map in [&mut w.anchors, &mut w.outs] {
            if let Some(r) = map.get_mut(&at) {
                if let Some(to) = named(here, *r).and_then(&mut place) {
                    if own.contains(r) { w.own.insert(to); }
                    if apart.contains(r) { w.apart.insert(to); }
                    *r = to;
                }
            }
        }
    }
    let mut kept = vec![];
    for (mut l, id) in std::mem::take(&mut w.f.locals).into_iter().zip(variables) {
        if let Some(to) = id.and_then(&mut place) {
            l.reg = to;
            kept.push(l);
        }
    }
    w.f.locals = kept;
    if let (Some(h), Some(to)) = (&mut w.f.frame_handler, caught.and_then(&mut place)) { h.value = to; }
    w.f.regs = count;
    w.sources = sources;
    Ok(())
}
