//! Values that are only taken apart: the pair of a step goes straight to the registers of the `Unpack`
//! behind it, and the first elements of an ordinary list are read in place.
use super::*;

/// Instructions looked at between a step and what takes its value apart.
const MOST_BETWEEN: usize = 24;
/// Elements read in place. More are left to the service.
const MOST_ITEMS: usize = 4;

/// The instruction that takes the value of the step at `pc` apart, when nothing else can see that value
/// and control only gets there from the step.
fn taken_apart(f: &ir::Function, m: &ir::Module, ends: &ir::live::Ends, entered: &BTreeSet<usize>, pc: usize) -> Option<usize> {
    let Op::Next { dst, iterator, has } = f.code.get(pc)?.op else { return None };
    if dst == has || dst == iterator || has == iterator { return None; }
    let Op::Branch { test, when: false, to } = f.code.get(pc + 1)?.op else { return None };
    if test != has || entered.contains(&(pc + 1)) || !ends.free_at(to, dst) { return None; }
    let rules = m.rules_at(f, pc);
    // The pair would be a list whose own iteration gives keys too.
    if rules.has(Rules::ITERATES_PAIRS) { return None; }
    for (at, inst) in f.code.iter().enumerate().skip(pc + 2).take(MOST_BETWEEN) {
        if entered.contains(&at) { return None; }
        match &inst.op {
            Op::Unpack { count, src, how, .. } if *src == dst => {
                let fits = match how {
                    Spread::Pad => *count > 0,
                    Spread::Exact => *count == 2,
                    Spread::Rest(_) => false,
                };
                return (fits && ends.ends(at, dst) && m.rules_at(f, at) == rules).then_some(at);
            }
            Op::Nop | Op::Reached | Op::Line { .. } | Op::Enter { .. } | Op::Const { .. } | Op::Copy { .. } | Op::NewCell { .. } => {}
            _ => return None,
        }
        let mut seen = false;
        inst.op.visit(&mut |r, _| seen |= r == dst);
        if seen { return None; }
    }
    None
}

/// The steps of the private `iterators` whose value is only taken apart: by the step, the register of
/// the iterator and the instruction that does.
pub(super) fn splits(
    f: &ir::Function, m: &ir::Module, ends: &ir::live::Ends, iterators: &BTreeSet<u32>,
) -> BTreeMap<usize, (u32, usize)> {
    let mut found = BTreeMap::new();
    if iterators.is_empty() { return found; }
    let mut entered: BTreeSet<usize> = f.frame_handler.iter().map(|h| h.at).collect();
    for i in &f.code {
        entered.extend(i.op.target());
        if let Op::Enter { handler, .. } = i.op { entered.insert(handler); }
    }
    for (pc, i) in f.code.iter().enumerate() {
        let Op::Next { iterator, .. } = i.op else { continue };
        if !iterators.contains(&(iterator as u32)) { continue; }
        if let Some(at) = taken_apart(f, m, ends, &entered, pc) { found.insert(pc, (iterator as u32, at)); }
    }
    found
}

impl Lower<'_, '_, '_> {
    pub(super) fn unpack(&mut self, first: u32, count: usize, src: u32, how: &Spread) -> Result<(), String> {
        let Some(&parts) = self.pairs.get(&self.pc) else { return self.unpack_items(first, count, src, how) };
        // The step left a hole for a pair that it did not build.
        let split = self.has_tag(src, abi::HOLE);
        let (inline, whole) = (self.b.create_block(), self.b.create_block());
        self.b.brif(split, inline, &[], whole, &[]);
        self.b.switch_to_block(inline);
        for i in 0..count as u32 {
            if i < abi::PAIR_WORDS { self.take_part(first + i, parts + i)?; }
            else { self.load(first + i, &Const::Nil)?; }
        }
        if (count as u32) < abi::PAIR_WORDS { self.clear_words(parts + count as u32, parts + abi::PAIR_WORDS)?; }
        self.or(whole, |l| l.unpack_items(first, count, src, how))
    }

    /// Move a scratch word to a register.
    fn take_part(&mut self, dst: u32, part: u32) -> Result<(), String> {
        self.replace(dst)?;
        copy_word(&mut self.b, self.base, (part * abi::WORD_BYTES) as i32, self.base, (dst * abi::WORD_BYTES) as i32);
        let zero = self.b.iconst(Type::I64, 0);
        self.put_word(part, zero, zero);
        Ok(())
    }

    fn unpack_items(&mut self, first: u32, count: usize, src: u32, how: &Spread) -> Result<(), String> {
        let code = match how { Spread::Pad => 0, Spread::Exact => 1, Spread::Rest(n) => 2 + *n as u32 };
        let ask = |l: &mut Self| l.call(Service::Unpack, first, src, count as u32, code);
        let written = first..first + count as u32;
        if self.cold() || !matches!(how, Spread::Pad) || !(1..=MOST_ITEMS).contains(&count) || written.contains(&src)
            || self.rules.has(Rules::ITERATES_PAIRS) { return ask(self); }
        let slow = self.b.create_block();
        let view = self.view(src, slow);
        self.even(view, true, slow);
        let bare = bare_items(&mut self.b, view);
        self.check(bare, slow);
        // The source keeps its register, so a miss can start again.
        for (i, dst) in written.enumerate() {
            let index = self.b.iconst(Type::I64, i as i64);
            let slot = self.word_element(view, index, false, slow);
            self.read_slot(dst, slot, None, Some(slow))?;
        }
        self.or(slow, ask)
    }

    /// How many arguments the running call gave after the parameters.
    pub(super) fn rest_count(&mut self, dst: u32) -> Result<(), String> {
        use std::mem::offset_of;
        let function = self.running_at();
        let offset = offset_of!(abi::Frame, varargs) as i32 - offset_of!(abi::Frame, function) as i32;
        let n = self.b.load(MemKind::I64U32, function, offset);
        if self.rules.has(Rules::DOUBLE_NUMBERS) {
            let n = self.b.convert(ConvOp::FromSint, Type::F64, n);
            self.store(dst, abi::NUM, MemKind::F64, n)
        } else {
            self.store(dst, abi::INT, MemKind::I64, n)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A loop over register 0 with `between` before its value is taken apart, and `after` behind that.
    fn found(rules: Rules, how: Spread, between: impl FnOnce(&mut ir::Builder, Reg), after: impl FnOnce(&mut ir::Builder, Reg)) -> bool {
        let mut b = ir::Builder::new("loop", 1);
        let (it, value, has, parts) = (b.reg(), b.reg(), b.reg(), b.regs(2));
        let end = b.label();
        b.emit(Op::Iterate { dst: it, src: 0, over: ir::Over::Default });
        let head = b.here();
        b.emit(Op::Next { dst: value, iterator: it, has });
        b.branch(has, false, end);
        between(&mut b, value);
        b.emit(Op::Unpack { first: parts, count: 2, src: value, how });
        after(&mut b, value);
        b.jump(head);
        b.bind(end);
        b.ret([0]);
        let m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], rules, ..Default::default() };
        let f = &m.functions[0];
        let all = splits(f, &m, &ir::live::Ends::of(f), &BTreeSet::from([it as u32]));
        assert!(all.values().all(|&(r, at)| r == it as u32 && matches!(f.code[at].op, Op::Unpack { .. })));
        assert!(splits(f, &m, &ir::live::Ends::of(f), &BTreeSet::new()).is_empty());
        !all.is_empty()
    }

    #[test]
    fn only_a_value_nothing_else_sees_is_taken_apart_early() {
        let none = |_: &mut ir::Builder, _: Reg| {};
        let rules = Rules::default();
        assert!(found(rules, Spread::Pad, none, none));
        assert!(found(rules, Spread::Exact, none, none));
        assert!(!found(rules, Spread::Rest(1), none, none));
        assert!(!found(Rules::ITERATES_PAIRS, Spread::Pad, none, none));
        assert!(found(rules, Spread::Pad, |b, _| { let r = b.reg(); b.constant(r, Const::Hole); }, none));
        // Read before, read after, code of the program between, and another way in.
        assert!(!found(rules, Spread::Pad, |b, v| { let r = b.reg(); b.copy(r, v); }, none));
        assert!(!found(rules, Spread::Pad, none, |b, v| { b.set_global("kept", v); }));
        assert!(!found(rules, Spread::Pad, |b, _| { let r = b.reg(); b.get_global(r, "other"); }, none));
        assert!(!found(rules, Spread::Pad, |b, _| {
            let (r, on) = (b.reg(), b.label());
            b.constant(r, Const::Nil);
            b.branch(0, false, on);
            b.bind(on);
        }, none));
    }
}
