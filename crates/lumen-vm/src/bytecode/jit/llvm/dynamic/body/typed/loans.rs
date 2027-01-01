//! Values that the typed body reads without taking an owner: loans. An element or a field stays where it is as
//! long as nothing that runs can release or replace it, so between the read and the last use a loan needs no
//! count, and the activation does not see it. What could end that, such as a call or a store, first gives every
//! loan that is still read an owner in its register. So does leaving for the general body.
//!
//! [`Typed::plan`] alone decides what an operation does to loans. The analysis and the lowering both follow it.
use super::*;
use super::paths::{self, Fact, Facts, Reading};
use super::super::{borrowed, direct};

pub(super) type Loans = BTreeSet<u32>;

/// What becomes of loans at an operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Plan {
    /// They stay as they are.
    Keep,
    /// They stay, and the result in this register is one, too.
    Lend(u32),
    /// The register that the operation writes can hold the last owner of something: loans get owners before that
    /// is released, after all that can make the operation leave for the general body.
    Late,
    /// As [`Self::Late`], and the result is a loan.
    LendLate(u32),
    /// Borrow another register, either a loan or a word in the activation.
    Share(u32, u32),
    /// The operation can run anything.
    End,
}

/// What the lowering knows of a function that [`Typed`] does not.
pub(in super::super) struct Around<'a> {
    /// Where control can go on after a window that starts at an instruction.
    pub windows: &'a dyn Fn(usize) -> Vec<usize>,
    /// The construction in one go that may start there, which is one of these ways.
    pub made: &'a dyn Fn(usize) -> Option<&'a ir::classes::initialization::Initialization>,
    /// The field read at an instruction goes by the cache of the site alone.
    pub fields: &'a dyn Fn(usize) -> bool,
    /// The literal that an instruction makes out of values in machine registers, when control comes from elsewhere at
    /// these instructions.
    pub literals: &'a dyn Fn(usize, &BTreeSet<usize>) -> Option<super::super::records::Literal>,
    /// Code there is worth its size.
    pub warm: &'a dyn Fn(usize) -> bool,
    /// Whether literals of the program have a field of this name.
    pub given: &'a dyn Fn(&[u8]) -> bool,
    /// What the elements of the container in a register that the instruction reads are expected to be.
    pub elements: &'a dyn Fn(usize, u32) -> Option<ir::infer::Elements>,
    /// The same where that is not known, see [`expected_kinds`].
    pub usual: u32,
}

/// The SSA variables of the two halves of a loan, apart from the numbers in registers.
const HEAD: u32 = 1 << 29;
const BITS: u32 = 1 << 30;

impl Typed {
    /// Only a temporary dead on both exits from its consuming branch can
    /// lend a boolean in place of its original element. Keep named locals,
    /// suspended frames and handler inputs in their original representation.
    pub(super) fn branch_only(&self, f: &ir::Function, pc: usize, dst: u32) -> bool {
        let next = pc + 1;
        let Some(ir::Op::Branch { test, to, .. }) = f.code.get(next).map(|i| &i.op) else { return false };
        if *test as u32 != dst || self.policy.suspends || self.policy_at(next).rules != self.policy_at(pc).rules { return false; }
        !self.nodes.iter().any(|(&(_, at), (_, handlers))| (at == pc || at == next) && !handlers.is_empty())
            && [next + 1, *to].iter().all(|pc| self.live.get(pc).is_some_and(|live| !live.contains(&dst)))
            && !f.locals.iter().any(|local| local.reg as u32 == dst)
    }

    /// Solve which registers are loans before each instruction, and with that which slots own something.
    pub(in super::super) fn find_loans(&mut self, f: &ir::Function, ends: &ir::live::Ends, around: &Around<'_>) {
        // Without facts on the slots nothing is known to be free for a loan.
        if self.held.is_empty() { return; }
        self.gets = f.code.iter().enumerate().filter_map(|(pc, i)| match &i.op {
            ir::Op::Attempt { id: ir::Intrinsic::MapGet, dst, on, args, other, .. } if !self.counts.contains(&pc)
                && self.live.get(other).is_some_and(|live| !live.contains(&(*dst as u32))) => Some((pc, (*on as u32, *args.first()? as u32))),
            _ => None,
        }).collect();
        self.straight = (0..f.code.len()).filter(|&pc| {
            if !(around.warm)(pc) || !(around.windows)(pc).is_empty() || self.acts.get(&pc).is_none_or(|a| a.len() != 1) { return false; }
            match &f.code[pc].op {
                ir::Op::GetField { .. } => (around.fields)(pc) && !self.counts.contains(&pc),
                ir::Op::SetField { .. } => (around.fields)(pc) && super::fields::replaces(f, pc, around.given),
                ir::Op::GetIndex { .. } => self.elements.contains_key(&pc) && pc + 1 < f.code.len(),
                ir::Op::Branch { .. } | ir::Op::Truth { .. } | ir::Op::GetCapture { .. } | ir::Op::GetCapturedCell { .. } | ir::Op::CaptureOf { .. }
                | ir::Op::GetStatic { .. } | ir::Op::GetCell { .. } | ir::Op::Const { value: Const::Text(_) | Const::Nil | Const::Null, .. }
                | ir::Op::GetGlobal { optional: false, .. } => true,
                ir::Op::Attempt { .. } => self.gets.contains_key(&pc),
                ir::Op::Compare { .. } | ir::Op::BranchCompare { .. } => self.texts.contains(&pc),
                ir::Op::GetInherited { dst, other, .. } => self.live.get(other).is_some_and(|live| !live.contains(&(*dst as u32))),
                _ => false,
            }
        }).collect();
        let alone = |pc: &usize| (around.windows)(*pc).is_empty() && self.acts.get(pc).is_some_and(|a| a.len() == 1);
        // An ordinary last use transfers the source count. A copy
        // which leaves it behind can borrow until the next barrier.
        self.copies = (0..f.code.len()).filter(alone).filter(|&pc| {
            matches!(f.code[pc].op, ir::Op::Copy { src, .. } if !ends.ends(pc, src))
        }).collect();
        self.moves = (0..f.code.len()).filter(|&pc| matches!(f.code[pc].op, ir::Op::Copy { src, .. } if ends.ends(pc, src))).collect();
        self.quiet = (0..f.code.len()).filter(alone).filter(|&pc| {
            let same = |op: &ir::Compare| matches!(op, ir::Compare::Strict | ir::Compare::Same);
            match &f.code[pc].op {
                ir::Op::IsClosure { .. } | ir::Op::StepsPlainly { .. } | ir::Op::RunsBound { .. } | ir::Op::HasAccessor { .. } | ir::Op::CheckSet { .. } => true,
                ir::Op::Compare { op, .. } | ir::Op::BranchCompare { op, .. } => same(op) && (around.warm)(pc),
                _ => false,
            }
        }).collect();
        use ir::Intrinsic as I;
        self.tries = (0..f.code.len()).filter(alone).filter(|&pc| (around.warm)(pc)).filter_map(|pc| match f.code[pc].op {
            ir::Op::Attempt { id: I::ListPush, .. } => Some((pc, true)),
            ir::Op::Attempt { id: I::ListPop | I::ListShift | I::ListReverse | I::MapSet | I::MapDelete | I::MapClear | I::SetAdd, .. } => None,
            ir::Op::Attempt { .. } => Some((pc, false)),
            _ => None,
        }).collect();
        self.lengths = self.counts.iter().copied().filter(alone)
            .filter(|&pc| (around.warm)(pc) && matches!(f.code[pc].op, ir::Op::GetField { .. } | ir::Op::Length { .. })).collect();
        let entered: BTreeSet<usize> = f.code.iter().filter_map(|i| i.op.target()).chain(f.frame_handler.map(|h| h.at))
            .chain(f.code.iter().filter_map(|i| if let ir::Op::Enter { handler, .. } = i.op { Some(handler) } else { None })).collect();
        self.literals = (0..f.code.len()).filter(alone).filter(|&pc| (around.warm)(pc))
            .filter_map(|pc| Some((pc, (around.literals)(pc, &entered)?))).collect();
        self.guards = (0..f.code.len()).filter(alone).filter(|&pc| matches!(f.code[pc].op, ir::Op::GuardInstance { .. })).collect();
        self.find_fields(f);
        self.find_sums();
        self.busy = (0..f.code.len()).filter(|&pc| !(around.windows)(pc).is_empty()).collect();
        // Control comes there from the general body, too, which has owners in registers.
        let heads: BTreeSet<usize> = self.acts.iter().flat_map(|(&pc, acts)| acts.iter().filter_map(target).filter(move |&to| to <= pc)).collect();
        // Where the ways through a loop meet, a register that nothing reads can hold what only one of them put there.
        // It goes on that way, so that the others can use the register without a look at it.
        let mut ways = BTreeMap::<usize, usize>::new();
        for pc in 0..f.code.len() { for to in self.ways(f, pc) { *ways.entry(to).or_default() += 1; } }
        // A position is in a loop if a branch at or beyond it jumps back
        // to it or earlier. Carry that earliest target once per suffix.
        let mut earliest = usize::MAX;
        let mut inside = vec![false; f.code.len()];
        for (&pc, acts) in self.acts.iter().rev() {
            for to in acts.iter().filter_map(target) { earliest = earliest.min(to); }
            inside[pc] = earliest <= pc;
        }
        let meets = |pc: usize| inside[pc] && ways.get(&pc).is_some_and(|&n| n > 1) && (around.warm)(pc);
        let joins: BTreeSet<usize> = self.acts.keys().copied().filter(|&pc| meets(pc)).collect();
        // So does one that a branch reads last, or that only the other side reads, when something that is no more than
        // a few instructions writes it next.
        let light: BTreeSet<u32> = self.acts.iter().filter(|(pc, acts)| acts.len() == 1 && (around.warm)(**pc)).filter_map(|(pc, acts)| match &acts[0] {
            Act::Set(r, _) | Act::Truth { dst: r, .. } | Act::Cmp(_, r, ..) | Act::Arith(_, r, ..) | Act::Step(r, ..) => Some(*r),
            act if self.straight.contains(pc) => uses(act, &Regs::new(), false)?.writes.first().copied(),
            _ => None,
        }).collect();
        let parts: BTreeSet<usize> = self.acts.iter().filter(|(pc, acts)| {
            matches!(acts[..], [Act::If { .. } | Act::IfNil { .. } | Act::IfCmp { .. }]) && (around.warm)(**pc) && inside[**pc]
        }).map(|(&pc, _)| pc).collect();
        let seldom = super::spans::seldom(f, &|_| vec![]);
        let named: BTreeSet<u32> = f.locals.iter().map(|l| l.reg as u32).collect();
        // The guard that writes one of these leaves what is there when it is the same, as it mostly is.
        let mut stays: BTreeSet<u32> = self.guards.iter().filter_map(|&pc| if let ir::Op::GuardInstance { dst, .. } = f.code[pc].op { Some(dst as u32) } else { None }).collect();
        let mut writes = vec![0_isize; f.regs];
        for (pc, i) in f.code.iter().enumerate() {
            i.op.visit(&mut |r, written| if written {
                writes[r] += 1;
                if !self.guards.contains(&pc) { stays.remove(&(r as u32)); }
            });
        }
        let inputs = ir::live::inputs(f);
        let first = (self.first, 0);
        // What the join holds all the same, or what has to go on most ways there, has gained nothing.
        let mut vain = BTreeSet::<(Node, u32)>::new();
        // The words that no turn of the loop leaves for the next one.
        let mut lost = BTreeSet::<(Node, u32)>::new();
        // The way to a node that expects a number checks for it where none is in a machine register, so the slot owns
        // nothing behind it.
        let numbers = |to: Node, regs: &Regs, row: &mut [bool]| for (r, kind) in self.states.get(&to).into_iter().flatten() {
            if kind.ty().is_some() && !regs.contains_key(r) { row[*r as usize] = false; }
        };
        let mut rounds = 0;
        let (held, loans, shapes, facts, leaving) = loop {
            // The flow solver revisits each edge many times. These exclusions
            // only change between rounds, including when a release proved costly.
            let eligible: Vec<u32> = (0..f.regs as u32).filter(|r| !named.contains(r) && !stays.contains(r)).collect();
            let mut leaving = BTreeMap::<(usize, Node), BTreeSet<u32>>::new();
            let mut ways = BTreeMap::<Node, BTreeSet<usize>>::new();
            let mut held = BTreeMap::from([(first, (0..f.regs).map(|r| r < inputs).collect::<Vec<bool>>())]);
            let mut loans = BTreeMap::from([(first, Loans::new())]);
            let mut shapes = BTreeMap::from([(first, Loans::new())]);
            let mut facts = BTreeMap::from([(first, Facts::new())]);
            let mut turned = BTreeSet::<(Node, u32)>::new();
            let mut work = BTreeSet::from([first]);
            while let Some(node) = work.pop_first() {
                let (state, pc) = (self.nodes[&node].0, node.1);
                let Some(entering) = self.states.get(&node) else { continue };
                let (mut regs, mut row, mut lent) = (entering.clone(), held[&node].clone(), loans[&node].clone());
                let mut shaped = shapes[&node].clone();
                let mut known = facts[&node].clone();
                let (mut edges, mut live, mut committed) = (Vec::new(), true, false);
                // A window sees the registers of the activation alone.
                if !(around.windows)(pc).is_empty() { give(&mut lent, &mut row); shaped.clear(); known.clear(); }
                for to in (around.windows)(pc) {
                    let mut row = row.clone();
                    match (around.made)(pc).filter(|p| p.next == to) {
                        // The registers that the skipped instructions use for something else hold nothing then.
                        Some(p) => {
                            for r in p.overwritten() { row[r] = false; }
                            row[p.object] = true;
                            for &(r, _) in &p.kept { row[r] = true; }
                        }
                        None if to > pc => for i in &f.code[pc..to] { i.op.visit(&mut |r, writes| row[r] |= writes); },
                        None => row.fill(true),
                    }
                    if to > pc && (around.made)(pc).is_none() { numbers((state, to), &survivors(f, entering, pc, to), &mut row); }
                    edges.push(((state, to), row, Loans::new(), Loans::new(), Facts::new(), true));
                }
                let policy = self.policy_at(pc);
                for act in &self.acts[&pc] {
                    let before = regs.clone();
                    let native = policy.apply(act, &mut regs, &self.live[&pc], &mut committed, &|r| self.clean.at(pc, r as usize)).is_some();
                    let plan = self.plan(node, act, &before, native, &row, &lent);
                    self.follow(pc, plan, act, &before, &regs, native, &mut row, &mut lent);
                    let reading = self.reading(f, pc, &before, &known);
                    self.follow_paths(f, plan, act, pc, &before, native, reading, &mut known);
                    self.follow_shapes(plan, act, pc, &before, native, reading, &mut shaped);
                    edges.extend(target(act).map(|to| {
                        let mut row = row.clone();
                        numbers((state, to), &regs, &mut row);
                        ((state, to), row, lent.clone(), shaped.clone(), known.clone(), false)
                    }));
                    if matches!(act, Act::Goto(_) | Act::Return(_) | Act::Leave(_)) { live = false; break; }
                }
                if live && self.acts.contains_key(&(pc + 1)) {
                    numbers((state, pc + 1), &regs, &mut row);
                    edges.push(((state, pc + 1), row, lent, shaped, known, false));
                }
                for (to, row, mut lent, mut shaped, mut known, window) in edges {
                    if Some(to) == self.end || self.declined.contains(&(pc, to.1)) || !self.states.contains_key(&to) { continue; }
                    let Some(live) = self.live.get(&to.1) else { continue };
                    lent.retain(|r| live.contains(r));
                    shaped.retain(|&known| live.contains(&self.object_of(known)));
                    let mut row = row;
                    self.keep_paths(&mut known, live);
                    if heads.contains(&to.1) {
                        shaped.clear();
                        paths::enter_loop(&mut known);
                        known.retain(|fact| !matches!(fact, Fact::Maybe(id) if lost.contains(&(to, *id))));
                        if to.1 <= pc { turned.extend(paths::words(&known).map(|id| (to, id))); }
                    }
                    // What is released on the way in can run anything, and an iterator is one that a register owns.
                    if heads.contains(&to.1) && (self.clean.entering(pc, to.1).is_some() || matches!(f.code[to.1].op, ir::Op::Next { .. })) {
                        for r in std::mem::take(&mut lent) { row[r as usize] = true; }
                    }
                    if joins.contains(&to.1) { ways.entry(to).or_default().insert(pc); }
                    // What runs in place of instructions and starts again there can leave anything in all registers.
                    if !(window && to.1 <= pc) && (joins.contains(&to.1) || parts.contains(&pc)) {
                        let join = joins.contains(&to.1);
                        let dead = eligible.iter().copied().filter(|r| row[*r as usize]
                            && (join || light.contains(r) && self.live[&pc].contains(r))
                            && !live.contains(r) && !vain.contains(&(to, *r)));
                        let dead: BTreeSet<u32> = dead.filter(|r| !self.clean.at(to.1, *r as usize)).collect();
                        for &r in &dead { row[r as usize] = false; }
                        if !dead.is_empty() { paths::doubt(&mut known); }
                        if !dead.is_empty() { leaving.entry((pc, to)).or_default().extend(dead); }
                    }
                    let mut changed = false;
                    match (held.get_mut(&to), loans.get_mut(&to)) {
                        (Some(old), Some(all)) => {
                            // What is a loan on one path only gets an owner on the way in.
                            for &r in all.symmetric_difference(&lent) { if lent.contains(&r) || all.contains(&r) { row[r as usize] = true; } }
                            for (dst, src) in old.iter_mut().zip(&row) { changed |= *src && !*dst; *dst |= *src; }
                            let size = all.len();
                            all.retain(|r| lent.contains(r));
                            changed |= all.len() != size;
                        }
                        _ => { held.insert(to, row); loans.insert(to, lent); changed = true; }
                    }
                    match shapes.get_mut(&to) {
                        Some(all) => { let size = all.len(); all.retain(|r| shaped.contains(r)); changed |= all.len() != size; }
                        None => { shapes.insert(to, shaped); }
                    }
                    match facts.get_mut(&to) {
                        Some(all) => changed |= paths::join(all, &known),
                        None => { facts.insert(to, known); }
                    }
                    if changed { work.insert(to); }
                }
            }
            rounds += 1;
            let known = vain.len();
            for (&to, ways) in &ways {
                let released = |pc: usize, r: u32| leaving.get(&(pc, to)).is_some_and(|dead| dead.contains(&r));
                let all: BTreeSet<u32> = ways.iter().filter_map(|&pc| leaving.get(&(pc, to))).flatten().copied().collect();
                let mut usual: Vec<usize> = ways.iter().copied().filter(|&pc| !seldom[pc]).collect();
                if usual.is_empty() { usual.extend(ways); }
                let gains = |r: &u32| !held[&to][*r as usize] && 2 * usual.iter().filter(|&&pc| released(pc, *r)).count() <= usual.len();
                vain.extend(all.into_iter().filter(|r| !gains(r)).map(|r| (to, r)));
            }
            let kept = lost.len();
            lost.extend(facts.iter().filter(|(to, _)| heads.contains(&to.1)).flat_map(|(&to, facts)| paths::words(facts).map(move |id| (to, id))).filter(|at| !turned.contains(at)));
            if (vain.len(), lost.len()) != (known, kept) && rounds < MOST_ROUNDS { continue; }
            // Without this, every instruction that writes the register takes that look. More places than those are no gain.
            let mut places = writes.clone();
            for &r in leaving.iter().filter(|((pc, _), _)| !seldom[*pc]).flat_map(|(_, dead)| dead) { places[r as usize] -= 1; }
            let stayed = stays.len();
            stays.extend((0..f.regs as u32).filter(|&r| places[r as usize] < 0));
            if stays.len() == stayed { break (held, loans, shapes, facts, leaving); }
        };
        // The nodes that may leave for the general body.
        for (&node, regs) in &self.states {
            let text = matches!(self.acts[&node.1][..], [Act::Set(..)]);
            if !text && self.straight.contains(&node.1) && self.reads_straight(node.1, regs) || self.lengths.contains(&node.1) { self.falls_back.insert(node); }
            // A loan can end with what a store replaces.
            if self.stores_word(node.1, regs) { self.falls_back.insert((self.nodes[&node].0, node.1 + 1)); }
        }
        // A last owner that goes on the way there while loans go on.
        self.falls_back.extend(leaving.keys().map(|&(_, to)| to).filter(|to| loans.get(to).is_some_and(|lent| !lent.is_empty())));
        (self.held, self.loans, self.shapes, self.facts, self.leaving) = (held, loans, shapes, facts, leaving);
        self.lends = true;
    }

    /// What the ways that a jump of the step at `pc` passes by release goes on that jump.
    pub(in super::super) fn jump(&mut self, pc: usize, jump: &super::super::steps::Jump) {
        let last = jump.over.len() - 1;
        let dead: BTreeSet<u32> = jump.over.iter().enumerate()
            .flat_map(|(i, way)| self.leaving.get(way).into_iter().flatten().copied().filter(move |r| i == last || jump.own != Some(*r)))
            .collect();
        if !dead.is_empty() { self.leaving.entry((pc, jump.to)).or_default().extend(dead); }
    }

    /// Whether the instruction replaces a field with something else than a number, and that with one way only.
    pub(super) fn stores_word(&self, pc: usize, before: &Regs) -> bool {
        self.fields.get(&pc).is_some_and(|(_, src)| src.is_some_and(|src| before.get(&src) != Some(&Kind::Num))) && self.reads_straight(pc, before)
    }

    /// Whether the instruction is lowered with one way only.
    pub(super) fn reads_straight(&self, pc: usize, before: &Regs) -> bool {
        if !self.straight.contains(&pc) { return false; }
        if let Some((_, key)) = self.gets.get(&pc) { return before.get(key).copied().is_some_and(numeric); }
        if let Some(&(on, Some(src))) = self.fields.get(&pc) {
            return before.get(&on).is_none_or(|k| k.ty().is_none()) && super::fields::storable(before.get(&src).copied());
        }
        match &self.acts[&pc][0] {
            Act::Effect { .. } => self.elements.get(&pc).is_none_or(|(_, key)| before.get(key).copied().is_some_and(numeric)),
            Act::Lookup { receiver: None, .. } | Act::Upvalue(..) | Act::GetCell(..) | Act::Set(..) | Act::Global(..) | Act::Attempt { .. } => true,
            Act::If { test, .. } | Act::Truth { src: test, .. } => before.get(test).is_none(),
            Act::Cmp(_, _, x, y) | Act::IfCmp { x, y, .. } => before.get(x).is_none() && before.get(y).is_none(),
            _ => false,
        }
    }

    /// What the operation, whose operands are known as `before` says, does to the loans `lent`.
    pub(super) fn plan(&self, node: Node, act: &Act, before: &Regs, native: bool, row: &[bool], lent: &Loans) -> Plan {
        let pc = node.1;
        let single = self.acts[&pc].len() == 1;
        let free = |r: u32| !row[r as usize] || self.clean.at(pc, r as usize) || before.get(&r).is_some_and(|k| k.ty().is_some());
        let unread = |reads: &[u32]| reads.iter().all(|r| !lent.contains(r));
        if single && self.reads_straight(pc, before) {
            if matches!(act, Act::If { .. } | Act::IfCmp { .. }) { return Plan::Keep; }
            // A number takes the place of something without an owner. What dies with anything else does that apart from
            // the loans, see [`Lower::straight_store`].
            if let Some((_, Some(_))) = self.fields.get(&pc) { return Plan::Keep; }
            let Some(u) = uses(act, before, false) else { return Plan::End };
            let Some(&dst) = u.writes.first() else { return Plan::End };
            let plain = self.expected.contains(&pc) || matches!(act, Act::Truth { .. } | Act::Cmp(..));
            // Releasing the container itself can invalidate its field.
            if !plain && !free(dst) && u.reads.contains(&dst) { return Plan::End; }
            // A reused temporary need not end the proof for the next field.
            // On this path straight() vacates it only if no last-owner
            // service is needed. A miss repeats the untouched read.
            let guarded = || !u.reads.contains(&dst) && self.fields.get(&pc).is_some_and(|&(on, _)| {
                if self.places.get(&pc).is_some_and(|p| self.carried.contains_key(p)) { return true; }
                for (&next, acts) in self.acts.range(pc + 1..) {
                    if let Some(&(other, _)) = self.fields.get(&next) { return other == on; }
                    if !matches!(acts.as_slice(), [Act::If { .. } | Act::IfNil { .. } | Act::Line | Act::Nop]) { break; }
                }
                false
            });
            return match (plain, free(dst) || guarded()) {
                (true, true) => Plan::Keep,
                (true, false) => Plan::Late,
                (false, true) => Plan::Lend(dst),
                (false, false) => Plan::LendLate(dst),
            };
        }
        if self.guards.contains(&pc) { return Plan::Keep; }
        match act {
            Act::Goto(_) | Act::Nop | Act::Line => return Plan::Keep,
            // Only the tag is looked at.
            Act::IfNil { .. } => return Plan::Keep,
            Act::IfCmp { op: CmpOp::Eq | CmpOp::Ne, x, y, .. } if [x, y].iter().any(|r| before.get(r) == Some(&Kind::Nil)) => return Plan::Keep,
            Act::Copy(to, from) if single && !native && free(*to) && to != from
                && (lent.contains(from) || self.copies.contains(&pc) && !self.expected.contains(&pc)) => return Plan::Share(*to, *from),
            _ => {}
        }
        let Some(u) = uses(act, before, false).filter(|_| single) else { return Plan::End };
        if !native && (self.quiet.contains(&pc) || self.lengths.contains(&pc)) {
            // A handler goes on in the general body, which finds no loans.
            let unseen = self.nodes[&node].1.iter().all(|pad| lent.iter().all(|r| !self.live[pad].contains(r)));
            let apart = u.writes.iter().all(|r| free(*r) && !(u.reads.contains(r) && lent.contains(r)));
            return if unseen && apart { Plan::Keep } else { Plan::End };
        }
        if !native && self.tries.contains_key(&pc) {
            return if u.writes.iter().all(|&r| free(r) && !lent.contains(&r)) { Plan::Keep } else { Plan::End };
        }
        // Numbers are read from loans as they are from registers, and so is what holds an element.
        let reads = match act {
            Act::Index { key, value, store, .. } if native => unread(&[*key]) && !(*store && lent.contains(value)),
            Act::Arith(..) | Act::Cmp(..) | Act::IfCmp { .. } | Act::Step(..) | Act::Invert(..) | Act::Library { .. } if native => true,
            _ => unread(&u.reads),
        };
        if !reads { return Plan::End; }
        if native {
            // A store of a number replaces a number.
            return if u.writes.iter().all(|&r| free(r)) { Plan::Keep } else { Plan::Late };
        }
        if matches!(act, Act::Set(_, Const::Nil) | Act::Clear { .. }) && u.writes.iter().all(|&r| free(r)) { return Plan::Keep; }
        Plan::End
    }

    /// Apply a plan to what is known.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn follow(&self, pc: usize, plan: Plan, act: &Act, before: &Regs, after: &Regs, native: bool, row: &mut [bool], lent: &mut Loans) {
        let taken = self.literals.get(&pc).map_or(&[][..], |l| &l.items);
        for r in taken { lent.remove(r); }
        match plan {
            Plan::Keep | Plan::Lend(_) | Plan::Share(..) => {}
            Plan::Late | Plan::LendLate(_) | Plan::End => give(lent, row),
        }
        match uses(act, before, false) {
            None => row.fill(true),
            Some(u) => {
                // What was read as a number is one in a machine register from here on.
                for r in &u.reads {
                    if native && after.get(r).is_some_and(|k| k.ty().is_some()) && lent.remove(r) { row[*r as usize] = false; }
                }
                let straight = matches!(plan, Plan::Lend(_) | Plan::LendLate(_) | Plan::Share(..));
                for &r in taken { row[r as usize] = false; }
                for r in u.writes {
                    lent.remove(&r);
                    // On the miss edge an attempt leaves the old word in place.
                    let slot = &mut row[r as usize];
                    *slot = matches!(act, Act::Attempt { .. }) && *slot
                        || !(native || straight || matches!(after.get(&r), Some(Kind::Nil)) || after.get(&r).is_some_and(|k| k.ty().is_some()));
                }
            }
        }
        match plan {
            Plan::Lend(r) | Plan::LendLate(r) => { lent.insert(r); }
            Plan::Share(to, from) => {
                if self.moves.contains(&pc) { lent.remove(&from); }
                lent.insert(to);
            }
            _ => {}
        }
    }
}

/// How often the registers that go before a join are chosen anew, because of what stays at others.
const MOST_ROUNDS: usize = 4;

/// Loans that somebody may still read get owners in their registers.
fn give(lent: &mut Loans, row: &mut [bool]) {
    for r in std::mem::take(lent) { row[r as usize] = true; }
}

impl Typed {
    /// The instructions whose result becomes a loan.
    pub(super) fn lending(&self) -> BTreeSet<usize> {
        self.straight.iter().copied().filter(|pc| !self.expected.contains(pc)).collect()
    }
}

impl Lower<'_, '_, '_> {
    /// Release registers that nobody reads any more. With `refused` the last owner of something is not released, and
    /// control goes there.
    pub(super) fn release_leaving(&mut self, dead: &BTreeSet<u32>, refused: Option<Block>) -> Result<(), String> {
        // A single vacate already checks its slot. Only test the tags
        // together if that can bypass more than one release.
        let skip = if dead.len() > 1 {
            let counted = self.any_counted(dead.iter().copied());
            let (release, on) = (self.b.create_block(), self.b.create_block());
            self.b.brif(counted, release, &[], on, &[]);
            self.b.switch_to_block(release);
            Some(on)
        } else { None };
        for &r in dead {
            if let Some(last) = refused {
                let (slot, next) = (borrowed::word(&mut self.b, self.base, r), self.b.create_block());
                direct::vacate(&mut self.b, slot, next, last);
                self.b.switch_to_block(next);
            } else {
                // This already handles the last owner and invalidates borrowed
                // addresses on that edge. Do not emit a second ownership test.
                self.vacate(r)?;
            }
        }
        if let Some(on) = skip {
            self.b.jump(on, &[]);
            self.b.switch_to_block(on);
        }
        Ok(())
    }

    /// Carry out what has one way only, see [`Typed::reads_straight`]. `had` is what is known of the object of the field.
    pub(super) fn straight(&mut self, t: &Typed, act: &Act, before: &Regs, (had, reading, saved): (super::fields::Had, Reading, super::fields::Saved), bail: Block, skipped: &mut BTreeSet<u32>) -> Result<(), String> {
        if let Some(&(on, Some(src))) = t.fields.get(&self.pc) {
            self.straight_store(t, (on, src), before, had, saved.address, bail)?;
            if let Some(s) = saved.scalar.filter(|_| before.get(&src) == Some(&Kind::Num)) {
                let v = self.numbers(bail)?.get(src, Type::F64);
                s.set(&mut self.b, v);
            }
            return Ok(());
        }
        if let Act::If { test, when, to } = act {
            let v = self.straight_truth(*test, bail)?;
            return self.branch(v, *when, *to);
        }
        let f = self.f;
        if let ir::Op::BranchCompare { op, lhs, rhs, when, to } = f.code[self.pc].op {
            let v = self.text_order(op, lhs as u32, rhs as u32, bail)?;
            return self.branch(v, when, to);
        }
        let truth = if let Act::Truth { src, negate, .. } = act {
            let v = self.straight_truth(*src, bail)?;
            Some(if *negate { self.b.unary(UnaryOp::Eqz, v) } else { v })
        } else if let ir::Op::Compare { op, lhs, rhs, .. } = f.code[self.pc].op {
            Some(self.text_order(op, lhs as u32, rhs as u32, bail)?)
        } else { None };
        let dst = uses(act, before, false).and_then(|u| u.writes.first().copied()).ok_or("a read without a result")?;
        let number = t.expected.contains(&self.pc);
        let word = if let Some(v) = truth {
            (v, v)
        } else if let Some((id, Some(Fact::Word(_)))) = reading {
            self.path_word(id, number, bail)?
        } else {
            let found = if let Some((id, Some(_))) = reading {
                let beyond = t.beyond(&self.overlay()?.facts, id);
                Some((self.maybe_word(id, &beyond, number, bail)?, self.known.clone()))
            } else { None };
            let test = !number && reading.is_none() && t.elements.contains_key(&self.pc)
                && t.branch_only(f, self.pc, dst);
            let mut word = self.word_there(t, before, number, test, (had, saved), bail)?;
            if let Some((found, known)) = found {
                word = self.found_word(found, word, number);
                self.known = known;
            }
            if let Some((id, _)) = reading { self.keep_path(id, word, number, bail)?; }
            word
        };
        self.overlay()?.whole.remove(&dst);
        let late = self.overlay()?.late;
        if late { let live = &t.live[&self.pc]; self.give_owners(|r| live.contains(&r))?; }
        if t.vacant((self.state, self.pc), dst) {
            skipped.insert(dst);
        } else if !self.never_held(dst) && before.get(&dst).is_none_or(|k| k.ty().is_none()) {
            if late {
                self.vacate(dst)?;
            } else {
                // All guards on the read have succeeded. A shared decrement
                // keeps the object alive. For a last or sticky count leave
                // before changing either the handle or the physical slot.
                let at = borrowed::word(&mut self.b, self.base, dst);
                let done = self.b.create_block();
                direct::vacate(&mut self.b, at, done, bail);
                self.b.switch_to_block(done);
            }
            skipped.insert(dst);
        }
        if number || truth.is_some() {
            self.overlay()?.lent.remove(&dst);
            self.numbers(bail)?.set(dst, word.0, if number { Type::F64 } else { Type::I32 });
            return Ok(());
        }
        self.lend(dst, word)
    }

    /// What the current instruction reads, from the place where that is.
    fn word_there(&mut self, t: &Typed, before: &Regs, number: bool, test: bool, (had, saved): (super::fields::Had, super::fields::Saved), bail: Block) -> Result<(Value, Value), String> {
        if let Some(&(on, key)) = t.elements.get(&self.pc) {
            let kind = if self.overlay()?.whole.contains(&key) { Kind::Int } else { before[&key] };
            let key = self.numbers(bail)?.get(key, kind.ty().ok_or("an index without a type")?);
            let index = index_word(&mut self.b, (key, kind), bail);
            let index = self.element_position(index, self.rules.index(), bail);
            return self.element_word(on, index, number, test, bail);
        }
        if let Some(&(on, key)) = t.gets.get(&self.pc) {
            let at = self.gotten_at(on, (key, before[&key]), bail)?;
            return Ok(self.present_word(at, number, bail));
        }
        if let Some(word) = self.held_word(saved.kept, number, bail)? { return Ok(word); }
        let &(on, _) = t.fields.get(&self.pc).ok_or("no field read")?;
        let join = saved.scalar.filter(|_| number).map(|s| (s, s.read(&mut self.b)));
        let access = if number { super::fields::Access::ReadNumber } else { super::fields::Access::Read };
        let at = self.straight_slot(on, had, t.places.get(&self.pc).copied(), access, saved.address, bail)?;
        let word = self.present_word(at, number, bail);
        let Some((s, (join, value))) = join else { return Ok(word) };
        self.b.jump(join, &[word.0]);
        self.b.switch_to_block(join);
        s.set(&mut self.b, value);
        Ok((value, value))
    }

    /// The address of what the map in the register `on` has for the number in `key`. When the program has a method of its
    /// own there control goes to where its call is.
    fn gotten_at(&mut self, on: u32, (key, kind): (u32, Kind), bail: Block) -> Result<Value, String> {
        use super::super::entries;
        let f = self.f;
        if let ir::Op::Attempt { callee, other, kinds, .. } = &f.code[self.pc].op {
            if self.rules.has(Rules::NAMES_CALLEES) { self.missed.insert(*other, self.spellings.clone()); }
            let miss = self.at(*other)?;
            match callee {
                Some(callee) => {
                    let (tag, bits) = (self.tag(*callee as u32), self.bits(MemKind::I64, *callee as u32));
                    let found = super::super::super::native::exact_native(&mut self.b, tag, bits, abi::NATIVE_METHOD | ir::Intrinsic::MapGet as u64);
                    self.b.guard(found, miss);
                }
                None => self.check_methods(*kinds, miss),
            }
        }
        let range = self.overlay()?.whole.get(key);
        let kind = if range.is_some() { Kind::Int } else { kind };
        let v = self.numbers(bail)?.get(key, kind.ty().ok_or("a key without a type")?);
        let n = index_word(&mut self.b, (v, kind), bail);
        let limit = super::super::super::whole::EXACT;
        if range.map_or(kind == Kind::Num, |r| r.lo <= -limit || r.hi >= limit) { entries::integer_key(&mut self.b, n, bail); }
        Ok(self.find_entry(on, ir::Kinds::of(&[abi::ON_MAP]), n, bail)?.0)
    }

    /// What the current instruction reads of a variable, a capture or a constant, as [`Self::present_word`] gives it.
    /// Whoever holds that lives as long as this function runs, or is in a register. None for other instructions.
    fn held_word(&mut self, kept: Option<super::fields::Kept>, number: bool, bail: Block) -> Result<Option<(Value, Value)>, String> {
        let f = self.f;
        let (at, index) = match &f.code[self.pc].op {
            ir::Op::Const { value: Const::Nil, .. } => {
                let nil = self.b.iconst(Type::I64, 0);
                return Ok(Some((nil, nil)));
            }
            ir::Op::Const { value: Const::Null, .. } => return Ok(Some((self.b.iconst(Type::I64, i64::from(abi::NULL)), self.b.iconst(Type::I64, 0)))),
            ir::Op::Const { value: value @ Const::Text(_), .. } => {
                let k = self.build.pool.add(value);
                return Ok(Some(self.text_word(value, k)));
            }
            ir::Op::GetGlobal { name, .. } => {
                let name = self.build.pool.add(name);
                (self.found_again(kept, None, |l| Ok(l.global_cell(name, bail)))?, None)
            }
            ir::Op::GetInherited { proto, name, other, .. } => (self.inherited_at(*proto as u32, name, *other)?, None),
            ir::Op::GetCapture { index, .. } => (self.capture(*index as u32, bail), None),
            ir::Op::GetCapturedCell { index, .. } => (self.captured_cell(*index as u32, bail), Some(*index as u32)),
            ir::Op::GetStatic { index, unset, .. } => {
                let index = (*index | ir::STATIC) as u32;
                (self.captured_cell(index, bail), (!unset).then_some(index))
            }
            ir::Op::GetCell { cell, .. } => {
                let view = self.view(*cell as u32, bail);
                (self.cell_at(view, bail), None)
            }
            ir::Op::CaptureOf { closure, index, .. } => {
                let bits = self.bits(MemKind::I64, *closure as u32);
                let data = borrowed::known_closure(&mut self.b, bits);
                (borrowed::word(&mut self.b, data, *index as u32), None)
            }
            _ => return Ok(None),
        };
        if number && index.and_then(|index| self.cell_tag(index)) == Some(abi::NUM) {
            let v = self.b.load(MemKind::F64, at, abi::BITS_OFFSET as i32);
            return Ok(Some((v, v)));
        }
        Ok(Some(self.present_word(at, number, bail)))
    }

    /// Give the loans among `regs` owners in their registers, whose slots are empty, for an operation that looks there.
    /// [`Self::take_back`] ends that. Answers with which these are.
    pub(in super::super) fn lay_out(&mut self, regs: [u32; 2]) -> Vec<u32> {
        let mut out = Vec::new();
        for r in regs {
            let Some((head, bits)) = self.loan(r).filter(|_| !out.contains(&r)) else { continue };
            let tag = self.b.convert(ConvOp::Wrap, Type::I32, head);
            direct::retain(&mut self.b, tag, bits);
            self.put_word(r, head, bits);
            out.push(r);
        }
        out
    }

    pub(in super::super) fn take_back(&mut self, regs: Vec<u32>) -> Result<(), String> { regs.into_iter().try_for_each(|r| self.vacate(r)) }

    /// The two halves of the word at an address, or the number in it twice. Control goes to `bail` for a hole, and for
    /// anything else than the number.
    pub(super) fn present_word(&mut self, at: Value, number: bool, bail: Block) -> (Value, Value) {
        if number {
            let (tag, expected) = (self.b.load(MemKind::I32, at, abi::TAG_OFFSET as i32), self.int(abi::NUM));
            let fits = self.b.icmp(IntCC::Eq, tag, expected);
            self.b.guard(fits, bail);
            let v = self.b.load(MemKind::F64, at, abi::BITS_OFFSET as i32);
            return (v, v);
        }
        let head = self.b.load_halves(at, abi::TAG_OFFSET as i32);
        let (tag, hole) = (self.b.convert(ConvOp::Wrap, Type::I32, head), self.int(abi::HOLE));
        if self.leaves_object() {
            let (reference, head) = (self.int(abi::REF), self.b.iconst(Type::I64, i64::from(abi::REF)));
            let fits = self.b.icmp(IntCC::Eq, tag, reference);
            self.b.guard(fits, bail);
            // No value of a program has more in this half of a reference.
            return (head, self.b.load(MemKind::I64, at, abi::BITS_OFFSET as i32));
        }
        let present = self.b.icmp(IntCC::Ne, tag, hole);
        self.b.guard(present, bail);
        (head, self.b.load(MemKind::I64, at, abi::BITS_OFFSET as i32))
    }

    /// Whether the current instruction is expected to give an object, and what follows needs one. The tests of that are
    /// then this one.
    pub(super) fn leaves_object(&self) -> bool {
        let mut written = None;
        self.f.code[self.pc].op.visit(&mut |r, writes| if writes { written = Some(r); });
        written.is_some_and(|r| self.build.types.get(self.unit as usize).is_some_and(|types| types.object_after(self.pc, r))
            && super::used::as_object(self.f, self.pc, r))
    }

    /// The word of a loan, when the register is one here.
    pub(in super::super) fn loan(&mut self, r: u32) -> Option<(Value, Value)> {
        let o = self.overlay.as_mut().filter(|o| o.lent.contains(&r))?;
        let bail = self.b.current_block()?;
        let mut n = Numbers { b: &mut self.b, vars: &mut o.vars, whole: None, bail, rules: self.rules };
        Some((n.get(r | HEAD, Type::I64), n.get(r | BITS, Type::I64)))
    }

    pub(super) fn lend(&mut self, r: u32, (head, bits): (Value, Value)) -> Result<(), String> {
        let bail = self.b.current_block().ok_or("no current block")?;
        let mut n = self.numbers(bail)?;
        n.set(r | HEAD, head, Type::I64);
        n.set(r | BITS, bits, Type::I64);
        self.overlay()?.lent.insert(r);
        self.known.remove(&r);
        Ok(())
    }

    /// Give the loans that `read` names an owner in their register, and forget the others. Their slots own nothing.
    pub(super) fn give_owners(&mut self, read: impl Fn(u32) -> bool) -> Result<(), String> {
        self.overlay()?.late = false;
        for r in self.overlay()?.lent.clone() {
            let (head, bits) = self.loan(r).ok_or("no loan")?;
            self.overlay()?.lent.remove(&r);
            self.known.remove(&r);
            if !read(r) { continue; }
            let tag = self.b.convert(ConvOp::Wrap, Type::I32, head);
            direct::retain(&mut self.b, tag, bits);
            self.put_word(r, head, bits);
        }
        Ok(())
    }

    /// Make loans of what the general body left in these registers, where each owns what it has. Control goes to
    /// `general` with nothing changed when nobody else owns that.
    pub(super) fn borrow_back(&mut self, lent: &Loans, general: Block) -> Result<(), String> {
        let words: Vec<_> = lent.iter().map(|&r| {
            let (head, bits) = (self.head(r), self.bits(MemKind::I64, r));
            (r, head, bits, self.b.convert(ConvOp::Wrap, Type::I32, head))
        }).collect();
        for &(_, _, bits, tag) in &words {
            direct::when_counted(&mut self.b, tag, |b| {
                // All of them can have the same object.
                let (count, most) = (b.load(MemKind::I32, bits, abi::STRONG_OFFSET), b.iconst(Type::I32, words.len() as i64));
                let others = b.icmp(IntCC::Ugt, count, most);
                b.guard(others, general);
            });
        }
        for (r, head, bits, tag) in words {
            direct::when_counted(&mut self.b, tag, |b| direct::drop_other(b, bits));
            let zero = self.b.iconst(Type::I64, 0);
            self.put_word(r, zero, zero);
            self.lend(r, (head, bits))?;
        }
        Ok(())
    }

    /// Whether the value in a register counts as true, for the values that tell without a call.
    pub(super) fn straight_truth(&mut self, r: u32, bail: Block) -> Result<Value, String> {
        if let Some(v) = self.truth_known(r) { return Ok(v); }
        let head = match self.loan(r) { Some((head, _)) => head, None => self.head(r) };
        let bits = self.bits(MemKind::I64, r);
        let out = self.b.create_block();
        self.b.append_block_param(out, Type::I32);
        self.word_truth(head, bits, out, bail);
        self.b.switch_to_block(out);
        Ok(self.b.block_params(out)[0])
    }

    pub(super) fn word_truth(&mut self, head: Value, bits: Value, out: Block, bail: Block) {
        let tag = self.b.convert(ConvOp::Wrap, Type::I32, head);
        let half = self.b.iconst(Type::I64, 32);
        let aux = self.b.binary(Bin::Ushr, head, half);
        let aux = self.b.convert(ConvOp::Wrap, Type::I32, aux);
        borrowed::truth_of(&mut self.b, (tag, aux, bits), &self.build.ir.library, self.rules, out, bail);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::fields::tests::{read, store, typed, typed_with};
    use crate::ir::{Builder, Op};

    #[test]
    fn a_branch_can_borrow_a_flag_only_when_neither_exit_reads_the_element() {
        for (left, right) in [(true, false), (false, true), (false, false)] {
            let (t, _, m) = typed(|b| {
                let (dst, yes) = (b.reg(), b.label());
                b.emit(Op::GetIndex { dst, on: 0, key: 1 });
                b.branch(dst, true, yes);
                b.ret([if left { dst } else { 0 }]);
                b.bind(yes);
                b.ret([if right { dst } else { 1 }]);
            });
            assert_eq!(t.branch_only(&m.functions[0], 0, 2), !left && !right);
        }
    }

    /// The loans of register `r` before each instruction, for a function that has one capture.
    fn lent(r: usize, code: impl FnOnce(&mut Builder)) -> Vec<usize> {
        let (t, start, m) = typed(|b| { b.function().captures = 1; code(b); });
        (0..m.functions[0].code.len()).filter(|&pc| t.loans.get(&(start, pc)).is_some_and(|lent| lent.contains(&(r as u32)))).collect()
    }

    #[test]
    fn a_field_that_is_replaced_leaves_the_loans() {
        let code = |b: &mut Builder| {
            let r = b.regs(3);
            read(b, r, 0, "next");
            read(b, r + 1, r, "back");
            store(b, r, "back", 1);
            read(b, r + 1, r, "i");
            b.ret([r + 1]);
        };
        assert_eq!(lent(2, code), [1, 2, 3]);
        let (t, start, _) = typed(code);
        // What was there can have been the only owner of the loan.
        assert!(t.falls_back.contains(&(start, 3)));
        // Nothing says that this field has a number still.
        assert_eq!([2, 3].map(|pc| t.shapes[&(start, pc)].contains(&2)), [true, true]);
        assert!(t.shapes[&(start, 3)].iter().all(|&known| known & super::super::fields::OWN == 0));
    }

    #[test]
    fn what_looks_at_loans_only_leaves_them() {
        // Registers 0 and 1 are the parameters.
        let same = |b: &mut Builder, op: ir::Compare| {
            let r = b.regs(4);
            read(b, r, 0, "a");
            b.emit(Op::GetCapture { dst: r + 1, index: 0 });
            b.constant(r + 2, Const::text("a longer name"));
            b.compare(r + 3, op, r, r + 2);
            b.ret([r, r + 1, r + 3]);
        };
        assert_eq!(lent(2, |b| same(b, ir::Compare::Strict)), [1, 2, 3, 4]);
        assert_eq!(lent(3, |b| same(b, ir::Compare::Strict)), [2, 3, 4]);
        assert_eq!(lent(4, |b| same(b, ir::Compare::Strict)), [3]);
        // This one can run a function of an object.
        assert_eq!(lent(2, |b| same(b, ir::Compare::Eq)), [1, 2, 3]);
        assert_eq!(lent(2, |b| {
            let r = b.regs(2);
            read(b, r, 0, "a");
            b.emit(Op::Truth { dst: r + 1, src: r, negate: true });
            b.ret([r, r + 1]);
        }), [1, 2]);
    }

    #[test]
    fn expected_texts_are_compared_where_they_are() {
        // The fields are read as numbers without the expectation, as only a comparison uses them.
        let compared = |name: &str| typed(|b| {
            let r = b.regs(3);
            read(b, r, 0, name);
            read(b, r + 1, 1, name);
            b.compare(r + 2, ir::Compare::Lt, r, r + 1);
            let end = b.label();
            b.emit(Op::BranchCompare { op: ir::Compare::Gt, lhs: r, rhs: r + 1, when: false, to: end });
            b.emit(Op::Nop);
            b.bind(end);
            b.ret([r + 2]);
        });
        let (t, start, _) = compared("text");
        assert_eq!([2, 3].map(|pc| t.loans[&(start, pc)].iter().copied().collect::<Vec<_>>()), [[2, 3], [2, 3]]);
        assert_eq!(t.states[&(start, 3)].get(&4), Some(&Kind::Bool));
        assert_eq!([2, 3].map(|pc| t.reads_straight(pc, &t.states[&(start, pc)])), [true; 2]);
        let (t, start, _) = compared("other");
        assert_eq!([2, 3].map(|pc| t.reads_straight(pc, &t.states[&(start, pc)])), [false; 2]);
    }

    #[test]
    fn a_container_that_is_a_loan_is_read_by_position() {
        assert_eq!(lent(3, |b| {
            let r = b.regs(4);
            b.constant(r, Const::Num(0.0));
            b.emit(Op::GetCapture { dst: r + 1, index: 0 });
            b.emit(Op::GetIndex { dst: r + 2, on: r + 1, key: r });
            b.binary(r + 3, ir::Arith::Sub, r + 2, r);
            b.ret([r + 1, r + 3]);
        }), [2, 3, 4]);
    }

    #[test]
    fn a_copy_that_is_the_last_use_of_a_loan_hands_it_on() {
        let (t, start, _) = typed(|b| {
            b.function().captures = 1;
            let r = b.regs(3);
            b.emit(Op::GetCapture { dst: r, index: 0 });
            b.copy(r + 1, r);
            b.call(r + 2, 0, [1]);
            b.ret([r + 1]);
        });
        let lent = [1, 2].map(|pc| t.loans[&(start, pc)].iter().copied().collect::<Vec<_>>());
        assert_eq!(lent, [[2], [3]]);
        let returns = *t.held.keys().map(|(_, pc)| pc).max().unwrap();
        assert_eq!([2, 3].map(|r| t.held[&(start, returns)][r]), [false, true], "the call gives an owner to the copy alone");
    }

    #[test]
    fn a_copy_can_borrow_until_its_backing_owner_changes() {
        assert_eq!(lent(2, |b| {
            let r = b.regs(2);
            b.copy(r, 0);
            b.emit(Op::Truth { dst: r + 1, src: r, negate: false });
            b.ret([r, r + 1, 0]);
        }), [1, 2]);
        assert_eq!(lent(2, |b| {
            let r = b.reg();
            b.copy(r, 0);
            b.ret([r]);
        }), [1], "the parameter stays visible after the copy");
        assert_eq!(lent(3, |b| {
            let r = b.regs(2);
            b.emit(Op::NewCell { dst: r, src: 0 });
            b.copy(r + 1, r);
            b.ret([r + 1]);
        }), Vec::<usize>::new(), "a move takes the source owner");
        assert_eq!(lent(2, |b| {
            let r = b.reg();
            b.copy(r, 0);
            b.call(0, 1, [0]);
            b.ret([r, 0]);
        }), [1], "the call can overwrite the backing owner and throw");
    }

    #[test]
    fn a_copy_can_share_a_plain_slot_or_another_loan() {
        for value in [None, Some(Const::Nil), Some(Const::text("a longer name"))] {
            let mut expected = if value.is_some() { Loans::from([3]) } else { Loans::new() };
            let (t, start, _) = typed(|b| {
                let r = b.regs(2);
                b.constant(r, Const::Int(17));
                match value {
                    Some(k) => b.constant(r + 1, k),
                    None => b.emit(Op::Clear { first: r + 1, count: 1 }),
                }
                b.copy(r, r + 1);
                b.ret([r, r + 1]);
            });
            assert_eq!(t.loans[&(start, 2)], expected);
            expected.insert(2);
            assert_eq!(t.loans[&(start, 3)], expected);
        }
    }

    #[test]
    fn reading_a_possibly_unset_cell_guards_before_overwriting_the_input() {
        let (t, start, _) = typed(|b| {
            let r = b.regs(2);
            b.emit(Op::GetCell { dst: r, cell: 0, unset: true });
            b.emit(Op::Truth { dst: r + 1, src: 1, negate: true });
            b.ret([r, r + 1]);
        });
        assert!(t.falls_back.contains(&(start, 0)));
        assert_eq!(t.states[&(start, 2)].get(&3), Some(&Kind::Bool));
        assert_eq!(lent(0, |b| {
            b.emit(Op::GetCell { dst: 0, cell: 0, unset: true });
            b.ret([0]);
        }), Vec::<usize>::new());
    }

    #[test]
    fn an_attempt_that_lets_go_of_nothing_leaves_the_loans() {
        use ir::Intrinsic as I;
        // Register 2 is a loan of what the function captured, 3 what the attempt gives, 4 the callee behind the miss.
        let over = |id: I, kind: u8, given: usize| lent(2, |b| {
            let r = b.regs(3);
            b.emit(Op::GetCapture { dst: r, index: 0 });
            let (other, end) = (b.label(), b.label());
            b.emit(Op::Attempt { dst: given, id, on: r, kinds: ir::Kinds::of(&[kind]), callee: None, args: vec![0], other });
            b.jump(end);
            b.bind(other);
            b.emit(Op::GetField { dst: r + 2, on: r, name: Const::text("other"), called: true });
            b.emit(Op::Call { callee: r + 2, receiver: Some(r), args: ir::Args::one(0), results: ir::Results::NONE });
            b.bind(end);
            b.ret([r]);
        });
        for (id, kind) in [(I::ListPush, abi::ON_LIST), (I::TextUnitAt, abi::ON_TEXT), (I::TextFind, abi::ON_TEXT), (I::MapGet, abi::ON_MAP), (I::MapHas, abi::ON_SET)] {
            assert!(over(id, kind, 3).starts_with(&[1, 2]), "{id:?}");
        }
        // These drop what a container held, and that one gives its result to the register of the loan.
        for (id, kind, given) in [(I::ListPop, abi::ON_LIST, 3), (I::MapDelete, abi::ON_MAP, 3), (I::ListPush, abi::ON_LIST, 2)] {
            assert_eq!(over(id, kind, given), [1], "{id:?}");
        }
    }

    #[test]
    fn what_a_map_has_for_a_number_is_a_loan() {
        // Register 2 is the map, 3 the key and 4 what it gives. The call behind the miss gives 5, or that, too.
        let get = |key: Const, missed: usize| lent(4, |b| {
            let r = b.regs(4);
            b.emit(Op::GetCapture { dst: r, index: 0 });
            b.constant(r + 1, key);
            let (other, end) = (b.label(), b.label());
            b.emit(Op::Attempt { dst: r + 2, id: ir::Intrinsic::MapGet, on: r, kinds: ir::Kinds::of(&[abi::ON_MAP]), callee: None, args: vec![r + 1], other });
            b.jump(end);
            b.bind(other);
            b.call(r + 3, 0, [r + 1]);
            b.copy(r + 2, r + 3);
            b.bind(end);
            b.ret([missed]);
        });
        assert_eq!(get(Const::Num(1.0), 4), [3]);
        assert_eq!(get(Const::text("name"), 4), Vec::<usize>::new());
    }

    #[test]
    fn only_what_the_instructions_of_a_window_write_can_own_something_behind_it() {
        // A call at 1 runs in place of the instructions 0 to 1.
        let code = |b: &mut Builder| {
            let r = b.regs(4);
            b.copy(r + 1, 0);
            b.call(r, 1, [r + 1]);
            b.emit(Op::Nop);
            b.ret([r]);
        };
        let (t, start, _) = typed_with(code, &|pc| if pc == 0 { vec![2] } else { vec![] });
        let row = &t.held[&(start, 2)];
        assert!(row[0] && row[1] && row[2], "the inputs and the result: {row:?}");
        assert!(!row[4] && !row[5], "{row:?}");
    }

    #[test]
    fn a_register_goes_where_the_branch_that_read_it_last_leaves_it() {
        // A list or a truth is tested. The other side writes a truth there.
        let (t, start, m) = typed(|b| {
            let (i, r, lent) = (b.reg(), b.regs(3), b.reg());
            b.function().captures = 1;
            b.constant(i, Const::Num(0.0));
            let (end, no) = (b.label(), b.label());
            let head = b.here();
            b.emit(Op::BranchCompare { op: ir::Compare::Lt, lhs: i, rhs: 1, when: false, to: end });
            b.emit(Op::New { dst: r, kind: abi::LIST, items: vec![i] });
            b.emit(Op::GetCapture { dst: lent, index: 0 });
            b.branch_nil(r, false, no);
            read(b, r + 1, 0, "a");
            b.emit(Op::Truth { dst: r, src: r + 1, negate: true });
            b.bind(no);
            b.emit(Op::Truth { dst: r + 2, src: r, negate: false });
            read(b, r + 2, lent, "b");
            b.emit(Op::Increment { dst: i, src: i, by: 1 });
            b.jump(head);
            b.bind(end);
            b.ret([i]);
        });
        let f = &m.functions[0];
        let test = f.code.iter().position(|i| matches!(i.op, Op::BranchNil { .. })).unwrap();
        let tested = match f.code[test].op { Op::BranchNil { test, .. } => test, _ => unreachable!() };
        assert!(t.held[&(start, test)][tested]);
        assert!(t.leaving[&(test, (start, test + 1))].contains(&(tested as u32)), "{:?}", t.leaving);
        assert!(!t.held[&(start, test + 1)][tested]);
        // Its last owner goes in the general body where the loan would not live through that.
        assert!(!t.loans[&(start, test + 1)].is_empty() && t.falls_back.contains(&(start, test + 1)));
    }

    #[test]
    fn what_only_the_call_behind_a_miss_needs_goes_there() {
        // Adds up the characters of a text. Where the attempt misses, a call finds the character, or what runs in place
        // of the call and the copy of its result.
        let ([head, call, add], [i, sum, unit, callee]) = ([2, 6, 8], [2, 3, 4, 5]);
        let code = |b: &mut Builder| {
            b.regs(4);
            b.constant(i, Const::Num(0.0));
            b.constant(sum, Const::Num(0.0));
            let (end, other, both) = (b.label(), b.label(), b.label());
            let start = b.here();
            b.emit(Op::BranchCompare { op: ir::Compare::Lt, lhs: i, rhs: 1, when: false, to: end });
            b.emit(Op::Attempt { dst: unit, id: ir::Intrinsic::TextUnitAt, on: 0, kinds: ir::Kinds::of(&[abi::ON_TEXT]), callee: None, args: vec![i], other });
            b.jump(both);
            b.bind(other);
            b.emit(Op::New { dst: callee, kind: abi::LIST, items: vec![] });
            b.emit(Op::Call { callee, receiver: None, args: ir::Args::one(i), results: ir::Results::NONE });
            b.copy(unit, callee);
            b.bind(both);
            b.emit(Op::Binary { dst: sum, op: ir::Arith::Add, lhs: sum, rhs: ir::Operand::Reg(unit), in_place: false });
            b.emit(Op::Increment { dst: i, src: i, by: 1 });
            b.jump(start);
            b.bind(end);
            b.ret([sum]);
        };
        let (t, start, _) = typed_with(code, &|pc| if pc == call { vec![add] } else { vec![] });
        let owns = |pc: usize| [unit, callee].map(|r| t.held[&(start, pc)][r]);
        assert!(owns(call)[1]);
        // The way there checks that the character is a number.
        assert_eq!((owns(add), owns(head)), ([false; 2], [false; 2]), "{:?}", t.leaving);
        assert!(t.leaving.keys().all(|(from, _)| (call..add).contains(from)), "{:?}", t.leaving);
    }

    #[test]
    fn a_loan_goes_through_a_loop_in_which_nothing_can_end_it() {
        // Counts up to the first argument, and reads what it captured on each turn and after that.
        let turns = |calls: bool| {
            let (mut head, mut after) = (0, 0);
            let lent = lent(2, |b| {
                let (list, i, x) = (b.reg(), b.reg(), b.regs(2));
                b.emit(Op::GetCapture { dst: list, index: 0 });
                b.constant(i, Const::Num(0.0));
                let end = b.label();
                let start = b.here();
                head = b.function().code.len();
                b.emit(Op::BranchCompare { op: ir::Compare::Lt, lhs: i, rhs: 1, when: false, to: end });
                b.compare(x, ir::Compare::Strict, list, 0);
                if calls { b.call(x + 1, 0, [i]); }
                b.emit(Op::Increment { dst: i, src: i, by: 1 });
                b.jump(start);
                b.bind(end);
                after = b.function().code.len();
                b.ret([list]);
            });
            (lent.contains(&(head - 1)), lent.contains(&head), lent.contains(&after))
        };
        assert_eq!(turns(false), (true, true, true));
        assert_eq!(turns(true), (true, false, false));
    }

    #[test]
    fn a_way_that_only_a_changed_library_takes_ends_nothing() {
        let after = |steps: bool| {
            let mut last = 0;
            let (t, start, _) = typed(|b| {
                b.function().captures = 1;
                let (r, test, out) = (b.reg(), b.reg(), b.reg());
                let (usual, over) = (b.label(), b.label());
                b.emit(Op::GetCapture { dst: r, index: 0 });
                b.emit(Op::Intact { dst: test, steps });
                b.branch(test, false, usual);
                b.emit(Op::Library { dst: out, id: crate::ir::Intrinsic::Floor, args: vec![1] });
                b.jump(over);
                b.bind(usual);
                last = b.function().code.len();
                b.call(out, 0, [1]);
                b.bind(over);
                b.ret([r, out]);
            });
            (t.states.contains_key(&(start, last)), t.falls_back.contains(&(start, last)), t.loans[&(start, last + 1)].contains(&2))
        };
        assert_eq!(after(false), (false, true, true));
        assert_eq!(after(true), (true, false, false));
    }

    #[test]
    fn what_can_let_go_of_the_value_ends_its_loan() {
        assert_eq!(lent(2, |b| {
            let r = b.regs(1);
            b.emit(Op::GetCapturedCell { dst: r, index: 0 });
            b.emit(Op::SetCapturedCell { index: 0, src: 1 });
            b.ret([r]);
        }), Vec::<usize>::new(), "a variable that holds numbers is read as one");
        assert_eq!(lent(2, |b| {
            let r = b.regs(1);
            b.emit(Op::GetCapture { dst: r, index: 0 });
            b.emit(Op::SetCapturedCell { index: 0, src: 1 });
            b.ret([r]);
        }), [1]);
        assert_eq!(lent(2, |b| {
            let r = b.regs(2);
            b.emit(Op::GetCapture { dst: r, index: 0 });
            b.call(r + 1, 1, [0]);
            b.ret([r, r + 1]);
        }), [1]);
    }
}
