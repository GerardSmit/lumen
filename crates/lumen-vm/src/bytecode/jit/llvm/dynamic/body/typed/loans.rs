//! Values that the typed body reads without taking an owner: loans. An element or a field stays where it is as
//! long as nothing that runs can release or replace it, so between the read and the last use a loan needs no
//! count, and the activation does not see it. What could end that, such as a call or a store, first gives every
//! loan that is still read an owner in its register. So does leaving for the general body.
//!
//! [`Typed::plan`] alone decides what an operation does to loans. The analysis and the lowering both follow it.
use super::*;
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
    /// Copy a loan to another register.
    Share(u32, u32),
    /// The operation can run anything.
    End,
}

/// What the lowering knows of a function that [`Typed`] does not.
pub(in super::super) struct Around<'a> {
    /// Where control can go on after a window that starts at an instruction.
    pub windows: &'a dyn Fn(usize) -> Vec<usize>,
    /// The field read at an instruction goes by the cache of the site alone.
    pub fields: &'a dyn Fn(usize) -> bool,
    /// Code there is worth its size.
    pub warm: &'a dyn Fn(usize) -> bool,
}

/// The SSA variables of the two halves of a loan, apart from the numbers in registers.
const HEAD: u32 = 1 << 29;
const BITS: u32 = 1 << 30;

impl Typed {
    /// Solve which registers are loans before each instruction, and with that which slots own something.
    pub(in super::super) fn find_loans(&mut self, f: &ir::Function, around: &Around<'_>) {
        // Without facts on the slots nothing is known to be free for a loan.
        if self.held.is_empty() { return; }
        self.straight = (0..f.code.len()).filter(|&pc| {
            if !(around.warm)(pc) || !(around.windows)(pc).is_empty() || self.acts.get(&pc).is_none_or(|a| a.len() != 1) { return false; }
            match &f.code[pc].op {
                ir::Op::GetField { .. } => (around.fields)(pc) && !self.counts.contains(&pc),
                ir::Op::SetField { .. } => (around.fields)(pc) && super::fields::replaces(f, pc),
                ir::Op::GetIndex { .. } => self.elements.contains_key(&pc) && pc + 1 < f.code.len(),
                ir::Op::Branch { .. } => true,
                _ => false,
            }
        }).collect();
        self.find_fields(f);
        self.busy = (0..f.code.len()).filter(|&pc| !(around.windows)(pc).is_empty()).collect();
        // Control comes there from the general body, too, which has owners in registers.
        let heads: BTreeSet<usize> = self.acts.iter().flat_map(|(&pc, acts)| acts.iter().filter_map(target).filter(move |&to| to <= pc)).collect();
        let inputs = ir::live::inputs(f);
        let first = (self.first, 0);
        let mut held = BTreeMap::from([(first, (0..f.regs).map(|r| r < inputs).collect::<Vec<bool>>())]);
        let mut loans = BTreeMap::from([(first, Loans::new())]);
        let mut shapes = BTreeMap::from([(first, Loans::new())]);
        let mut work = BTreeSet::from([first]);
        while let Some(node) = work.pop_first() {
            let (state, pc) = (self.nodes[&node].0, node.1);
            let Some(entering) = self.states.get(&node) else { continue };
            let (mut regs, mut row, mut lent) = (entering.clone(), held[&node].clone(), loans[&node].clone());
            let mut shaped = shapes[&node].clone();
            let (mut edges, mut live, mut committed) = (Vec::new(), true, false);
            // A window sees the registers of the activation alone.
            for to in (around.windows)(pc) { edges.push(((state, to), vec![true; f.regs], Loans::new(), Loans::new())); }
            if !(around.windows)(pc).is_empty() { give(&mut lent, &mut row); shaped.clear(); }
            let policy = self.policy_at(pc);
            for act in &self.acts[&pc] {
                let before = regs.clone();
                let native = policy.apply(act, &mut regs, &self.live[&pc], &mut committed, &|r| self.clean.at(pc, r as usize)).is_some();
                let plan = self.plan(node, act, &before, native, &row, &lent);
                self.follow(plan, act, &before, &regs, native, &mut row, &mut lent);
                self.follow_shapes(plan, act, pc, &before, native, &mut shaped);
                edges.extend(target(act).map(|to| ((state, to), row.clone(), lent.clone(), shaped.clone())));
                if matches!(act, Act::Goto(_) | Act::Return(_) | Act::Leave(_)) { live = false; break; }
            }
            if live && self.acts.contains_key(&(pc + 1)) { edges.push(((state, pc + 1), row, lent, shaped)); }
            for (to, row, mut lent, mut shaped) in edges {
                if Some(to) == self.end || !self.states.contains_key(&to) { continue; }
                let Some(live) = self.live.get(&to.1) else { continue };
                lent.retain(|r| live.contains(r));
                shaped.retain(|&known| live.contains(&self.object_of(known)));
                let mut row = row;
                if heads.contains(&to.1) { shaped.clear(); }
                if heads.contains(&to.1) { for r in std::mem::take(&mut lent) { row[r as usize] = true; } }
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
                if changed { work.insert(to); }
            }
        }
        // The nodes that may leave for the general body.
        for (&node, regs) in &self.states {
            if self.straight.contains(&node.1) && self.reads_straight(node.1, regs) { self.falls_back.insert(node); }
        }
        (self.held, self.loans, self.shapes) = (held, loans, shapes);
        self.lends = true;
    }

    /// Whether the instruction is lowered with one way only.
    pub(super) fn reads_straight(&self, pc: usize, before: &Regs) -> bool {
        if !self.straight.contains(&pc) { return false; }
        if let Some(&(on, Some(src))) = self.fields.get(&pc) {
            return before.get(&on).is_none_or(|k| k.ty().is_none()) && super::fields::storable(before.get(&src).copied());
        }
        match &self.acts[&pc][0] {
            Act::Effect { .. } => self.elements.get(&pc).is_none_or(|(_, key)| before.get(key).copied().is_some_and(numeric)),
            Act::Lookup { receiver: None, .. } => true,
            Act::If { test, .. } => before.get(test).is_none(),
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
            if matches!(act, Act::If { .. }) { return Plan::Keep; }
            if let Some((_, Some(src))) = self.fields.get(&pc) {
                // A number takes the place of something without an owner, or the store leaves for the general body.
                return if before.get(src) == Some(&Kind::Num) { Plan::Keep } else { Plan::Late };
            }
            let Some(dst) = uses(act, before, false).and_then(|u| u.writes.first().copied()) else { return Plan::End };
            return match (self.expected.contains(&pc), free(dst)) {
                (true, true) => Plan::Keep,
                (true, false) => Plan::Late,
                (false, true) => Plan::Lend(dst),
                (false, false) => Plan::LendLate(dst),
            };
        }
        match act {
            Act::Goto(_) | Act::Nop | Act::Line => return Plan::Keep,
            // Only the tag is looked at.
            Act::IfNil { .. } => return Plan::Keep,
            Act::IfCmp { op: CmpOp::Eq | CmpOp::Ne, x, y, .. } if [x, y].iter().any(|r| before.get(r) == Some(&Kind::Nil)) => return Plan::Keep,
            Act::Copy(to, from) if single && lent.contains(from) && free(*to) && to != from => return Plan::Share(*to, *from),
            _ => {}
        }
        let Some(u) = uses(act, before, false).filter(|u| single && unread(&u.reads)) else { return Plan::End };
        if native {
            // A store of a number replaces a number.
            return if u.writes.iter().all(|&r| free(r)) { Plan::Keep } else { Plan::Late };
        }
        if matches!(act, Act::Set(_, Const::Nil) | Act::Clear { .. }) && u.writes.iter().all(|&r| free(r)) { return Plan::Keep; }
        Plan::End
    }

    /// Apply a plan to what is known.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn follow(&self, plan: Plan, act: &Act, before: &Regs, after: &Regs, native: bool, row: &mut [bool], lent: &mut Loans) {
        match plan {
            Plan::Keep | Plan::Lend(_) | Plan::Share(..) => {}
            Plan::Late | Plan::LendLate(_) | Plan::End => give(lent, row),
        }
        match uses(act, before, false) {
            None => row.fill(true),
            Some(u) => {
                let straight = matches!(plan, Plan::Lend(_) | Plan::LendLate(_) | Plan::Share(..));
                for r in u.writes {
                    lent.remove(&r);
                    row[r as usize] = !(native || straight || matches!(after.get(&r), Some(Kind::Nil)) || after.get(&r).is_some_and(|k| k.ty().is_some()));
                }
            }
        }
        match plan {
            Plan::Lend(r) | Plan::LendLate(r) => { lent.insert(r); }
            Plan::Share(to, _) => { lent.insert(to); }
            _ => {}
        }
    }
}

/// Loans that somebody may still read get owners in their registers.
fn give(lent: &mut Loans, row: &mut [bool]) {
    for r in std::mem::take(lent) { row[r as usize] = true; }
}

impl Typed {
    /// The instructions whose result becomes a loan.
    pub(super) fn lending(&self) -> BTreeSet<usize> {
        self.straight.iter().copied().filter(|pc| !self.expected.contains(pc)).collect()
    }

    /// Whether control comes back to the node in a loop.
    pub(super) fn heads_have(&self, node: &Node) -> bool {
        self.acts.iter().any(|(&pc, acts)| acts.iter().filter_map(target).any(|to| to <= pc && to == node.1))
    }
}

impl Lower<'_, '_, '_> {
    /// Carry out what has one way only, see [`Typed::reads_straight`]. `had` is what is known of the object of the field.
    pub(super) fn straight(&mut self, t: &Typed, act: &Act, before: &Regs, had: super::fields::Had, bail: Block, skipped: &mut BTreeSet<u32>) -> Result<(), String> {
        if let Some(&(on, Some(src))) = t.fields.get(&self.pc) { return self.straight_store(t, (on, src), before, had, bail); }
        if let Act::If { test, when, to } = act {
            let v = self.straight_truth(*test, bail)?;
            return self.branch(v, *when, *to);
        }
        let dst = uses(act, before, false).and_then(|u| u.writes.first().copied()).ok_or("a read without a result")?;
        let number = t.expected.contains(&self.pc);
        let word = if let Some(&(on, key)) = t.elements.get(&self.pc) {
            let kind = if self.overlay()?.whole.contains(&key) { Kind::Int } else { before[&key] };
            let key = self.numbers(bail)?.get(key, kind.ty().ok_or("an index without a type")?);
            let index = index_word(&mut self.b, (key, kind), bail);
            let index = self.element_position(index, self.rules.index(), bail);
            self.element_word(on, index, number, bail)?
        } else {
            let &(on, _) = t.fields.get(&self.pc).ok_or("no field read")?;
            let at = self.straight_slot(on, had, t.places.get(&self.pc).copied(), false, bail)?;
            self.present_word(at, number, bail)
        };
        self.overlay()?.whole.remove(&dst);
        if self.overlay()?.late { let live = &t.live[&self.pc]; self.give_owners(|r| live.contains(&r))?; }
        if t.vacant((self.state, self.pc), dst) {
            skipped.insert(dst);
        } else if !self.never_held(dst) && before.get(&dst).is_none_or(|k| k.ty().is_none()) {
            self.vacate(dst)?;
            skipped.insert(dst);
        }
        if number { self.numbers(bail)?.set(dst, word.0, Type::F64); return Ok(()); }
        self.lend(dst, word)
    }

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
        let head = self.b.load(MemKind::I64, at, abi::TAG_OFFSET as i32);
        let (tag, hole) = (self.b.convert(ConvOp::Wrap, Type::I32, head), self.int(abi::HOLE));
        let present = self.b.icmp(IntCC::Ne, tag, hole);
        self.b.guard(present, bail);
        (head, self.b.load(MemKind::I64, at, abi::BITS_OFFSET as i32))
    }

    /// The word of a loan, when the register is one here.
    pub(in super::super) fn loan(&mut self, r: u32) -> Option<(Value, Value)> {
        let o = self.overlay.as_mut().filter(|o| o.lent.contains(&r))?;
        let bail = self.b.current_block()?;
        let mut n = Numbers { b: &mut self.b, vars: &mut o.vars, bail, rules: self.rules };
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

    /// Whether the value in a register counts as true, for the values that tell without a call.
    pub(super) fn straight_truth(&mut self, r: u32, bail: Block) -> Result<Value, String> {
        let head = match self.loan(r) { Some((head, _)) => head, None => self.head(r) };
        let bits = self.bits(MemKind::I64, r);
        let tag = self.b.convert(ConvOp::Wrap, Type::I32, head);
        let half = self.b.iconst(Type::I64, 32);
        let aux = self.b.binary(Bin::Ushr, head, half);
        let aux = self.b.convert(ConvOp::Wrap, Type::I32, aux);
        let out = self.b.create_block();
        self.b.append_block_param(out, Type::I32);
        borrowed::truth_of(&mut self.b, (tag, aux, bits), &self.build.ir.library, self.rules, out, bail);
        self.b.switch_to_block(out);
        Ok(self.b.block_params(out)[0])
    }
}
