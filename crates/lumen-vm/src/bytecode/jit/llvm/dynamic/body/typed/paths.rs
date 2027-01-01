//! What fields and elements held when they were read last. While nothing runs that could change one, the word that was
//! read is what the next read gives, so that needs no look at the object at all. A field is named by a path: from a
//! register, a variable, or from what another path gave, so `a.b.c` and `a.b.d` read `a.b` once, whichever registers
//! they go through. The key of an element is what its register was computed from, so `a[y * n + x]` is one place too.
//!
//! Such a word is held as a loan is, by the object it was found in or behind, and what can run anything ends it. A store
//! that ends none forgets the fields of its name, and one into a list the elements. Where only some ways to an instruction know a word, or where one that
//! is seldom taken can have changed it, the variable of the word itself tells: it has [`UNKNOWN`] on the others. So a
//! loop reads a field once, unless its turns change it.
use super::*;
use super::loans::Plan;

/// The SSA variables of the two halves of the words, apart from numbers, loans and objects.
const WORDS: u32 = 1 << 31 | 1 << 30 | 1 << 29;

/// In place of a word that is not known on this way. No field gives that.
const UNKNOWN: i64 = abi::HOLE as i64;

/// Longer paths, and more of them, start at a register again.
const DEEPEST: usize = 6;
const MOST: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Base { Register(u32), Word(u32), Function }

#[derive(Clone, Debug, PartialEq)]
enum Name {
    Field(Const),
    /// At the number that this computes.
    Element(u32),
    /// What a closure has under this number.
    Capture(u32),
    /// What the cell has that is captured under this number, or a static.
    Variable(u32),
    /// What the cell in the register has.
    Contents,
    Global(Const),
}

/// `number`: it was read for a number, so that an array of numbers can have it.
pub(super) struct Path { base: Base, name: Name, number: bool }

/// How a key is computed from registers and constants.
#[derive(Clone, Debug, PartialEq)]
enum Sum {
    Register(u32),
    Const(Const),
    Step(u32, i32),
    Arith(ir::Arith, u32, u32),
}

/// The computations of keys, each with the registers it goes by.
#[derive(Default)]
pub(super) struct Sums {
    /// The registers that keys are computed in.
    keys: BTreeSet<u32>,
    all: Vec<(Sum, BTreeSet<u32>)>,
}

impl Sums {
    fn new(keys: BTreeSet<u32>) -> Self { Self { keys, all: Vec::new() } }

    fn number(&mut self, sum: Sum) -> Option<u32> {
        if let Some(id) = self.all.iter().position(|(s, _)| *s == sum) { return Some(id as u32); }
        if self.all.len() == MOST { return None; }
        let of = |id: u32| self.all[id as usize].1.iter().copied();
        let from = match sum {
            Sum::Register(r) => BTreeSet::from([r]),
            Sum::Const(_) => BTreeSet::new(),
            Sum::Step(x, _) => of(x).collect(),
            Sum::Arith(_, x, y) => of(x).chain(of(y)).collect(),
        };
        self.all.push((sum, from));
        Some(self.all.len() as u32 - 1)
    }

    /// What the register has.
    fn of(&mut self, facts: &Facts, r: u32) -> Option<u32> {
        let known = facts.iter().find_map(|fact| match *fact { Fact::Is(at, sum) if at == r => Some(sum), _ => None });
        known.or_else(|| self.number(Sum::Register(r)))
    }

    /// What the operation computes, when that is a key or goes into one.
    fn made(&mut self, facts: &Facts, act: &Act) -> Option<Fact> {
        let (to, sum) = match act {
            Act::Set(to, value @ (Const::Num(_) | Const::Int(_) | Const::Int32(_))) if self.keys.contains(to) => (*to, self.number(Sum::Const(value.clone()))?),
            Act::Copy(to, from) if self.keys.contains(to) => (*to, self.of(facts, *from)?),
            Act::Step(to, from, by) if self.keys.contains(to) => {
                let from = self.of(facts, *from)?;
                (*to, self.number(Sum::Step(from, *by))?)
            }
            Act::Arith(op, to, x, y) if self.keys.contains(to) => {
                let x = self.of(facts, *x)?;
                let y = match y { Rhs::Reg(y) => self.of(facts, *y)?, Rhs::Const(value) => self.number(Sum::Const(value.clone()))? };
                (*to, self.number(Sum::Arith(*op, x, y))?)
            }
            _ => return None,
        };
        // A register that counts on has something else than what it was computed from.
        (!self.all[sum as usize].1.contains(&to)).then_some(Fact::Is(to, sum))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Fact {
    /// The word of this path is known.
    Word(u32),
    /// It is known on some ways.
    Maybe(u32),
    /// The register has what the path gave.
    Holds(u32, u32),
    /// The register has what this computes.
    Is(u32, u32),
}

pub(super) type Facts = BTreeSet<Fact>;

/// The path that an instruction reads, and what is known of its word before that: the fact, if any.
pub(super) type Reading = Option<(u32, Option<Fact>)>;

/// The paths whose words are known on some way at least.
pub(super) fn words(facts: &Facts) -> impl Iterator<Item = u32> + '_ {
    facts.iter().filter_map(|fact| match *fact { Fact::Word(id) | Fact::Maybe(id) => Some(id), Fact::Holds(..) | Fact::Is(..) => None })
}

/// What was known can have changed on a way that is seldom taken, which forgets the words, see [`Lower::forget_words`].
pub(super) fn doubt(facts: &mut Facts) {
    *facts = facts.iter().map(|fact| match *fact { Fact::Word(id) => Fact::Maybe(id), other => other }).collect();
}

/// At the head of a loop, nothing is known on the way in from the general body.
pub(super) fn enter_loop(facts: &mut Facts) {
    doubt(facts);
    facts.retain(|fact| matches!(fact, Fact::Maybe(_)));
}

/// Two ways meet. Whether that changed what is known in `all`.
pub(super) fn join(all: &mut Facts, other: &Facts) -> bool {
    let known: BTreeSet<u32> = words(all).chain(words(other)).collect();
    let mut out: Facts = known.into_iter().map(|id| {
        let sure = Fact::Word(id);
        if all.contains(&sure) && other.contains(&sure) { sure } else { Fact::Maybe(id) }
    }).collect();
    out.extend(all.intersection(other).filter(|fact| matches!(fact, Fact::Holds(..) | Fact::Is(..))));
    let changed = out != *all;
    *all = out;
    changed
}

impl Typed {
    /// The registers that keys of elements are computed in.
    pub(super) fn find_sums(&mut self) {
        let mut keys: BTreeSet<u32> = self.elements.values().map(|&(_, key)| key).collect();
        loop {
            let size = keys.len();
            for act in self.acts.values().flatten() {
                match act {
                    Act::Copy(to, from) | Act::Step(to, from, _) if keys.contains(to) => { keys.insert(*from); }
                    Act::Arith(_, to, x, y) if keys.contains(to) => {
                        keys.insert(*x);
                        if let Rhs::Reg(y) = y { keys.insert(*y); }
                    }
                    _ => {}
                }
            }
            if keys.len() == size { break; }
        }
        self.sums = Sums::new(keys).into();
    }

    /// What the instruction reads, when it reads a field, an element or a variable with one way only.
    pub(super) fn reading(&self, f: &ir::Function, pc: usize, before: &Regs, facts: &Facts) -> Reading {
        if !self.reads_straight(pc, before) { return None; }
        let number = self.expected.contains(&pc);
        // A single consuming test can borrow a flag. Never retain that flag
        // as a reusable element for a later read of the same position.
        if !number && self.policy.packed && matches!(f.code[pc].op, ir::Op::GetIndex { dst, .. } if self.branch_only(f, pc, dst as u32)) {
            return None;
        }
        let (on, name) = match (&f.code[pc].op, self.fields.get(&pc), self.elements.get(&pc)) {
            (ir::Op::GetField { name, .. }, Some(&(on, None)), _) => (Some(on), Name::Field(name.clone())),
            (ir::Op::GetIndex { .. }, _, Some(&(on, key))) => (Some(on), Name::Element(self.sums.borrow_mut().of(facts, key)?)),
            (ir::Op::GetCell { cell, .. }, ..) => (Some(*cell as u32), Name::Contents),
            // A number takes no more than a load from there.
            _ if number => return None,
            (ir::Op::CaptureOf { closure, index, .. }, ..) => (Some(*closure as u32), Name::Capture(*index as u32)),
            (ir::Op::GetCapture { index, .. }, ..) => (None, Name::Capture(*index as u32)),
            (ir::Op::GetCapturedCell { index, .. }, ..) => (None, Name::Variable(*index as u32)),
            (ir::Op::GetStatic { index, .. }, ..) => (None, Name::Variable((*index | ir::STATIC) as u32)),
            (ir::Op::GetGlobal { name, .. }, ..) => (None, Name::Global(name.clone())),
            _ => return None,
        };
        let base = on.map_or(Base::Function, |on| {
            let held = facts.iter().find_map(|fact| match fact { Fact::Holds(r, id) if *r == on => Some(*id), _ => None });
            held.filter(|&id| self.depth(id) < DEEPEST).map_or(Base::Register(on), Base::Word)
        });
        let number = number && matches!(name, Name::Element(_));
        let mut paths = self.paths.borrow_mut();
        let id = match paths.iter().position(|p| p.base == base && p.name == name && p.number == number) {
            Some(id) => id as u32,
            None if paths.len() < MOST => {
                paths.push(Path { base, name, number });
                paths.len() as u32 - 1
            }
            None => return None,
        };
        Some((id, [Fact::Word(id), Fact::Maybe(id)].into_iter().find(|fact| facts.contains(fact))))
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
        facts.retain(|fact| match fact { Fact::Word(id) | Fact::Maybe(id) | Fact::Holds(_, id) => !out[*id as usize], Fact::Is(..) => true });
    }

    /// The known elements, and all that is known by way of elements.
    pub(super) fn elements_in(&self, facts: &Facts) -> [Vec<u32>; 2] {
        let paths = self.paths.borrow();
        let element = |id: u32| matches!(paths[id as usize].name, Name::Element(_));
        let through = |mut id: u32| loop {
            if element(id) { return true; }
            let Base::Word(before) = paths[id as usize].base else { return false };
            id = before;
        };
        [words(facts).filter(|&id| element(id)).collect(), words(facts).filter(|&id| through(id)).collect()]
    }

    /// Whether the operation can put something else at a position of a list or an array.
    pub(super) fn moves_elements(&self, act: &Act, pc: usize) -> bool {
        matches!(act, Act::Index { store: true, .. }) || self.tries.get(&pc) == Some(&true)
    }

    /// The paths among `facts` that go on from `id`.
    pub(super) fn beyond(&self, facts: &Facts, id: u32) -> Vec<u32> {
        let paths = self.paths.borrow();
        words(facts).filter(|&other| {
            let mut at = other;
            while let Base::Word(before) = paths[at as usize].base { if before == id { return true; } at = before; }
            false
        }).collect()
    }

    /// Forget the words that start at a register that is not `live` any more, which no read can ask for. A pair of
    /// reads can be done at once, and then the register between them was never written.
    pub(super) fn keep_paths(&self, facts: &mut Facts, live: &BTreeSet<u32>) {
        let paths = self.paths.borrow();
        facts.retain(|fact| !matches!(fact, Fact::Word(id) | Fact::Maybe(id) if matches!(paths[*id as usize].base, Base::Register(r) if !live.contains(&r))));
        facts.retain(|fact| !matches!(fact, Fact::Is(r, _) if !live.contains(r)));
    }

    /// What the operation, which reads `reading`, leaves of what is known, when `plan` is what it does to loans.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn follow_paths(&self, f: &ir::Function, plan: Plan, act: &Act, pc: usize, before: &Regs, native: bool, reading: Reading, facts: &mut Facts) {
        let Some(u) = uses(act, before, false) else {
            facts.clear();
            return;
        };
        if plan == Plan::End { facts.retain(|fact| matches!(fact, Fact::Is(..))); }
        let late = matches!(plan, Plan::Late | Plan::LendLate(_));
        if late { doubt(facts); }
        let made = if native { self.sums.borrow_mut().made(facts, act) } else { None };
        let copied = match act {
            Act::Copy(to, from) => facts.iter().find_map(|fact| match fact { Fact::Holds(r, id) if r == from => Some(Fact::Holds(*to, *id)), _ => None }),
            _ => None,
        };
        if !facts.is_empty() && !u.writes.is_empty() {
            let sums = self.sums.borrow();
            let goes = |sum: u32| u.writes.iter().any(|r| sums.all[sum as usize].1.contains(r));
            facts.retain(|fact| !matches!(fact, Fact::Holds(r, _) if u.writes.contains(r)) && !matches!(fact, Fact::Is(r, sum) if u.writes.contains(r) || goes(*sum)));
            self.forget(facts, |_, path| matches!(path.base, Base::Register(r) if u.writes.contains(&r)) || matches!(path.name, Name::Element(sum) if goes(sum)));
        }
        facts.extend(made);
        if plan == Plan::End { return; }
        facts.extend(copied);
        if let ir::Op::SetField { name, .. } = &f.code[pc].op {
            // A number names the same place as a field and as an element.
            let number = matches!(name, Const::Text(s) if s.first().is_none_or(|c| !c.is_ascii_alphabetic()));
            self.forget(facts, |_, path| match &path.name { Name::Field(n) => n == name, Name::Element(_) => number, _ => false });
        }
        if self.moves_elements(act, pc) {
            self.forget(facts, |_, path| path.number && matches!(path.name, Name::Element(_)));
            for id in self.elements_in(facts)[1].iter().copied() { if facts.remove(&Fact::Word(id)) { facts.insert(Fact::Maybe(id)); } }
        }
        let Some((id, known)) = reading else { return };
        // A register it started from has something else now.
        let gone = match self.paths.borrow()[id as usize] {
            Path { base: Base::Register(r), .. } if u.writes.contains(&r) => true,
            Path { name: Name::Element(sum), .. } => u.writes.iter().any(|r| self.sums.borrow().all[sum as usize].1.contains(r)),
            _ => false,
        };
        if gone { return; }
        match known {
            None => self.forget(facts, |other, _| other == id as usize),
            Some(Fact::Maybe(_)) => {
                // On the ways that read it anew, it can be something else than what registers have from before.
                for on in self.beyond(facts, id) { if facts.remove(&Fact::Word(on)) { facts.insert(Fact::Maybe(on)); } }
                facts.retain(|fact| !matches!(fact, Fact::Maybe(at) | Fact::Holds(_, at) if *at == id));
            }
            Some(_) => {}
        }
        // What is released after the read can change it.
        facts.insert(if late { Fact::Maybe(id) } else { Fact::Word(id) });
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

    /// The word of a path that is known on some ways, on which control goes on at the block, with the word as what it
    /// takes. On the others it continues here, where those `beyond` are not known either.
    pub(super) fn maybe_word(&mut self, id: u32, beyond: &[u32], number: bool, bail: Block) -> Result<Block, String> {
        let [found, miss, done] = std::array::from_fn(|_| self.b.create_block());
        let mut n = self.numbers(bail)?;
        let (head, bits) = (n.get(WORDS | id * 2, Type::I64), n.get(WORDS | id * 2 | 1, Type::I64));
        let tag = self.b.convert(ConvOp::Wrap, Type::I32, head);
        let (at, cond) = if number { (self.int(abi::NUM), IntCC::Eq) } else { (self.int(UNKNOWN as u32), IntCC::Ne) };
        let known = self.b.icmp(cond, tag, at);
        self.b.brif(known, found, &[], miss, &[]);
        self.b.switch_to_block(found);
        if number {
            self.b.append_block_param(done, Type::F64);
            let v = self.b.convert(ConvOp::Bitcast, Type::F64, bits);
            self.b.jump(done, &[v]);
        } else {
            for _ in 0..2 { self.b.append_block_param(done, Type::I64); }
            self.b.jump(done, &[head, bits]);
        }
        self.b.switch_to_block(miss);
        self.set_unknown(beyond.iter().copied())?;
        Ok(done)
    }

    /// Go on at `done`, which [`Self::maybe_word`] gave, with the word that was read here. Answers with what it has there.
    pub(super) fn found_word(&mut self, done: Block, word: (Value, Value), number: bool) -> (Value, Value) {
        if number { self.b.jump(done, &[word.0]); } else { self.b.jump(done, &[word.0, word.1]); }
        self.b.switch_to_block(done);
        let params = self.b.block_params(done);
        (params[0], params[usize::from(!number)])
    }

    /// Nothing is known of the words of these paths on the way that is taken here.
    pub(super) fn set_unknown(&mut self, ids: impl IntoIterator<Item = u32>) -> Result<(), String> {
        let bail = self.b.current_block().ok_or("no current block")?;
        for id in ids {
            let none = self.b.iconst(Type::I64, UNKNOWN);
            let mut n = self.numbers(bail)?;
            n.set(WORDS | id * 2, none, Type::I64);
            n.set(WORDS | id * 2 | 1, none, Type::I64);
        }
        Ok(())
    }

    /// Elements changed here: those of any list with `all`, or else only what is no reference, which is all that an array
    /// of numbers has, and all that there is where a list ends.
    pub(super) fn forget_elements(&mut self, all: bool) -> Result<(), String> {
        let [own, through] = self.overlay()?.elements.clone();
        if all { return self.set_unknown(through); }
        let bail = self.b.current_block().ok_or("no current block")?;
        for id in own {
            let head = self.numbers(bail)?.get(WORDS | id * 2, Type::I64);
            let (tag, reference) = (self.b.convert(ConvOp::Wrap, Type::I32, head), self.int(abi::REF));
            let (stays, none) = (self.b.icmp(IntCC::Uge, tag, reference), self.b.iconst(Type::I64, UNKNOWN));
            let head = self.b.select(stays, head, none);
            self.numbers(bail)?.set(WORDS | id * 2, head, Type::I64);
        }
        Ok(())
    }

    /// Something ran here that can have changed any field.
    pub(in super::super) fn forget_words(&mut self) -> Result<(), String> {
        let Some(o) = &self.overlay else { return Ok(()) };
        o.accessors.clear(&mut self.b);
        let all: Vec<u32> = words(&o.facts).collect();
        self.set_unknown(all)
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

    /// What the reads, by instruction, find of what an earlier one read.
    fn found(code: impl FnOnce(&mut Builder)) -> Vec<(usize, Fact)> {
        let (t, start, m) = typed(code);
        let f = &m.functions[0];
        (0..f.code.len()).filter_map(|pc| {
            let node = (start, pc);
            Some((pc, t.reading(f, pc, t.states.get(&node)?, &t.facts[&node])?.1?))
        }).collect()
    }

    /// Those that find it on every way, and those that do on some.
    fn known(code: impl FnOnce(&mut Builder)) -> Vec<usize> {
        found(code).into_iter().filter(|(_, fact)| matches!(fact, Fact::Word(_))).map(|(pc, _)| pc).collect()
    }
    fn maybe(code: impl FnOnce(&mut Builder)) -> Vec<usize> {
        found(code).into_iter().filter(|(_, fact)| matches!(fact, Fact::Maybe(_))).map(|(pc, _)| pc).collect()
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
        }), [0usize; 0], "a store that nothing before it used leaves for what adds a field");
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
        }), [0usize; 0]);
    }

    #[test]
    fn a_call_ends_what_is_known() {
        assert_eq!(known(|b| {
            let r = b.regs(3);
            read(b, r, 0, "a");
            b.call(r + 1, 1, [r]);
            read(b, r + 2, 0, "a");
            b.ret([r + 2]);
        }), [0usize; 0]);
    }

    #[test]
    fn a_word_that_one_way_knows_tells_itself_whether_it_is_known() {
        let code = |b: &mut Builder| {
            let r = b.regs(2);
            let end = b.label();
            b.branch(1, true, end);
            read(b, r, 0, "a");
            b.bind(end);
            read(b, r + 1, 0, "a");
            read(b, r + 1, 0, "a");
            b.ret([r + 1]);
        };
        assert_eq!((maybe(code), known(code)), (vec![2], vec![3]));
        // What the last turn read is there in the next one, until something writes it.
        let turns = |stores: bool| move |b: &mut Builder| {
            let (r, i) = (b.regs(3), b.reg());
            b.constant(i, Const::Num(0.0));
            let end = b.label();
            let head = b.here();
            b.emit(ir::Op::BranchCompare { op: ir::Compare::Lt, lhs: i, rhs: 1, when: false, to: end });
            read(b, r, 0, "a");
            read(b, r + 1, r, "x");
            read(b, r + 2, r, "y");
            b.binary(r + 1, ir::Arith::Sub, r + 1, r + 2);
            if stores { store(b, 0, "y", r + 1); }
            b.emit(ir::Op::Increment { dst: i, src: i, by: 1 });
            b.jump(head);
            b.bind(end);
            b.ret([r + 1]);
        };
        assert_eq!(maybe(turns(false)), [2, 3, 4]);
        assert_eq!(maybe(turns(true)), [2, 3]);
    }

    #[test]
    fn an_element_is_a_place_by_what_its_key_was_computed_from() {
        let element = |b: &mut Builder, dst: usize, on: usize, key: usize| b.emit(ir::Op::GetIndex { dst, on, key });
        // `on[y * 40 + x].a` twice, with `x` in other registers.
        let twice = |between: fn(&mut Builder, usize)| move |b: &mut Builder| {
            let (r, x, y) = (b.regs(6), b.reg(), b.reg());
            b.constant(x, Const::Num(3.0));
            b.constant(y, Const::Num(4.0));
            b.binary(r, ir::Arith::Mul, y, ir::Operand::Const(Const::Num(40.0)));
            b.binary(r, ir::Arith::Add, r, x);
            element(b, r + 1, 0, r);
            read(b, r + 2, r + 1, "a");
            between(b, x);
            b.copy(r + 5, x);
            b.binary(r + 3, ir::Arith::Mul, y, ir::Operand::Const(Const::Num(40.0)));
            b.binary(r + 3, ir::Arith::Add, r + 3, r + 5);
            element(b, r + 4, 0, r + 3);
            read(b, r + 5, r + 4, "a");
            b.ret([r + 2, r + 5]);
        };
        assert_eq!(known(twice(|_, _| {})), [9, 10]);
        assert_eq!(found(twice(|b, x| b.emit(ir::Op::Increment { dst: x, src: x, by: 1 }))), []);
        // A number goes into a list, which can be this one, or into an array of numbers.
        let stores = |b: &mut Builder, x: usize| b.emit(ir::Op::SetIndex { on: 1, key: x, src: x });
        assert_eq!((known(twice(stores)), maybe(twice(stores))), (vec![], vec![10, 11]));
    }

    #[test]
    fn a_capture_starts_paths_until_something_is_written_to_a_variable() {
        let twice = |stores: bool| move |b: &mut Builder| {
            b.function().captures = 2;
            let r = b.regs(4);
            b.emit(ir::Op::GetCapture { dst: r, index: 0 });
            read(b, r + 1, r, "a");
            if stores { b.emit(ir::Op::SetCapturedCell { index: 1, src: 0 }); }
            b.emit(ir::Op::GetCapture { dst: r + 2, index: 0 });
            read(b, r + 3, r + 2, "a");
            b.ret([r + 1, r + 3]);
        };
        assert_eq!(known(twice(false)), [2, 3]);
        assert_eq!(found(twice(true)), []);
    }

    #[test]
    fn a_variable_has_the_same_until_something_is_written_to_one() {
        let twice = |store: Option<fn(usize) -> ir::Op>| move |b: &mut Builder| {
            let r = b.regs(4);
            b.emit(ir::Op::NewCell { dst: r, src: 0 });
            b.emit(ir::Op::GetCell { dst: r + 1, cell: r, unset: false });
            b.emit(store.map_or(ir::Op::GetCell { dst: r + 2, cell: r, unset: false }, |store| store(r)));
            b.emit(ir::Op::GetCell { dst: r + 3, cell: r, unset: false });
            b.ret([r + 1, r + 3]);
        };
        assert_eq!(known(twice(None)), [2, 3]);
        assert_eq!(found(twice(Some(|cell| ir::Op::SetCell { cell, src: 0 }))), []);
        assert_eq!(found(twice(Some(|cell| ir::Op::NewCell { dst: cell, src: 0 }))), []);
    }
}
