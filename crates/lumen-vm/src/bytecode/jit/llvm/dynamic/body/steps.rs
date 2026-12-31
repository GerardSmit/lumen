//! Values that are only taken apart: the pair of a step goes straight to the registers of the `Unpack`
//! behind it, and the first elements of an ordinary list are read in place.
use super::*;

/// Bound the generated retain and release paths. Longer plain runs
/// need only the guards and the word moves.
const MOST_OWNERS: usize = 4;
const MOST_ITEMS: usize = 8;

/// Read a short prefix of a standard iterator. All guards precede
/// ownership changes, and all reads precede any register replacement.
fn positional(b: &mut FunctionBuilder<'_>, object: Value, count: usize, exact: bool, slow: Block) -> Vec<(Value, Value)> {
    borrowed::listed(b, object, slow);
    let own = borrowed::own_items(b, object);
    let wanted = b.iconst(Type::I64, count as i64);
    let fits = b.icmp(if exact { IntCC::Eq } else { IntCC::Uge }, own.count, wanted);
    b.guard(fits, slow);
    let data = own.data;
    let place = |i: usize| i as i32 * abi::WORD_BYTES as i32;
    let tags: Vec<Value> = (0..count).map(|i| b.load(MemKind::I32, data, place(i) + abi::TAG_OFFSET as i32)).collect();
    let hole = b.iconst(Type::I32, i64::from(abi::HOLE));
    let present: Vec<Value> = tags.iter().map(|&tag| b.icmp(IntCC::Ne, tag, hole)).collect();
    let present = emit::all(b, &present);
    b.guard(present, slow);
    let values: Vec<_> = (0..count).map(|i| {
        let head = b.load(MemKind::I64, data, place(i) + abi::TAG_OFFSET as i32);
        let bits = b.load(MemKind::I64, data, place(i) + abi::BITS_OFFSET as i32);
        (head, bits)
    }).collect();
    if count == 1 {
        direct::retain(b, tags[0], values[0].1);
        return values;
    }
    // As in words::any_counted, immediate tags together still lie below REF.
    let group = tags[1..].iter().fold(tags[0], |a, &t| b.binary(Bin::Bor, a, t));
    let reference = b.iconst(Type::I32, i64::from(abi::REF));
    let plain = b.icmp(IntCC::Ult, group, reference);
    if count > MOST_OWNERS {
        b.guard(plain, slow);
    } else {
        let (done, owners) = (b.create_block(), b.create_block());
        b.brif(plain, done, &[], owners, &[]);
        b.switch_to_block(owners);
        for (&tag, &(_, bits)) in tags.iter().zip(&values) { direct::retain(b, tag, bits); }
        b.jump(done, &[]);
        b.switch_to_block(done);
    }
    values
}

/// The steps of the private `iterators` whose value is only taken apart: by the step, the register of
/// the iterator and the instruction that does.
pub(super) fn splits(
    f: &ir::Function, m: &ir::Module, ends: &ir::live::Ends, iterators: &BTreeSet<u32>,
) -> BTreeMap<usize, (u32, usize)> {
    let mut found = BTreeMap::new();
    if iterators.is_empty() { return found; }
    let entered = ir::live::entered(f);
    for (pc, i) in f.code.iter().enumerate() {
        let Op::Next { iterator, .. } = i.op else { continue };
        if !iterators.contains(&(iterator as u32)) { continue; }
        if let Some(at) = ir::splice::taken_apart(f, m, ends, &entered, pc) { found.insert(pc, (iterator as u32, at)); }
    }
    found
}

/// A private loop can take the fields of a snapshot straight into the two
/// destinations. No program code may run between making it and Iterate.
pub(super) fn entry_snapshot(
    f: &ir::Function, m: &ir::Module, pc: usize, ends: &ir::live::Ends,
    iterators: &BTreeMap<usize, u32>, splits: &BTreeSet<usize>,
) -> bool {
    let Op::Library { dst, id: Intrinsic::ObjectEntries, .. } = f.code[pc].op else { return false };
    let rules = m.rules_at(f, pc);
    if !rules.has(Rules::ITERATOR_RECORDS) || rules.has(Rules::ITERATES_PAIRS) { return false; }
    let private = |r: Reg| r >= f.params && unnamed_range(f, r as u32, r as u32 + 1);
    if !private(dst) { return false; }
    let mut temp = dst;
    for (at, i) in f.code.iter().enumerate().skip(pc + 1) {
        match i.op {
            Op::Nop | Op::Reached => {}
            Op::Release { src } if src != temp => {}
            Op::Copy { dst, src } if src == temp && private(dst) && ends.ends(at, src) => temp = dst,
            Op::Iterate { dst, src, over: ir::Over::Default } if src == temp => {
                if (dst != src && !ends.ends(at, src)) || iterators.get(&at) != Some(&(dst as u32))
                    || m.rules_at(f, at) != rules { return false; }
                return splits.range(at + 1..).next().is_some_and(|&step| {
                    matches!(f.code[step].op, Op::Next { iterator, .. } if iterator == dst) && m.rules_at(f, step) == rules
                });
            }
            _ => return false,
        }
    }
    false
}

/// A way from a step to a node behind others, and the ways it passes by, each from an instruction to a node.
pub(super) struct Jump {
    pub to: Node,
    pub over: Vec<(usize, Node)>,
    /// The register that holds the value from the start.
    pub own: Option<u32>,
}

/// Where control goes on behind a step whose flag only the branch behind it reads.
#[derive(Clone)]
pub(super) struct Fused {
    /// With a value, and without one.
    then: Node,
    end: Node,
    /// Something reads the flag later, and the nil of the end.
    flagged: bool,
    emptied: bool,
    /// The register the value goes to next, which can get it at once, and where control is then.
    own: Option<(u32, Node)>,
    /// The ways that a step with a value passes by, each from an instruction to a node.
    passed: Vec<(usize, Node)>,
}

impl Fused {
    pub(super) fn nodes(&self) -> impl Iterator<Item = Node> {
        [Some(self.then), Some(self.end), self.own.map(|o| o.1)].into_iter().flatten()
    }

    /// Each node that a step goes to at once, with the ways between that it passes by. Those of the value itself end
    /// with the way behind the copy, before which its register holds the value already.
    pub(super) fn jumps(&self) -> Vec<Jump> {
        let [first, second] = [self.passed[0], self.passed[1]];
        let mut jumps = vec![
            Jump { to: self.then, over: self.passed[..2].to_vec(), own: None },
            Jump { to: self.end, over: vec![first, (second.0, self.end)], own: None },
        ];
        jumps.extend(self.own.map(|(r, to)| Jump { to, over: self.passed.clone(), own: Some(r) }));
        jumps
    }
}

/// What follows the steps of the private iterators, which `ranges` has.
pub(super) fn fused(f: &ir::Function, flow: &Flow, ends: &ir::live::Ends, ranges: &BTreeMap<u32, u32>) -> BTreeMap<Node, Fused> {
    let mut found = BTreeMap::new();
    if ranges.is_empty() { return found; }
    let outs: BTreeMap<Node, usize> = flow.nodes.iter().copied().collect();
    for &(node @ (_, pc), out) in &flow.nodes {
        let Op::Next { dst, iterator, has } = f.code[pc].op else { continue };
        if !ranges.contains_key(&(iterator as u32)) || dst == has || dst == iterator || has == iterator { continue; }
        let Some(&Op::Branch { test, when: false, to }) = f.code.get(pc + 1).map(|i| &i.op) else { continue };
        if test != has || pc + 2 >= f.code.len() { continue; }
        let then = flow.node(out, pc + 2);
        let mut passed = vec![(pc, flow.node(out, pc + 1)), (pc + 1, then)];
        let mut own = None;
        let mut at = then;
        while let Some(&next) = outs.get(&at) {
            match f.code[at.1].op {
                Op::Nop | Op::Enter { .. } => {}
                Op::Copy { dst: to, src } if src == dst && ![dst, has, iterator].contains(&to) && ends.ends(at.1, dst) => {
                    own = Some((to as u32, flow.node(next, at.1 + 1))).filter(|_| at.1 + 1 < f.code.len());
                    break;
                }
                _ => break,
            }
            if at.1 + 1 >= f.code.len() { break; }
            let from = at.1;
            at = flow.node(next, from + 1);
            passed.push((from, at));
        }
        if let Some((_, to)) = own { passed.push((at.1, to)); }
        found.insert(node, Fused {
            then, end: flow.node(out, to), own, passed,
            flagged: !(ends.free_at(pc + 2, has) && ends.free_at(to, has)), emptied: !ends.free_at(to, dst),
        });
    }
    found
}

impl Lower<'_, '_, '_> {
    /// Leave the step for `to`. A typed body no longer knows what it kept of the register `written`.
    fn step_to(&mut self, to: Node, written: Option<u32>) -> Result<(), String> {
        let block = if let Some(o) = self.overlay.as_mut().filter(|_| written.is_some()) {
            o.edge_after(&mut self.b, to, written)
        } else {
            self.reach(to.0, to.1)?
        };
        self.b.jump(block, &[]);
        self.known.clear();
        Ok(())
    }

    /// The iterator owns a list or tuple directly when Iterate resolved an
    /// ordinary value cursor. Reload its shape, bounds and data each time.
    /// A hole, changed view or exhaustion continues at the same position.
    pub(super) fn next_of_items(&mut self, dst: u32, it: u32, has: u32, at: u32) -> Result<(), String> {
        let split = self.splits.contains(&self.pc);
        let service = if split { Service::NextPair } else { Service::Next };
        let ask = |l: &mut Self| l.call(service, dst, it, has, at + 1);
        if self.cold() || dst == has || dst == it || has == it { return ask(self); }
        let fused = self.fused.get(&(self.state, self.pc)).cloned();
        let [slow, past, done, other] = std::array::from_fn(|_| self.b.create_block());
        let closing = self.b.create_block();
        if !split && self.over_text(it) { self.next_character(fused.as_ref(), [dst, it, has, at], closing, done)?; }
        let object = item_object(&mut self.b, self.base, it, other);
        // A cursor counts physical positions even in a one-based language.
        let index = self.bits(MemKind::I64, at);
        let own = fused.as_ref().and_then(|f| f.own);
        let into = own.map_or(dst, |o| o.0);
        self.with_items(into, object, index, slow, |l, items| {
            let slot = items.at(&mut l.b, index, past);
            l.read_slot(into, slot, None, Some(slow))
        })?;
        if own.is_some() { self.pass_by(dst)?; }
        self.advance(at, index);
        self.stepped(fused.as_ref(), has, own.map(|o| o.0), done)?;

        self.b.switch_to_block(past);
        // A list tells its count. A disabled, empty or saturated view is ambiguous. Only a
        // confirmed end can close the cursor without visiting Next.
        let table = self.b.create_block();
        borrowed::listed(&mut self.b, object, table);
        self.b.jump(closing, &[]);
        self.b.switch_to_block(table);
        let view = borrowed::even_view(&mut self.b, object, slow);
        let ended = exhausted_items(&mut self.b, view, index);
        self.check(ended, slow);
        self.b.jump(closing, &[]);
        self.b.switch_to_block(closing);
        self.known.clear();
        match &fused {
            Some(f) => {
                let zero = self.b.iconst(Type::I64, 0);
                self.store(it, abi::NIL, MemKind::I64, zero)?;
                self.mark_items(it);
                if f.emptied { self.store(dst, abi::NIL, MemKind::I64, zero)?; }
                if f.flagged { self.store(has, abi::BOOL, MemKind::I64, zero)?; }
                self.step_to(f.end, None)?;
            }
            None => {
                self.finish_items(dst, it, has)?;
                self.b.jump(done, &[]);
            }
        }
        self.b.switch_to_block(other);
        self.known.clear();
        // The value is taken apart where it is.
        let whole = fused.map(|f| Fused { own: None, ..f });
        if split {
            // Without a pair nobody would see that the program changed how one is taken apart. That can happen in the
            // loop, so this is asked at every step.
            self.check_steps(slow);
            let entries = self.b.create_block();
            self.next_position(dst, it, at, entries)?;
            self.stepped(whole.as_ref(), has, None, done)?;
            self.b.switch_to_block(entries);
            self.known.clear();
        }
        self.next_entry(split, dst, it, at, closing, slow)?;
        self.stepped(whole.as_ref(), has, None, done)?;
        self.b.switch_to_block(slow);
        self.known.clear();
        ask(self)?;
        self.b.jump(done, &[]);
        self.b.switch_to_block(done);
        self.known.clear();
        Ok(())
    }

    /// The copy out of `dst` that is passed by would have left nothing there.
    fn pass_by(&mut self, dst: u32) -> Result<(), String> {
        if self.known_plain(dst) { return Ok(()); }
        self.replace(dst)?;
        let nil = self.b.iconst(Type::I64, 0);
        self.put_word(dst, nil, nil);
        Ok(())
    }

    /// Whether the private iterator in `it` is expected to be one over a text.
    fn over_text(&self, it: u32) -> bool {
        let Some(types) = self.build.types.get(self.unit as usize) else { return false };
        self.iterators.iter().any(|(&pc, &r)| r == it
            && matches!(self.f.code[pc].op, Op::Iterate { src, .. } if types.expected(pc, src) == ir::Type::Text))
    }

    /// A step over the characters of a text in place. Its end goes to `closing`. Control stays here, with nothing
    /// changed, for any other cursor.
    fn next_character(&mut self, fused: Option<&Fused>, [dst, it, has, at]: [u32; 4], closing: Block, done: Block) -> Result<(), String> {
        let own = fused.and_then(|f| f.own);
        let into = own.map_or(dst, |o| o.0);
        let other = self.b.create_block();
        let [iterator, places, to] = [it, at, into].map(|r| borrowed::word(&mut self.b, self.base, r));
        let aux = self.b.load(MemKind::I32, iterator, abi::AUX_OFFSET as i32);
        let marker = self.int(characters::marker(self.rules));
        let marked = self.b.icmp(IntCC::Eq, aux, marker);
        let tag = borrowed::tag(&mut self.b, iterator);
        let text = characters::is_text(&mut self.b, tag);
        let held = self.b.binary(Bin::Band, marked, text);
        self.check(held, other);
        let mode = self.b.iconst(Type::I64, i64::from(self.rules.units()));
        let found = characters::character(&mut self.b, [iterator, places], mode, closing, other);
        if own.is_some() { self.pass_by(dst)?; }
        if !self.known_plain(into) { self.vacate(into)?; }
        characters::store(&mut self.b, found, mode, to, places);
        self.known.remove(&into);
        self.stepped(fused, has, own.map(|o| o.0), done)?;
        self.b.switch_to_block(other);
        self.b.mark_cold();
        self.known.clear();
        Ok(())
    }

    /// The step gave a value: go on behind the branch, or at `done` where the flag is read.
    fn stepped(&mut self, fused: Option<&Fused>, has: u32, written: Option<u32>, done: Block) -> Result<(), String> {
        let yes = self.int(1);
        match fused {
            Some(f) => {
                if f.flagged { self.store_flag(has, yes)?; }
                self.step_to(f.own.map_or(f.then, |o| o.1), written)
            }
            None => {
                self.store_flag(has, yes)?;
                self.b.jump(done, &[]);
                self.known.clear();
                Ok(())
            }
        }
    }

    fn advance(&mut self, at: u32, index: Value) {
        let one = self.b.iconst(Type::I64, 1);
        let next = self.b.binary(Bin::Iadd, index, one);
        self.b.store(MemKind::I64, self.base, next, (at * abi::WORD_BYTES + abi::BITS_OFFSET) as i32);
    }

    /// A step over the entries of a map or set. What it gives, or the parts of a pair when `split`, is stored at
    /// once. The end goes to `closing`, and a change that is an error and an accessor are left to `slow`.
    fn next_entry(&mut self, split: bool, dst: u32, it: u32, at: u32, closing: Block, slow: Block) -> Result<(), String> {
        const KINDS: u32 = 0xff_ffff;
        let [asked, given] = std::array::from_fn(|_| self.b.create_block());
        let word = borrowed::word(&mut self.b, self.base, it);
        let places = borrowed::word(&mut self.b, self.base, at);
        let parts = at + abi::ITERATOR_WORDS;
        let first = borrowed::word(&mut self.b, self.base, if split { parts } else { dst });
        let zero = self.b.iconst(Type::I64, 0);
        let second = if split { borrowed::word(&mut self.b, self.base, parts + 1) } else { zero };
        self.walk_entries([word, places, first, second], closing, asked)?;
        self.b.jump(given, &[]);
        self.b.switch_to_block(asked);
        borrowed::require(&mut self.b, word, abi::REF, slow);
        let aux = self.b.load(MemKind::I32, word, abi::AUX_OFFSET as i32);
        let (mask, marker) = (self.int(KINDS), self.int(abi::FRAME_POSITIONS & KINDS));
        let kind = self.b.binary(Bin::Band, aux, mask);
        let marked = self.b.icmp(IntCC::Eq, kind, marker);
        self.check(marked, slow);
        self.record_rules()?;
        let step = self.build.host(&mut self.b, &mut self.refs, Host::EntryNext)?;
        let ran = self.b.call_fn(step, &[self.ctx, word, places, first, second])[0];
        let none = self.int(0);
        let ran = self.b.icmp(IntCC::Ne, ran, none);
        self.check(ran, slow);
        self.b.jump(given, &[]);
        self.b.switch_to_block(given);
        self.known.clear();
        if split { self.store(dst, abi::HOLE, MemKind::I64, zero)?; }
        Ok(())
    }

    /// A step over the positions of a list that is taken apart: see [`abi::Service::NextPair`].
    fn next_position(&mut self, dst: u32, it: u32, at: u32, slow: Block) -> Result<(), String> {
        let word = borrowed::word(&mut self.b, self.base, it);
        borrowed::require(&mut self.b, word, abi::REF, slow);
        let aux = self.b.load(MemKind::I32, word, abi::AUX_OFFSET as i32);
        let marker = self.int(abi::FRAME_POSITIONS);
        let marked = self.b.icmp(IntCC::Eq, aux, marker);
        self.check(marked, slow);
        let object = self.b.load(MemKind::I64, word, abi::BITS_OFFSET as i32);
        let index = self.bits(MemKind::I64, at);
        let slot = self.word_element(object, index, false, slow);
        let parts = at + abi::ITERATOR_WORDS;
        self.read_slot(parts + 1, slot, None, Some(slow))?;
        let base = self.b.iconst(Type::I64, i64::from(self.rules.index() == aot_abi::ONE_BASED));
        let position = self.b.binary(Bin::Iadd, index, base);
        if self.rules.has(Rules::DOUBLE_NUMBERS) {
            let n = self.b.convert(ConvOp::FromSint, Type::F64, position);
            self.store(parts, abi::NUM, MemKind::F64, n)?;
        } else {
            self.store(parts, abi::INT, MemKind::I64, position)?;
        }
        let zero = self.b.iconst(Type::I64, 0);
        self.store(dst, abi::HOLE, MemKind::I64, zero)?;
        self.advance(at, index);
        Ok(())
    }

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
        let code = match how { Spread::Pad | Spread::Items => 0, Spread::Exact => 1, Spread::Rest(n) => 2 + *n as u32 };
        let ask = |l: &mut Self| l.call(Service::Unpack, first, src, count as u32, code);
        let written = first..first + count as u32;
        if self.cold() || matches!(how, Spread::Rest(_)) || !(1..=MOST_ITEMS).contains(&count)
            || count > MOST_OWNERS && !written.clone().all(|r| self.known_plain(r))
            || self.rules.has(Rules::ITERATES_PAIRS) { return ask(self); }
        let slow = self.b.create_block();
        if !matches!(how, Spread::Items) { self.check_steps(slow); }
        let object = self.object(src, slow);
        // The source itself may be one of the outputs.
        let values = positional(&mut self.b, object, count, matches!(how, Spread::Exact), slow);
        for (dst, (head, bits)) in written.zip(values) {
            self.replace(dst)?;
            self.put_word(dst, head, bits);
        }
        self.or(slow, ask)
    }

    /// The test before a loop over what a library method goes over: see [`Op::RunsNative`].
    pub(super) fn runs_native(&mut self, dst: u32, callee: u32, id: Intrinsic, on: Option<u32>) -> Result<(), String> {
        let methods = &self.build.ir.library.methods;
        let mut kinds = [(abi::ON_LIST, abi::LIST), (abi::ON_MAP, abi::MAP), (abi::ON_SET, abi::SET)].into_iter()
            .filter(|&(on, _)| methods.iter().any(|m| m.0 == on && m.2 == id)).fold(0, |all, (_, kind)| all | 1 << kind);
        // One under no name is the way that the library goes over all of them.
        if kinds == 0 { kinds = 1 << abi::LIST | 1 << abi::MAP | 1 << abi::SET; }
        let imm = kinds * (abi::RUNS_ID + 1) | id as u32;
        let ask = |l: &mut Self| l.call(Service::RunsNative, dst, callee, on.map_or(0, |r| r + 1), imm);
        let listed = on.is_none() || id.calls_receiver() || kinds & 1 << abi::LIST != 0;
        if self.cold() || !listed { return ask(self); }
        let [other, no, done] = std::array::from_fn(|_| self.b.create_block());
        let native = self.has_tag(callee, abi::NATIVE);
        self.check(native, no);
        let bits = self.bits(MemKind::I64, callee);
        let method = if on.is_some() { abi::NATIVE_METHOD } else { 0 };
        let wanted = self.b.iconst(Type::I64, (method | id as u64) as i64);
        let same = self.b.icmp(IntCC::Eq, bits, wanted);
        self.check(same, no);
        if let Some(on) = on.filter(|_| !id.calls_receiver()) {
            // An iterator is stepped through in place, and pairs are taken apart, unless the program changed how.
            if matches!(id, Intrinsic::ListKeys | Intrinsic::ListValues | Intrinsic::ListEntries) { self.check_steps(other); }
            let object = self.object(on, no);
            let shape = self.b.load(MemKind::I64, object, abi::RECORD_SHAPE as i32);
            let plain = borrowed::is_list(&mut self.b, shape);
            self.check(plain, other);
        }
        let yes = self.int(1);
        self.store_flag(dst, yes)?;
        self.b.jump(done, &[]);
        self.b.switch_to_block(no);
        self.known.clear();
        let zero = self.int(0);
        self.store_flag(dst, zero)?;
        self.b.jump(done, &[]);
        // A map or set, or a list with names of its own.
        self.b.switch_to_block(other);
        self.known.clear();
        ask(self)?;
        self.b.jump(done, &[]);
        self.b.switch_to_block(done);
        self.known.clear();
        Ok(())
    }

    /// [`Op::StepsPlainly`]: a list or tuple without names or prototypes of its own, while the program changed nothing about how
    /// the library goes over lists.
    pub(super) fn steps_plainly(&mut self, src: u32) -> Result<Value, String> {
        if self.cold() || self.rules.has(Rules::ITERATES_PAIRS) { return Ok(self.int(0)); }
        let [no, ready] = std::array::from_fn(|_| self.b.create_block());
        let answer = self.b.append_block_param(ready, Type::I32);
        self.check_steps(no);
        let object = self.object(src, no);
        borrowed::listed(&mut self.b, object, no);
        let yes = self.int(1);
        self.b.jump(ready, &[yes]);
        self.b.switch_to_block(no);
        let none = self.int(0);
        self.b.jump(ready, &[none]);
        self.b.switch_to_block(ready);
        Ok(answer)
    }

    /// How many arguments the running call gave after the parameters.
    pub(super) fn rest_count(&mut self, dst: u32) -> Result<(), String> {
        use std::mem::offset_of;
        let function = self.running_at();
        let offset = offset_of!(abi::Frame, varargs) as i32 - offset_of!(abi::Frame, function) as i32;
        // The extra words live below this frame's base. Both activation
        // paths check that they fit the register stack (MAX_STACK_WORDS).
        // Compiled calls that construct a frame directly store zero.
        let n = super::super::regions::load_length(&mut self.b, MemKind::I64U32, function, offset);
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

    #[test]
    fn positional_reads_guard_length_holes_and_all_owners_before_copying() {
        use lumen_codegen::{interp::{run, BufferEnv, Env}, Signature, Type::{I32, I64}};
        for (count, exact) in [(1, false), (2, true), (4, false), (8, true)] {
            let mut f = Function::new("unpack", Signature::new(vec![I64, I64], vec![I32]));
            let mut b = FunctionBuilder::new(&mut f);
            let entry = b.create_entry_block();
            let p = b.block_params(entry);
            let (object, dst) = (p[0], p[1]);
            let slow = b.create_block();
            let items = positional(&mut b, object, count, exact, slow);
            for (i, (head, bits)) in items.into_iter().enumerate() {
                let at = (i as u32 * abi::WORD_BYTES) as i32;
                b.store(MemKind::I64, dst, head, at + abi::TAG_OFFSET as i32);
                b.store(MemKind::I64, dst, bits, at + abi::BITS_OFFSET as i32);
            }
            let yes = b.iconst(I32, 1);
            b.ret(&[yes]);
            b.switch_to_block(slow);
            let no = b.iconst(I32, 0);
            b.ret(&[no]);
            b.finish();
            lumen_codegen::verify::verify(&f).unwrap();
            let n = count as u64;
            for (length, tag, bare) in [
                (n, abi::NUM, true), (n, abi::REF, true), (n, abi::HOLE, true),
                (n - 1, abi::REF, true), (n + 1, abi::TEXT, true), (n, abi::NUM, false),
            ] {
                let mut env = BufferEnv { mem: vec![0; 640] };
                let items = 32 + u64::from(abi::LIST_ITEMS);
                env.store(items, 8, 192);
                env.store(items + abi::LIST_LENGTH_OFFSET as u64, 8, length);
                env.store(32 + u64::from(abi::RECORD_SHAPE), 8, abi::library_shape(abi::TUPLE, bare, true));
                for i in 0..n {
                    let t = if i + 1 == n { tag } else if tag == abi::HOLE { abi::REF } else { abi::INT };
                    env.store(192 + 16 * i, 8, u64::from(t) | (19 << 32));
                    env.store(200 + 16 * i, 8, 560);
                }
                env.store(560, 4, 1);
                let before = env.mem.clone();
                let ok = bare && (length == n || !exact && length > n) && tag != abi::HOLE
                    && (count <= MOST_OWNERS || !abi::counted(tag));
                assert_eq!(run(&f, &mut env, &[32, 352]).unwrap(), [u64::from(ok)]);
                if !ok { assert_eq!(env.mem, before); continue; }
                assert_eq!(env.load(560, 4), 1 + u64::from(abi::counted(tag)));
                assert_eq!(&env.mem[352..352 + count * 16], &before[192..192 + count * 16]);
            }
        }
    }

    #[test]
    fn a_step_goes_on_where_its_value_is_kept() {
        for (reads_flag, reads_value) in [(false, false), (true, false), (false, true)] {
            let mut b = ir::Builder::new("loop", 1);
            let (it, value, has, own, error) = (b.reg(), b.reg(), b.reg(), b.reg(), b.reg());
            let (end, pad) = (b.label(), b.label());
            b.emit(Op::Iterate { dst: it, src: 0, over: ir::Over::Default });
            let head = b.here();
            b.emit(Op::Next { dst: value, iterator: it, has });
            b.branch(has, false, end);
            b.enter(pad, error);
            b.copy(own, value);
            b.set_global("seen", if reads_flag { has } else if reads_value { value } else { own });
            b.leave();
            b.jump(head);
            b.bind(pad);
            b.emit(Op::Throw { value: error, keeps_frames: true });
            b.bind(end);
            b.ret([0]);
            let f = b.finish().unwrap();
            let flow = Flow::of(&f).unwrap();
            let ends = ir::live::Ends::of(&f);
            assert!(fused(&f, &flow, &ends, &BTreeMap::new()).is_empty());
            let all = fused(&f, &flow, &ends, &BTreeMap::from([(it as u32, 9)]));
            let ((_, pc), s) = all.into_iter().next().unwrap();
            assert_eq!((pc, s.then.1, s.flagged, s.emptied), (1, 3, reads_flag, false));
            assert!(matches!(f.code[s.end.1].op, Op::Return { .. }));
            assert_eq!(s.own.map(|(r, (_, at))| (r as usize, at)), (!reads_value).then_some((own, 5)));
            if let Some((_, (state, _))) = s.own { assert_eq!(flow.handlers(state).len(), 1); }
            assert!(flow.handlers(s.then.0).is_empty());
            let ways: Vec<_> = s.jumps().into_iter()
                .map(|j| (j.to.1, j.own, j.over.into_iter().map(|(from, to)| (from, to.1)).collect::<Vec<_>>())).collect();
            assert_eq!(ways[..2], [(3, None, vec![(1, 2), (2, 3)]), (s.end.1, None, vec![(1, 2), (2, s.end.1)])]);
            let copied = [(5, Some(own as u32), vec![(1, 2), (2, 3), (3, 4), (4, 5)])];
            assert_eq!(ways[2..], copied[usize::from(reads_value)..]);
        }
    }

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
    fn only_a_private_enumeration_can_take_a_field_snapshot() {
        let snapshot = |keep: bool| {
            let mut b = ir::Builder::new("fields", 1);
            let (items, it, value, has, first) = (b.reg(), b.reg(), b.reg(), b.reg(), b.regs(2));
            let end = b.label();
            b.emit(Op::Library { dst: items, id: Intrinsic::ObjectEntries, args: vec![0] });
            b.emit(Op::Iterate { dst: it, src: items, over: ir::Over::Default });
            let head = b.here();
            b.emit(Op::Next { dst: value, iterator: it, has });
            b.branch(has, false, end);
            b.emit(Op::Unpack { first, count: 2, src: value, how: Spread::Pad });
            b.jump(head);
            b.bind(end);
            b.ret([if keep { items } else { 0 }]);
            let m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], rules: Rules::ITERATOR_RECORDS, ..Default::default() };
            let f = &m.functions[0];
            let ends = ir::live::Ends::of(f);
            let steps = splits(f, &m, &ends, &BTreeSet::from([it as u32])).into_keys().collect();
            let iterators = BTreeMap::from([(1, it as u32)]);
            assert!(!entry_snapshot(f, &m, 0, &ends, &iterators, &BTreeSet::new()));
            entry_snapshot(f, &m, 0, &ends, &iterators, &steps)
        };
        assert!(snapshot(false));
        assert!(!snapshot(true));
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
