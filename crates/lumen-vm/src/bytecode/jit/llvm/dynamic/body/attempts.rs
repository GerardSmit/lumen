//! Library methods in place of their calls, see [`crate::ir::Op::Attempt`]. Every test comes before the first
//! change, and a miss goes to the call.
use super::*;

/// An [`Op::Attempt`] in registers of the activation.
pub(super) struct Attempt<'a> {
    pub dst: u32,
    pub id: Intrinsic,
    pub on: u32,
    pub kinds: ir::Kinds,
    pub callee: Option<u32>,
    pub args: &'a [Reg],
    pub other: usize,
}

impl Lower<'_, '_, '_> {
    pub(super) fn attempt(&mut self, a: Attempt<'_>) -> Result<(), String> {
        use Intrinsic as I;
        let passing = std::mem::take(&mut self.passing);
        let mut shown = Vec::new();
        // The call is alone behind this, and names its callee by what was read before.
        if self.rules.has(Rules::NAMES_CALLEES) { self.missed.insert(a.other, self.spellings.clone()); }
        let miss = self.b.create_block();
        let known = ir::attempted(a.id).is_some_and(|n| n.contains(&a.args.len()))
            && !self.rules.has(Rules::NIL_MUTATORS) && !self.rules.has(Rules::NIL_REMOVES);
        let arg = |n: usize| a.args[n] as u32;
        if self.cold() || !known {
            let never = self.int(0);
            self.check(never, miss);
        } else {
            // A lookup before this one gave the callee.
            if a.callee.is_none() { self.check_methods(a.kinds, miss); }
            let mut kinds = self.int(a.kinds.0);
            if let Some(callee) = a.callee {
                let (tag, bits) = (self.tag(callee), self.bits(MemKind::I64, callee));
                let mut exact = |id: I| super::super::native::exact_native(&mut self.b, tag, bits, abi::NATIVE_METHOD | id as u64);
                let for_lists = ir::attempted_as(a.id, abi::ON_LIST);
                let found = if for_lists != a.id && a.kinds.has(abi::ON_LIST) {
                    // What was found tells which kinds it is for.
                    let (text, list) = (exact(a.id), exact(for_lists));
                    let [texts, lists] = [abi::ON_TEXT, abi::ON_LIST].map(|kind| self.int(ir::Kinds::of(&[kind]).0));
                    kinds = self.b.select(list, lists, texts);
                    self.b.binary(Bin::Bor, text, list)
                } else {
                    exact(a.id)
                };
                self.check(found, miss);
            }
            match a.id {
                I::ListPush => {
                    let number = passing.numbers.first().map(|&(r, v)| { debug_assert_eq!(r, arg(0)); v });
                    let count = self.append_word(a.on, arg(0), number, miss)?;
                    self.count_result(a.dst, count)?;
                }
                I::ListPop => self.take_last(a.dst, a.on, miss)?,
                I::TextUnitAt | I::TextCodePointAt if a.args.len() == 1 => {
                    let [other, done] = std::array::from_fn(|_| self.b.create_block());
                    let unit = self.b.append_block_param(done, Type::I64);
                    let at = self.place_of(arg(0), &passing, other)?;
                    let found = self.unit_at(a.on, at, other)?;
                    self.b.jump(done, &[found]);
                    self.elsewhere(other, &passing)?;
                    let answer = self.search(&a, kinds, &mut shown, miss)?;
                    let found = self.less(answer, 2);
                    self.b.jump(done, &[found]);
                    self.b.switch_to_block(done);
                    for (r, _) in &passing.numbers { self.known.remove(r); }
                    self.count_result(a.dst, unit)?;
                }
                I::TextFind | I::TextFindLast | I::TextContains | I::TextStartsWith | I::TextEndsWith | I::TextCollate | I::PatternTest => {
                    let answer = self.search(&a, kinds, &mut shown, miss)?;
                    if matches!(a.id, I::TextFind | I::TextFindLast | I::TextCollate) {
                        let n = self.less(answer, if a.id == I::TextCollate { 3 } else { 2 });
                        self.count_result(a.dst, n)?;
                    } else {
                        let two = self.int(2);
                        let found = self.b.icmp(IntCC::Eq, answer, two);
                        self.answer(a.dst, found)?;
                    }
                }
                I::TextCharAt if a.args.len() == 1 && !self.ends.ends(self.pc, a.dst as usize) => {
                    let [other, done] = std::array::from_fn(|_| self.b.create_block());
                    let at = self.place_of(arg(0), &passing, other)?;
                    self.read_unit(a.dst, a.on, at, other)?;
                    self.b.jump(done, &[]);
                    self.elsewhere(other, &passing)?;
                    self.method(&a, kinds, &mut shown, miss)?;
                    self.b.jump(done, &[]);
                    self.b.switch_to_block(done);
                    for (r, _) in &passing.numbers { self.known.remove(r); }
                }
                I::MapGet => {
                    let kinds = ir::Kinds::of(&[abi::ON_MAP]);
                    let at = self.keyed(arg(0), &passing, Type::I64, miss, |l, n, other| {
                        let (at, _) = l.find_entry(a.on, kinds, n, other)?;
                        borrowed::present(&mut l.b, at, other);
                        Ok(at)
                    }, |l| l.near_or(arg(0), Type::I64, |l, other| {
                        let at = l.near_entry(a.on, kinds, arg(0), other)?;
                        borrowed::present(&mut l.b, at, other);
                        Ok(at)
                    }, |l| {
                        l.record_rules()?;
                        let mut shown = Vec::new();
                        let (on, key) = (l.show(a.on, &mut shown), l.show(arg(0), &mut shown));
                        let f = l.build.host(&mut l.b, &mut l.refs, Host::EntryGet)?;
                        let at = l.b.call_fn(f, &[l.ctx, on, key])[0];
                        l.hide(&shown);
                        Ok(at)
                    }))?;
                    self.deliver_word(a.dst, at)?;
                    self.read_slot(a.dst, at, None, None)?;
                }
                id if !matches!(id, I::MapHas | I::MapDelete | I::MapSet | I::MapClear | I::SetAdd) => self.method(&a, kinds, &mut shown, miss)?,
                _ => {
                    // The answer of the runtime, for the integer `n` as the key to put or for what is in the registers.
                    let runtime = |l: &mut Self, n: Option<Value>| {
                        l.record_rules()?;
                        let mut shown = Vec::new();
                        let on = l.show(a.on, &mut shown);
                        let key = if n.is_some() || a.args.is_empty() { on } else { l.show(arg(0), &mut shown) };
                        let value = if a.args.len() > 1 { Some(l.show(arg(1), &mut shown)) } else { None };
                        let kinds = l.int(a.kinds.0);
                        let done = if let Some(n) = n {
                            let value = value.unwrap_or_else(|| l.b.iconst(Type::I64, 0));
                            let f = l.build.host(&mut l.b, &mut l.refs, Host::EntryPutAt)?;
                            l.b.call_fn(f, &[l.ctx, kinds, on, n, value])[0]
                        } else {
                            let id = l.int(a.id as u32);
                            let f = l.build.host(&mut l.b, &mut l.refs, Host::EntryEdit)?;
                            l.b.call_fn(f, &[l.ctx, id, kinds, on, key, value.unwrap_or(key)])[0]
                        };
                        l.hide(&shown);
                        Ok(done)
                    };
                    let done = match a.id {
                        I::MapHas | I::MapDelete => self.keyed(arg(0), &passing, Type::I32, miss, |l, n, other| {
                            let (at, absent) = l.find_entry(a.on, a.kinds, n, other)?;
                            let there = l.b.icmp(IntCC::Ne, at, absent);
                            let one = l.int(1);
                            if a.id == I::MapHas { return Ok(l.b.binary(Bin::Iadd, there, one)); }
                            let gone = l.b.unary(UnaryOp::Eqz, there);
                            l.check(gone, other);
                            Ok(one)
                        }, |l| {
                            if a.id == I::MapDelete { return runtime(l, None); }
                            l.near_or(arg(0), Type::I32, |l, other| {
                                l.near_entry(a.on, a.kinds, arg(0), other)?;
                                Ok(l.int(2))
                            }, |l| runtime(l, None))
                        })?,
                        I::MapSet | I::SetAdd => self.keyed(arg(0), &passing, Type::I32, miss, |l, n, _| {
                            let [new, done] = std::array::from_fn(|_| l.b.create_block());
                            let answer = l.b.append_block_param(done, Type::I32);
                            if a.id == I::MapSet {
                                let mut shown = Vec::new();
                                l.show(arg(1), &mut shown);
                                l.replace_entry(a.on, n, arg(1), new)?;
                                l.hide(&shown);
                            } else {
                                let (at, absent) = l.find_entry(a.on, a.kinds, n, new)?;
                                let there = l.b.icmp(IntCC::Ne, at, absent);
                                l.check(there, new);
                            }
                            let one = l.int(1);
                            l.b.jump(done, &[one]);
                            l.b.switch_to_block(new);
                            l.known.clear();
                            let put = runtime(l, Some(n))?;
                            l.b.jump(done, &[put]);
                            l.b.switch_to_block(done);
                            Ok(answer)
                        }, |l| l.near_or(arg(0), Type::I32, |l, other| {
                            let mut shown = Vec::new();
                            if a.id == I::MapSet { l.show(arg(1), &mut shown); }
                            let at = l.near_entry(a.on, a.kinds, arg(0), other)?;
                            if a.id == I::MapSet { l.replace_word(arg(1), at, other)?; }
                            l.hide(&shown);
                            Ok(l.int(1))
                        }, |l| runtime(l, None)))?,
                        _ => {
                            let done = runtime(self, None)?;
                            let zero = self.int(0);
                            let ran = self.b.icmp(IntCC::Ne, done, zero);
                            self.check(ran, miss);
                            done
                        }
                    };
                    if matches!(a.id, I::MapHas | I::MapDelete) {
                        let two = self.int(2);
                        let found = self.b.icmp(IntCC::Eq, done, two);
                        self.answer(a.dst, found)?;
                    } else if self.ends.ends(self.pc, a.dst as usize) {
                    } else if a.id == I::MapClear {
                        let zero = self.b.iconst(Type::I64, 0);
                        self.store(a.dst, abi::NIL, MemKind::I64, zero)?;
                    } else {
                        // The map or set itself.
                        self.copy(a.dst, a.on)?;
                    }
                }
            }
        }
        let next = self.b.create_block();
        self.b.jump(next, &[]);
        self.b.switch_to_block(miss);
        self.known.clear();
        self.hide(&shown);
        self.settle(passing)?;
        let other = self.at(a.other)?;
        self.b.jump(other, &[]);
        self.b.switch_to_block(next);
        self.known.clear();
        Ok(())
    }

    /// The position in the register `r` or among `passing`.
    fn place_of(&mut self, r: u32, passing: &typed::Passing, other: Block) -> Result<Value, String> {
        Ok(match self.promoted_index(r, passing, other)? {
            Some(at) => at,
            None => self.index_of(r, other),
        })
    }

    /// Go on in `block`, where the runtime does what compiled code did not. It finds the numbers in their registers.
    fn elsewhere(&mut self, block: Block, passing: &typed::Passing) -> Result<(), String> {
        self.b.switch_to_block(block);
        self.b.mark_cold();
        self.known.clear();
        for &(r, v) in &passing.numbers { self.write_back(&[(r, Kind::Num, v)])?; }
        Ok(())
    }

    fn less(&mut self, answer: Value, base: u32) -> Value {
        let base = self.int(base);
        let n = self.b.binary(Bin::Isub, answer, base);
        self.b.convert(ConvOp::Sext, Type::I64, n)
    }

    /// The answer of the runtime for what looks into a text or list, see [`Host::Search`].
    fn search(&mut self, a: &Attempt<'_>, kinds: Value, shown: &mut Vec<u32>, miss: Block) -> Result<Value, String> {
        self.record_rules()?;
        let (id, on, needle) = (self.int(a.id as u32), self.show(a.on, shown), self.show(a.args[0] as u32, shown));
        let f = self.build.host(&mut self.b, &mut self.refs, Host::Search)?;
        let answer = self.b.call_fn(f, &[self.ctx, id, kinds, on, needle])[0];
        self.hide(shown);
        let zero = self.int(0);
        let ran = self.b.icmp(IntCC::Ne, answer, zero);
        self.check(ran, miss);
        Ok(answer)
    }

    /// The runtime does the whole of it and puts the result in its register, see [`Host::Method`].
    fn method(&mut self, a: &Attempt<'_>, kinds: Value, shown: &mut Vec<u32>, miss: Block) -> Result<(), String> {
        self.record_rules()?;
        let (id, on) = (self.int(a.id as u32), self.show(a.on, shown));
        let none = self.b.iconst(Type::I64, 0);
        let [mut first, mut second] = [none; 2];
        for (at, &r) in [&mut first, &mut second].into_iter().zip(a.args) { *at = self.show(r as u32, shown); }
        let result = if self.ends.ends(self.pc, a.dst as usize) { none } else { self.word_of(a.dst) };
        let f = self.build.host(&mut self.b, &mut self.refs, Host::Method)?;
        let ran = self.b.call_fn(f, &[self.ctx, id, kinds, on, first, second, result])[0];
        self.hide(shown);
        let zero = self.int(0);
        let ran = self.b.icmp(IntCC::Ne, ran, zero);
        self.check(ran, miss);
        Ok(())
    }

    /// The truth value that the attempt gives. A typed body takes it out of `answered`.
    fn answer(&mut self, dst: u32, flag: Value) -> Result<(), String> {
        if self.overlay.is_none() { return self.store_flag(dst, flag); }
        self.answered = Some((dst, flag));
        Ok(())
    }

    /// The answer of type `ty`, which is not zero, that `direct` gives for the integer in the register `key` or among
    /// `passing`, or `general` for another key and where `direct` does not know, which gives zero or goes to its block.
    /// Goes to `miss` when neither does.
    fn keyed(
        &mut self, key: u32, passing: &typed::Passing, ty: Type, miss: Block,
        direct: impl FnOnce(&mut Self, Value, Block) -> Result<Value, String>, general: impl FnOnce(&mut Self) -> Result<Value, String>,
    ) -> Result<Value, String> {
        let zero = self.b.iconst(ty, 0);
        let done = self.b.create_block();
        let answer = self.b.append_block_param(done, ty);
        let other = self.b.create_block();
        let passed = self.promoted_index(key, passing, other)?;
        let tag = self.tag_of(key);
        let exact = if passed.is_some() { self.small(key) } else { matches!(tag, Some(abi::INT | abi::INT32)) };
        if passed.is_some() || tag.is_none_or(|tag| matches!(tag, abi::INT | abi::INT32 | abi::NUM)) {
            let n = passed.unwrap_or_else(|| self.index_of(key, other));
            if !exact { entries::integer_key(&mut self.b, n, other); }
            let found = direct(self, n, other)?;
            let known = self.b.icmp(IntCC::Ne, found, zero);
            self.b.brif(known, done, &[found], other, &[]);
            self.b.switch_to_block(other);
            self.b.mark_cold();
            for &(r, v) in &passing.numbers { self.write_back(&[(r, Kind::Num, v)])?; }
        } else {
            self.b.jump(other, &[]);
            self.b.switch_to_block(other);
        }
        let found = general(self)?;
        let known = self.b.icmp(IntCC::Ne, found, zero);
        self.check(known, miss);
        self.b.jump(done, &[found]);
        self.b.switch_to_block(done);
        for (r, _) in &passing.numbers { self.known.remove(r); }
        Ok(answer)
    }

    /// What `near` gives for the key in the register `key`, unless that is a number, or `general` where it goes to its
    /// block.
    fn near_or(
        &mut self, key: u32, ty: Type, near: impl FnOnce(&mut Self, Block) -> Result<Value, String>,
        general: impl FnOnce(&mut Self) -> Result<Value, String>,
    ) -> Result<Value, String> {
        if self.tag_of(key).is_some_and(|tag| tag < abi::SHORT) { return general(self); }
        let [other, done] = std::array::from_fn(|_| self.b.create_block());
        let answer = self.b.append_block_param(done, ty);
        let found = near(self, other)?;
        self.b.jump(done, &[found]);
        self.b.switch_to_block(other);
        self.b.mark_cold();
        self.known.clear();
        let found = general(self)?;
        self.b.jump(done, &[found]);
        self.b.switch_to_block(done);
        self.known.clear();
        Ok(answer)
    }

    /// The address of a register.
    pub(super) fn word_of(&mut self, r: u32) -> Value {
        let delta = self.b.iconst(Type::I64, i64::from(r * abi::WORD_BYTES));
        self.b.binary(Bin::Iadd, self.base, delta)
    }

    /// The address of a word that a function of the runtime looks at. A loan is in its register for that, without an
    /// owner, until [`Self::hide`].
    fn show(&mut self, r: u32, shown: &mut Vec<u32>) -> Value {
        if let Some((head, bits)) = self.loan(r) {
            self.put_word(r, head, bits);
            shown.push(r);
        }
        self.word_of(r)
    }

    /// Nothing can release what only has a loan.
    fn hide(&mut self, shown: &[u32]) {
        let nil = self.int(abi::NIL);
        for &r in shown { self.put_tag(self.base, (r * abi::WORD_BYTES) as i32, nil); }
    }

    /// The integer `n` as a number of the language, including the absent position.
    pub(super) fn count_result(&mut self, dst: u32, n: Value) -> Result<(), String> {
        if self.rules.has(Rules::DOUBLE_NUMBERS) {
            let v = self.b.convert(ConvOp::FromSint, Type::F64, n);
            if self.deliver(dst, Kind::Num, v, Some(n))? || self.wanted.is_none() && self.ends.ends(self.pc, dst as usize) { return Ok(()); }
            self.store(dst, abi::NUM, MemKind::F64, v)
        } else {
            if self.deliver(dst, Kind::Int, n, Some(n))? || self.wanted.is_none() && self.ends.ends(self.pc, dst as usize) { return Ok(()); }
            self.store(dst, abi::INT, MemKind::I64, n)
        }
    }

    /// Where the list in `on` that the program can change has its elements, unless the instruction has a span for it.
    /// Then its length.
    fn open_list(&mut self, on: u32, slow: Block) -> Result<(Option<Value>, Value), String> {
        if let Some((count, _)) = self.spanned_end()? { return Ok((None, count)); }
        let object = self.object(on, slow);
        let storage = borrowed::open_list(&mut self.b, object, slow);
        Ok((Some(storage), borrowed::own_items(&mut self.b, object).count))
    }

    fn set_length(&mut self, list: Option<Value>, next: Value) -> Result<(), String> {
        let Some(storage) = list else { return self.move_end(next) };
        words::set_length(&mut self.b, storage, next);
        Ok(())
    }

    fn place(&mut self, list: Option<Value>, index: Value) -> Result<Value, String> {
        match list {
            Some(storage) => Ok(words::item_at(&mut self.b, storage, index)),
            None => self.spanned_place(index),
        }
    }

    /// Have the list that [`Self::open_list`] found make room for one more element.
    fn grow_list(&mut self, list: Option<Value>, slow: Block) -> Result<(), String> {
        let object = match list {
            Some(storage) => {
                let offset = self.b.iconst(Type::I64, i64::from(abi::LIST_ITEMS));
                self.b.binary(Bin::Isub, storage, offset)
            }
            None => self.spanned_owner(slow)?,
        };
        let grow = self.build.host(&mut self.b, &mut self.refs, Host::ListGrow)?;
        let (grown, zero) = (self.b.call_fn(grow, &[object])[0], self.int(0));
        let grown = self.b.icmp(IntCC::Ne, grown, zero);
        self.check(grown, slow);
        if list.is_none() { self.move_storage()?; }
        Ok(())
    }

    /// Append the word in `src` to the list in `on`. Gives the new length.
    pub(super) fn append_word(&mut self, on: u32, src: u32, number: Option<Value>, slow: Block) -> Result<Value, String> {
        let known = number.map(|_| abi::NUM).or_else(|| self.tag_of(src).filter(|&t| t < abi::REF && t != abi::HOLE));
        let (list, n) = self.open_list(on, slow)?;
        let tag = match known { Some(t) => self.int(t), None => self.tag(src) };
        if known.is_none() {
            let hole = self.int(abi::HOLE);
            let there = self.b.icmp(IntCC::Ne, tag, hole);
            self.check(there, slow);
        }
        let room = match (list, self.spanned_end()?) {
            (None, Some((_, room))) => room,
            (Some(storage), _) => borrowed::list_room(&mut self.b, storage),
            _ => return Err("a list without a span".into()),
        };
        let [full, fits] = std::array::from_fn(|_| self.b.create_block());
        let more = self.b.icmp(IntCC::Ult, n, room);
        self.b.brif(more, fits, &[], full, &[]);
        self.b.switch_to_block(full);
        self.b.mark_cold();
        self.grow_list(list, slow)?;
        self.b.jump(fits, &[]);
        self.b.switch_to_block(fits);
        let to = self.place(list, n)?;
        if known.is_some() {
            let (kind, bits) = match number {
                Some(v) => (MemKind::F64, v),
                None => (MemKind::I64, self.bits(MemKind::I64, src)),
            };
            self.put_tag(to, 0, tag);
            self.b.store(kind, to, bits, abi::BITS_OFFSET as i32);
        } else if src != on && self.ends.free_at(self.pc + 1, src as usize)
            && unnamed_range(self.f, src, src + 1) && self.overlay.as_ref().is_none_or(|o| !o.lent.contains(&src))
        {
            // Only the fallthrough matters here. A missed attempt still needs the
            // argument for the call, so transfer it after the last guard.
            let from = self.word_of(src);
            words::give_into(&mut self.b, from, to);
            self.known.insert(src, abi::NIL);
        } else if let Some((head, bits)) = self.loan(src) {
            self.retain(tag, bits);
            self.b.store(MemKind::I64, to, head, abi::TAG_OFFSET as i32);
            self.b.store(MemKind::I64, to, bits, abi::BITS_OFFSET as i32);
        } else {
            let from = self.word_of(src);
            words::copy_into(&mut self.b, from, tag, to);
        }
        let one = self.b.iconst(Type::I64, 1);
        let next = self.b.binary(Bin::Iadd, n, one);
        self.set_length(list, next)?;
        Ok(next)
    }

    /// Move the last element of the list in `on` to `dst`.
    fn take_last(&mut self, dst: u32, on: u32, slow: Block) -> Result<(), String> {
        let (list, n) = self.open_list(on, slow)?;
        let one = self.b.iconst(Type::I64, 1);
        let last = self.b.binary(Bin::Isub, n, one);
        // One less than nothing is more than there can be room for.
        let some = match (list, self.spanned_end()?) {
            (None, Some((_, room))) => self.b.icmp(IntCC::Ult, last, room),
            _ => { let zero = self.b.iconst(Type::I64, 0); self.b.icmp(IntCC::Ne, n, zero) }
        };
        self.check(some, slow);
        let at = self.place(list, last)?;
        borrowed::present(&mut self.b, at, slow);
        let tag = self.b.load(MemKind::I32, at, abi::TAG_OFFSET as i32);
        let head = self.b.load(MemKind::I64, at, abi::TAG_OFFSET as i32);
        let bits = self.b.load(MemKind::I64, at, abi::BITS_OFFSET as i32);
        self.set_length(list, last)?;
        if self.wanted.is_some_and(|w| w.dst == dst && w.kind == Kind::Num && !w.counts) {
            let number = self.int(abi::NUM);
            let fits = self.b.icmp(IntCC::Eq, tag, number);
            let (found, other) = (self.b.create_block(), self.b.create_block());
            self.b.brif(fits, found, &[], other, &[]);
            self.b.switch_to_block(found);
            let v = self.b.convert(ConvOp::Bitcast, Type::F64, bits);
            self.deliver(dst, Kind::Num, v, None)?;
            self.b.jump(other, &[]);
            self.b.switch_to_block(other);
            self.known.clear();
        }
        // The list let go of the element, whose owner is this register now.
        self.replace(dst)?;
        self.put_word(dst, head, bits);
        self.known.remove(&dst);
        Ok(())
    }

    /// [`Op::Append`] of one element where the list has room for it.
    pub(super) fn append(&mut self, to: u32, item: u32) -> Result<(), String> {
        let slow = self.b.create_block();
        self.append_word(to, item, None, slow)?;
        self.or(slow, |l| l.call(Service::Append, to, item, 1, 0))
    }
}
