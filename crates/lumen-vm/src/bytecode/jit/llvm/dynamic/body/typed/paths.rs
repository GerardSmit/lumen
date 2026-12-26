//! What fields held when they were read last. While nothing runs that could change one, the word that was read is what
//! the next read gives, so that needs no look at the object at all. A field is named by a path: from a register, or
//! from what another path gave, so `a.b.c` and `a.b.d` read `a.b` once, whichever registers they go through.
//!
//! Such a word is held as a loan is, by the object it was found in or behind, and it ends where all loans end. A store
//! that ends none forgets the fields of its name.
use super::*;
use super::loans::Plan;

/// The SSA variables of the two halves of the words, apart from numbers, loans and objects.
const WORDS: u32 = 1 << 31 | 1 << 30 | 1 << 29;

/// Longer paths, and more of them, start at a register again.
const DEEPEST: usize = 3;
const MOST: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Base { Register(u32), Word(u32) }

pub(super) struct Path { base: Base, name: Const }

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Fact {
    /// The word of this path is known.
    Word(u32),
    /// The register has what the path gave.
    Holds(u32, u32),
}

pub(super) type Facts = BTreeSet<Fact>;

/// The path that an instruction reads, and whether its word is known before that.
pub(super) type Reading = Option<(u32, bool)>;

impl Typed {
    /// What the instruction reads, when it reads a field with one way only.
    pub(super) fn reading(&self, f: &ir::Function, pc: usize, before: &Regs, facts: &Facts) -> Reading {
        if !self.reads_straight(pc, before) { return None; }
        let (Some(&(on, None)), ir::Op::GetField { name, .. }) = (self.fields.get(&pc), &f.code[pc].op) else { return None };
        let held = facts.iter().find_map(|fact| match fact { Fact::Holds(r, id) if *r == on => Some(*id), _ => None });
        let base = held.filter(|&id| self.depth(id) < DEEPEST).map_or(Base::Register(on), Base::Word);
        let mut paths = self.paths.borrow_mut();
        let id = match paths.iter().position(|p| p.base == base && p.name == *name) {
            Some(id) => id as u32,
            None if paths.len() < MOST => {
                paths.push(Path { base, name: name.clone() });
                paths.len() as u32 - 1
            }
            None => return None,
        };
        Some((id, facts.contains(&Fact::Word(id))))
    }

    fn depth(&self, id: u32) -> usize {
        let paths = self.paths.borrow();
        let (mut id, mut depth) = (id, 1);
        while let Base::Word(before) = paths[id as usize].base { id = before; depth += 1; }
        depth
    }

    /// Forget the paths that `gone` names, and all that go on from them.
    fn forget(&self, facts: &mut Facts, gone: impl Fn(usize, &Path) -> bool) {
        let paths = self.paths.borrow();
        // A path is younger than the one it goes on from.
        let mut out = vec![false; paths.len()];
        for (id, path) in paths.iter().enumerate() {
            out[id] = gone(id, path) || matches!(path.base, Base::Word(before) if out[before as usize]);
        }
        facts.retain(|fact| match fact { Fact::Word(id) | Fact::Holds(_, id) => !out[*id as usize] });
    }

    /// Forget the words that start at a register that is not `live` any more, which no read can ask for. A pair of
    /// reads can be done at once, and then the register between them was never written.
    pub(super) fn keep_paths(&self, facts: &mut Facts, live: &BTreeSet<u32>) {
        let paths = self.paths.borrow();
        facts.retain(|fact| !matches!(fact, Fact::Word(id) if matches!(paths[*id as usize].base, Base::Register(r) if !live.contains(&r))));
    }

    /// What the operation, which reads `reading`, leaves of what is known, when `plan` is what it does to loans.
    pub(super) fn follow_paths(&self, f: &ir::Function, plan: Plan, act: &Act, pc: usize, before: &Regs, reading: Reading, facts: &mut Facts) {
        let Some(u) = uses(act, before, false).filter(|_| !matches!(plan, Plan::Late | Plan::LendLate(_) | Plan::End)) else {
            facts.clear();
            return;
        };
        let copied = match act {
            Act::Copy(to, from) => facts.iter().find_map(|fact| match fact { Fact::Holds(r, id) if r == from => Some(Fact::Holds(*to, *id)), _ => None }),
            _ => None,
        };
        if !facts.is_empty() && !u.writes.is_empty() {
            facts.retain(|fact| !matches!(fact, Fact::Holds(r, _) if u.writes.contains(r)));
            self.forget(facts, |_, path| matches!(path.base, Base::Register(r) if u.writes.contains(&r)));
        }
        facts.extend(copied);
        if let ir::Op::SetField { name, .. } = &f.code[pc].op { self.forget(facts, |_, path| path.name == *name); }
        let Some((id, known)) = reading else { return };
        // The register it started from has something else now.
        if matches!(self.paths.borrow()[id as usize].base, Base::Register(r) if u.writes.contains(&r)) { return; }
        if !known {
            self.forget(facts, |other, _| other == id as usize);
            facts.insert(Fact::Word(id));
        }
        if !self.expected.contains(&pc) { facts.extend(u.writes.first().map(|&r| Fact::Holds(r, id))); }
    }
}

impl Lower<'_, '_, '_> {
    /// The word of a path that is known, as [`Self::present_word`] gives it.
    pub(super) fn path_word(&mut self, id: u32, number: bool, bail: Block) -> Result<(Value, Value), String> {
        let mut n = self.numbers(bail)?;
        let (head, bits) = (n.get(WORDS | id * 2, Type::I64), n.get(WORDS | id * 2 | 1, Type::I64));
        if !number { return Ok((head, bits)); }
        let (tag, expected) = (self.b.convert(ConvOp::Wrap, Type::I32, head), self.int(abi::NUM));
        let fits = self.b.icmp(IntCC::Eq, tag, expected);
        self.b.guard(fits, bail);
        let v = self.b.convert(ConvOp::Bitcast, Type::F64, bits);
        Ok((v, v))
    }

    pub(super) fn keep_path(&mut self, id: u32, word: (Value, Value), number: bool, bail: Block) -> Result<(), String> {
        let (head, bits) = if number {
            (self.b.iconst(Type::I64, i64::from(abi::NUM)), self.b.convert(ConvOp::Bitcast, Type::I64, word.0))
        } else { word };
        let mut n = self.numbers(bail)?;
        n.set(WORDS | id * 2, head, Type::I64);
        n.set(WORDS | id * 2 | 1, bits, Type::I64);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::fields::tests::{read, store, typed};
    use crate::ir::Builder;

    /// Which of the reads, by instruction, find what an earlier one read.
    fn known(code: impl FnOnce(&mut Builder)) -> Vec<usize> {
        let (t, start, m) = typed(code);
        let f = &m.functions[0];
        (0..f.code.len()).filter(|&pc| {
            let node = (start, pc);
            t.states.get(&node).is_some_and(|regs| t.reading(f, pc, regs, &t.facts[&node]).is_some_and(|(_, known)| known))
        }).collect()
    }

    #[test]
    fn a_field_is_read_once_through_whichever_registers() {
        assert_eq!(known(|b| {
            let r = b.regs(4);
            read(b, r, 0, "a");
            read(b, r + 1, r, "x");
            read(b, r + 2, 0, "a");
            read(b, r + 3, r + 2, "x");
            read(b, r + 3, r + 2, "y");
            b.ret([r + 1, r + 3]);
        }), [2, 3]);
    }

    #[test]
    fn a_store_of_the_name_and_another_object_are_read_again() {
        assert_eq!(known(|b| {
            let r = b.regs(3);
            read(b, r, 0, "a");
            read(b, r + 1, 1, "b");
            b.binary(r + 2, ir::Arith::Sub, r, r + 1);
            // It can be the same object.
            store(b, 1, "a", r + 2);
            read(b, r, 0, "a");
            read(b, r + 1, 1, "b");
            b.ret([r, r + 1]);
        }), Vec::<usize>::new(), "a store that nothing before it used leaves for what adds a field");
        assert_eq!(known(|b| {
            let r = b.regs(3);
            read(b, r, 1, "a");
            read(b, r + 1, 0, "b");
            b.binary(r + 2, ir::Arith::Sub, r, r + 1);
            store(b, 1, "a", r + 2);
            read(b, r, 1, "a");
            read(b, r + 1, 0, "b");
            b.ret([r, r + 1]);
        }), [5]);
        assert_eq!(known(|b| {
            let r = b.regs(2);
            read(b, r, 0, "a");
            b.copy(0, 1);
            read(b, r + 1, 0, "a");
            b.ret([r, r + 1]);
        }), Vec::<usize>::new());
    }

    #[test]
    fn a_call_ends_what_is_known_and_a_way_that_did_not_read_tells_nothing() {
        assert_eq!(known(|b| {
            let r = b.regs(3);
            read(b, r, 0, "a");
            b.call(r + 1, 1, [r]);
            read(b, r + 2, 0, "a");
            b.ret([r + 2]);
        }), Vec::<usize>::new());
        assert_eq!(known(|b| {
            let r = b.regs(2);
            let end = b.label();
            b.branch(1, true, end);
            read(b, r, 0, "a");
            b.bind(end);
            read(b, r + 1, 0, "a");
            read(b, r + 1, 0, "a");
            b.ret([r + 1]);
        }), [3]);
    }
}
