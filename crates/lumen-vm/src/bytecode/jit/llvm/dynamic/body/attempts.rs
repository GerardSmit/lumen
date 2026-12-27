//! Library methods in place of their calls, see [`crate::ir::Op::Attempt`]. Every test comes before the first
//! change, and a miss goes to the call.
use super::*;
use std::mem::offset_of;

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
        // The call is alone behind this, and names its callee by what was read before.
        if self.rules.has(Rules::NAMES_CALLEES) { self.missed.insert(a.other, self.spellings.clone()); }
        let miss = self.b.create_block();
        let text = matches!(a.id, I::TextUnitAt | I::TextFind | I::TextContains | I::TextStartsWith | I::TextEndsWith);
        let known = ir::attempted(a.id) == Some(a.args.len()) && (!text || a.kinds.has(abi::ON_TEXT))
            && !self.rules.has(Rules::NIL_MUTATORS) && !self.rules.has(Rules::NIL_REMOVES);
        let arg = |n: usize| a.args[n] as u32;
        if self.cold() || !known {
            let never = self.int(0);
            self.check(never, miss);
        } else {
            if let Some(callee) = a.callee {
                let (tag, bits) = (self.tag(callee), self.bits(MemKind::I64, callee));
                let found = super::super::native::exact_native(&mut self.b, tag, bits, abi::NATIVE_METHOD | a.id as u64);
                self.check(found, miss);
            }
            match a.id {
                I::ListPush => {
                    let number = passing.numbers.first().map(|&(r, v)| { debug_assert_eq!(r, arg(0)); v });
                    let count = self.append_word(a.on, arg(0), number, miss);
                    self.count_result(a.dst, count)?;
                }
                I::ListPop => self.take_last(a.dst, a.on, miss)?,
                I::TextUnitAt => {
                    let at = self.index_of(arg(0), miss);
                    let on = self.word_of(a.on);
                    let known = self.spanned_unit(at)?;
                    let done = self.b.create_block();
                    let unit = self.b.append_block_param(done, Type::I64);
                    if let Some((found, slow)) = known {
                        self.b.jump(done, &[found]);
                        self.b.switch_to_block(slow);
                        self.b.mark_cold();
                    }
                    let found = super::super::native::checked_unit(&mut self.b, on, at, self.rules, miss);
                    self.b.jump(done, &[found]);
                    self.b.switch_to_block(done);
                    self.count_result(a.dst, unit)?;
                }
                I::TextFind | I::TextContains | I::TextStartsWith | I::TextEndsWith => {
                    self.record_rules()?;
                    let (id, on, needle) = (self.int(a.id as u32), self.word_of(a.on), self.word_of(arg(0)));
                    let f = self.build.host(&mut self.b, &mut self.refs, Host::TextSearch)?;
                    let answer = self.b.call_fn(f, &[self.ctx, id, on, needle])[0];
                    let zero = self.int(0);
                    let ran = self.b.icmp(IntCC::Ne, answer, zero);
                    self.check(ran, miss);
                    let two = self.int(2);
                    if a.id == I::TextFind {
                        let position = self.b.binary(Bin::Isub, answer, two);
                        let n = self.b.convert(ConvOp::Sext, Type::I64, position);
                        self.count_result(a.dst, n)?;
                    } else {
                        let found = self.b.icmp(IntCC::Eq, answer, two);
                        self.store_flag(a.dst, found)?;
                    }
                }
                I::MapGet => {
                    self.record_rules()?;
                    let (on, key) = (self.word_of(a.on), self.word_of(arg(0)));
                    let f = self.build.host(&mut self.b, &mut self.refs, Host::EntryGet)?;
                    let at = self.b.call_fn(f, &[self.ctx, on, key])[0];
                    let zero = self.b.iconst(Type::I64, 0);
                    let found = self.b.icmp(IntCC::Ne, at, zero);
                    self.check(found, miss);
                    self.deliver_word(a.dst, at)?;
                    self.read_slot(a.dst, at, None, None)?;
                }
                _ => {
                    self.record_rules()?;
                    let on = self.word_of(a.on);
                    let key = if a.args.is_empty() { on } else { self.word_of(arg(0)) };
                    let value = if a.args.len() > 1 { self.word_of(arg(1)) } else { key };
                    let (id, kinds) = (self.int(a.id as u32), self.int(a.kinds.0));
                    let f = self.build.host(&mut self.b, &mut self.refs, Host::EntryEdit)?;
                    let done = self.b.call_fn(f, &[self.ctx, id, kinds, on, key, value])[0];
                    let zero = self.int(0);
                    let ran = self.b.icmp(IntCC::Ne, done, zero);
                    self.check(ran, miss);
                    if matches!(a.id, I::MapHas | I::MapDelete) {
                        let two = self.int(2);
                        let found = self.b.icmp(IntCC::Eq, done, two);
                        self.store_flag(a.dst, found)?;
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
        self.settle(passing)?;
        let other = self.at(a.other)?;
        self.b.jump(other, &[]);
        self.b.switch_to_block(next);
        self.known.clear();
        Ok(())
    }

    /// The address of a register.
    fn word_of(&mut self, r: u32) -> Value {
        let delta = self.b.iconst(Type::I64, i64::from(r * abi::WORD_BYTES));
        self.b.binary(Bin::Iadd, self.base, delta)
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

    /// The view of the list in `on` that the program can change, where its length is kept, and that length.
    fn open_list(&mut self, on: u32, slow: Block) -> (Value, Value, Value) {
        let view = self.view(on, slow);
        self.even(view, true, slow);
        let storage = borrowed::list_storage(&mut self.b, view, slow);
        let n = self.b.load(MemKind::I64, storage, abi::LIST_LENGTH_OFFSET);
        let readable = self.b.load(MemKind::I64U32, view, offset_of!(abi::Direct, readable) as i32);
        let current = self.b.icmp(IntCC::Eq, n, readable);
        self.check(current, slow);
        (view, storage, n)
    }

    /// Append the word in `src` to the list in `on` where there is room for it. Gives the new length.
    fn append_word(&mut self, on: u32, src: u32, number: Option<Value>, slow: Block) -> Value {
        let known = number.map(|_| abi::NUM).or_else(|| self.tag_of(src).filter(|&t| t < abi::REF && t != abi::HOLE));
        let (view, storage, n) = self.open_list(on, slow);
        let room = self.b.load(MemKind::I64, storage, abi::LIST_CAPACITY_OFFSET);
        let limit = self.b.iconst(Type::I64, i64::from(u32::MAX - 1));
        let mut tests = vec![self.b.icmp(IntCC::Ult, n, room), self.b.icmp(IntCC::Ult, n, limit)];
        let tag = match known { Some(t) => self.int(t), None => self.tag(src) };
        if known.is_none() {
            let hole = self.int(abi::HOLE);
            tests.push(self.b.icmp(IntCC::Ne, tag, hole));
        }
        let fits = self.all(&tests);
        self.check(fits, slow);
        let to = words::element_at(&mut self.b, view, n);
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
        } else {
            let from = self.word_of(src);
            words::copy_into(&mut self.b, from, tag, to);
        }
        let one = self.b.iconst(Type::I64, 1);
        let next = self.b.binary(Bin::Iadd, n, one);
        words::set_length(&mut self.b, view, storage, next);
        next
    }

    /// Move the last element of the list in `on` to `dst`.
    fn take_last(&mut self, dst: u32, on: u32, slow: Block) -> Result<(), String> {
        let (view, storage, n) = self.open_list(on, slow);
        let zero = self.b.iconst(Type::I64, 0);
        let some = self.b.icmp(IntCC::Ne, n, zero);
        self.check(some, slow);
        let one = self.b.iconst(Type::I64, 1);
        let last = self.b.binary(Bin::Isub, n, one);
        let at = words::element_at(&mut self.b, view, last);
        borrowed::present(&mut self.b, at, slow);
        let tag = self.b.load(MemKind::I32, at, abi::TAG_OFFSET as i32);
        let head = self.b.load(MemKind::I64, at, abi::TAG_OFFSET as i32);
        let bits = self.b.load(MemKind::I64, at, abi::BITS_OFFSET as i32);
        words::set_length(&mut self.b, view, storage, last);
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
        self.append_word(to, item, None, slow);
        self.or(slow, |l| l.call(Service::Append, to, item, 1, 0))
    }
}
