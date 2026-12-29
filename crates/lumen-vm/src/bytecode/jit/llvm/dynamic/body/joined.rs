//! Texts and whole numbers joined without the runtime: behind a text that grows and has room for them, or to a text that
//! fits in its word.
use super::*;
use crate::aot_abi::UTF16;
use crate::string::{ASCII_HINT, CAP_MASK, CAP_OFFSET, CONS, DATA_OFFSET, HASH_OFFSET, LEN_OFFSET, STRONG_OFFSET, VIEW};
use lumen_codegen::{ir::FloatCC, Signature};
use lumen_common::smuggle;

/// How many operands join here.
pub(in super::super) const MOST: usize = 8;
/// Longer texts are copied by the runtime.
const LONGEST: i64 = 64;
/// The high bits of the characters in a word of a text.
const HIGH: i64 = 0x8080_8080_8080_8080_u64 as i64;

/// What the helper gives besides the payload of a short text.
const NONE: i64 = 0;
const APPENDED: i64 = 1;

/// How many own the first text when the others go behind it, or 0 when they must not, and the head and the payload of
/// each operand.
fn signature(count: usize) -> Signature { Signature::new(vec![Type::I64; 1 + 2 * count], vec![Type::I64]) }

/// The head of a word that is a text of the unit mode `mode`, without a hint of its name.
pub(super) fn text_head(tag: u32, mode: u32) -> i64 { i64::from(mode & abi::TEXT_MODE) << 32 | i64::from(tag) }

/// Whether `head` is that of a text of the unit mode `mode`, with or without a hint of its name.
pub(super) fn is_text(b: &mut FunctionBuilder<'_>, head: Value, tag: u32, mode: u32) -> Value {
    let flags = b.iconst(Type::I64, i64::from(abi::TEXT_MODE | abi::TEXT_SYMBOL) << 32 | i64::from(u32::MAX));
    let head = b.binary(Bin::Band, head, flags);
    let wanted = b.iconst(Type::I64, text_head(tag, mode));
    b.icmp(IntCC::Eq, head, wanted)
}

struct Join<'a, 'b> {
    b: &'a mut FunctionBuilder<'b>,
    /// Whether whole numbers join as they show.
    numbers: bool,
    rules: Rules,
    miss: Block,
}

impl Join<'_, '_> {
    fn int(&mut self, v: i64) -> Value { self.b.iconst(Type::I64, v) }
    fn op(&mut self, op: Bin, x: Value, y: i64) -> Value {
        let y = self.int(y);
        self.b.binary(op, x, y)
    }
    fn is(&mut self, op: IntCC, x: Value, y: i64) -> Value {
        let y = self.int(y);
        self.b.icmp(op, x, y)
    }
    fn guard(&mut self, holds: Value) { self.b.guard(holds, self.miss); }

    fn is_text(&mut self, head: Value, tag: u32) -> Value { is_text(self.b, head, tag, self.rules.units()) }

    /// A text before this one may end with the other half of a character that `first`, its first bytes, begin with.
    fn begins_whole(&mut self, first: Value) {
        if self.rules.units() != UTF16 { return; }
        let byte = self.op(Bin::Band, first, 0xff);
        let whole = self.is(IntCC::Ne, byte, i64::from(smuggle::LEAD));
        self.guard(whole);
    }

    /// The bytes of a text in its word, and how many there are.
    fn short(&mut self, bits: Value, behind: bool) -> [Value; 2] {
        let chunk = self.op(Bin::Band, bits, (1 << 56) - 1);
        let top = self.op(Bin::Ushr, bits, 56);
        let count = self.op(Bin::Band, top, 15);
        if behind { self.begins_whole(chunk); }
        [chunk, count]
    }

    /// The whole number in a word.
    fn whole(&mut self, head: Value, bits: Value) -> Value {
        let tag = self.b.convert(ConvOp::Wrap, Type::I32, head);
        let integer = words::integer_tag(self.b, tag);
        let (done, other) = (self.b.create_block(), self.b.create_block());
        let whole = self.b.append_block_param(done, Type::I64);
        self.b.brif(integer, done, &[bits], other, &[]);
        self.b.switch_to_block(other);
        if matches!(self.rules.format(), abi::NumberFormat::Shortest | abi::NumberFormat::Plain) {
            let num = self.b.iconst(Type::I32, i64::from(abi::NUM));
            let double = self.b.icmp(IntCC::Eq, tag, num);
            self.guard(double);
            let v = self.b.convert(ConvOp::Bitcast, Type::F64, bits);
            let i = self.b.convert(ConvOp::ToSintAny, Type::I64, v);
            let back = self.b.convert(ConvOp::FromSint, Type::F64, i);
            let same = if self.rules.format() == abi::NumberFormat::Shortest { self.b.fcmp(FloatCC::Eq, v, back) } else {
                // This one shows the sign of zero.
                let back = self.b.convert(ConvOp::Bitcast, Type::I64, back);
                self.b.icmp(IntCC::Eq, bits, back)
            };
            self.guard(same);
            self.b.jump(done, &[i]);
        } else {
            let miss = self.miss;
            self.b.jump(miss, &[]);
        }
        self.b.switch_to_block(done);
        whole
    }

    /// The digits of a whole number with its sign, and how many characters that is. They fit in a word.
    fn digits(&mut self, v: Value) -> [Value; 2] {
        let from_least = self.op(Bin::Iadd, v, 9_999_999);
        let fits = self.is(IntCC::Ult, from_least, 109_999_999);
        self.guard(fits);
        let sign = self.op(Bin::Sshr, v, 63);
        let flipped = self.b.binary(Bin::Bxor, v, sign);
        let size = self.b.binary(Bin::Isub, flipped, sign);
        // Halves of four digits, then of two, then single ones, each next to the other from the lowest byte on.
        let high = self.op(Bin::Udiv, size, 10_000);
        let taken = self.op(Bin::Imul, high, 10_000);
        let low = self.b.binary(Bin::Isub, size, taken);
        let low = self.op(Bin::Ishl, low, 32);
        let fours = self.b.binary(Bin::Bor, high, low);
        let split = |s: &mut Self, all: Value, times: i64, shift: i64, mask: i64, base: i64, width: i64| {
            let high = s.op(Bin::Imul, all, times);
            let high = s.op(Bin::Ushr, high, shift);
            let high = s.op(Bin::Band, high, mask);
            let taken = s.op(Bin::Imul, high, base);
            let low = s.b.binary(Bin::Isub, all, taken);
            let low = s.op(Bin::Ishl, low, width);
            s.b.binary(Bin::Bor, high, low)
        };
        let twos = split(self, fours, 10_486, 20, 0x0000_007f_0000_007f, 100, 16);
        let ones = split(self, twos, 103, 10, 0x000f_000f_000f_000f, 10, 8);
        // The last digit always shows.
        let shown = self.op(Bin::Bor, ones, 1 << 56);
        let zeros = self.b.unary(UnaryOp::Ctz, shown);
        let bits = self.op(Bin::Band, zeros, 56);
        let text = self.op(Bin::Iadd, ones, 0x3030_3030_3030_3030);
        let text = self.b.binary(Bin::Ushr, text, bits);
        let leading = self.op(Bin::Ushr, bits, 3);
        let eight = self.int(8);
        let count = self.b.binary(Bin::Isub, eight, leading);
        let behind = self.op(Bin::Ishl, text, 8);
        let signed = self.op(Bin::Bor, behind, i64::from(b'-'));
        let negative = self.is(IntCC::Slt, v, 0);
        [self.b.select(negative, signed, text), self.b.binary(Bin::Isub, count, sign)]
    }

    /// The characters of a word that is no longer text, and how many there are.
    fn piece(&mut self, [head, bits]: [Value; 2], behind: bool) -> [Value; 2] {
        let [short, other, done] = std::array::from_fn(|_| self.b.create_block());
        let result = [self.b.append_block_param(done, Type::I64), self.b.append_block_param(done, Type::I64)];
        let is_short = self.is_text(head, abi::SHORT);
        self.b.brif(is_short, short, &[], other, &[]);
        self.b.switch_to_block(short);
        let found = self.short(bits, behind);
        self.b.jump(done, &found);
        self.b.switch_to_block(other);
        if self.numbers {
            let whole = self.whole(head, bits);
            let found = self.digits(whole);
            self.b.jump(done, &found);
        } else {
            let miss = self.miss;
            self.b.jump(miss, &[]);
        }
        self.b.switch_to_block(done);
        result
    }

    /// All of them in one word.
    fn fresh(&mut self, parts: &[[Value; 2]]) {
        let (mut text, mut length) = (self.int(0), self.int(0));
        for (n, &part) in parts.iter().enumerate() {
            let [chunk, count] = self.piece(part, n > 0);
            let at = self.op(Bin::Ishl, length, 3);
            let chunk = self.b.binary(Bin::Ishl, chunk, at);
            text = self.b.binary(Bin::Bor, text, chunk);
            length = self.b.binary(Bin::Iadd, length, count);
            let fits = self.is(IntCC::Ule, length, abi::SHORT_BYTES as i64);
            self.guard(fits);
        }
        let header = self.op(Bin::Bor, length, i64::from(self.rules.units() << 4));
        let header = self.op(Bin::Ishl, header, 56);
        let text = self.b.binary(Bin::Bor, text, header);
        self.b.ret(&[text]);
    }

    /// All others behind the first one, which only one register owns.
    fn append(&mut self, owners: Value, parts: &[[Value; 2]]) {
        let (first, eight) = (parts[0][1], self.int(8));
        let strong = self.b.load(MemKind::I64U32, first, STRONG_OFFSET as i32);
        let alone = self.b.icmp(IntCC::Eq, strong, owners);
        self.guard(alone);
        let flags = self.b.load(MemKind::I64U32, first, CAP_OFFSET as i32);
        let start = self.op(Bin::Iadd, first, DATA_OFFSET as i64);
        let length = self.b.load(MemKind::I64U32, first, LEN_OFFSET as i32);
        // What has its bytes elsewhere has no room.
        let room = self.op(Bin::Band, flags, i64::from(CAP_MASK));
        let end = self.b.binary(Bin::Iadd, start, room);
        let (mut at, mut seen) = (self.b.binary(Bin::Iadd, start, length), self.int(0));
        for &[head, bits] in &parts[1..] {
            let [long, other, copied] = std::array::from_fn(|_| self.b.create_block());
            let next = [self.b.append_block_param(copied, Type::I64), self.b.append_block_param(copied, Type::I64)];
            let is_long = self.is_text(head, abi::TEXT);
            self.b.brif(is_long, long, &[], other, &[]);

            self.b.switch_to_block(other);
            let [chunk, count] = self.piece([head, bits], true);
            let past = self.b.binary(Bin::Iadd, at, eight);
            let fits = self.b.icmp(IntCC::Ule, past, end);
            self.guard(fits);
            self.b.store(MemKind::I64, at, chunk, 0);
            let to = self.b.binary(Bin::Iadd, at, count);
            let all = self.b.binary(Bin::Bor, seen, chunk);
            self.b.jump(copied, &[to, all]);

            self.b.switch_to_block(long);
            let form = self.b.load(MemKind::I64U32, bits, CAP_OFFSET as i32);
            let elsewhere = self.op(Bin::Band, form, i64::from(CONS | VIEW));
            let flat = self.is(IntCC::Eq, elsewhere, 0);
            self.guard(flat);
            let count = self.b.load(MemKind::I64U32, bits, LEN_OFFSET as i32);
            let above = self.b.binary(Bin::Isub, count, eight);
            let usual = self.is(IntCC::Ule, above, LONGEST - 8);
            self.guard(usual);
            let to = self.b.binary(Bin::Iadd, at, count);
            let fits = self.b.icmp(IntCC::Ule, to, end);
            self.guard(fits);
            let from = self.op(Bin::Iadd, bits, DATA_OFFSET as i64);
            let begin = self.b.load(MemKind::I64, from, 0);
            self.begins_whole(begin);
            let (again, last) = (self.b.create_block(), self.b.create_block());
            let [done, all] = [self.b.append_block_param(again, Type::I64), self.b.append_block_param(again, Type::I64)];
            let kept = self.b.append_block_param(last, Type::I64);
            let copy = |s: &mut Self, done: Value, all: Value| {
                let [source, target] = [from, at].map(|base| s.b.binary(Bin::Iadd, base, done));
                let word = s.b.load(MemKind::I64, source, 0);
                s.b.store(MemKind::I64, target, word, 0);
                s.b.binary(Bin::Bor, all, word)
            };
            let zero = self.int(0);
            self.b.jump(again, &[zero, seen]);
            self.b.switch_to_block(again);
            let all = copy(self, done, all);
            let following = self.b.binary(Bin::Iadd, done, eight);
            let more = self.b.icmp(IntCC::Ult, following, above);
            self.b.brif(more, again, &[following, all], last, &[all]);
            // The last word can repeat what was copied.
            self.b.switch_to_block(last);
            let all = copy(self, above, kept);
            self.b.jump(copied, &[to, all]);

            self.b.switch_to_block(copied);
            [at, seen] = next;
        }
        let total = self.b.binary(Bin::Isub, at, start);
        let high = self.op(Bin::Band, seen, HIGH);
        let ascii = self.is(IntCC::Eq, high, 0);
        let other = self.op(Bin::Band, flags, !i64::from(ASCII_HINT));
        let flags = self.b.select(ascii, flags, other);
        let (one, none) = (self.int(1), self.int(0));
        for (value, offset) in [(one, STRONG_OFFSET), (total, LEN_OFFSET), (flags, CAP_OFFSET), (none, HASH_OFFSET)] {
            self.b.store(MemKind::I64U32, first, value, offset as i32);
        }
        let appended = self.int(APPENDED);
        self.b.ret(&[appended]);
    }
}

fn emit(b: &mut FunctionBuilder<'_>, count: usize, numbers: bool, rules: Rules) {
    let entry = b.create_entry_block();
    let p = b.block_params(entry).to_vec();
    let parts: Vec<_> = (0..count).map(|n| [p[1 + 2 * n], p[2 + 2 * n]]).collect();
    let [append, fresh, miss] = std::array::from_fn(|_| b.create_block());
    let mut j = Join { b, numbers, rules, miss };
    let text = j.is(IntCC::Eq, parts[0][0], text_head(abi::TEXT, rules.units()));
    let owned = j.is(IntCC::Ne, p[0], 0);
    let grows = j.b.binary(Bin::Band, text, owned);
    j.b.brif(grows, append, &[], fresh, &[]);
    j.b.switch_to_block(append);
    j.append(p[0], &parts);
    j.b.switch_to_block(fresh);
    j.fresh(&parts);
    j.b.switch_to_block(miss);
    let none = j.int(NONE);
    j.b.ret(&[none]);
}

/// A head and a payload.
type Word = [Value; 2];

impl Lower<'_, '_, '_> {
    /// Whether an addition of these registers joins texts, and whether it takes numbers too.
    pub(super) fn adds_texts(&self, x: u32, y: Option<u32>) -> Option<bool> {
        if !self.rules.has(Rules::ADD_TEXT) || self.cold() { return None; }
        let text = |r: u32| self.proven(r) == ir::Type::Text;
        let (left, right) = (text(x), y.is_some_and(text));
        let numbers = self.rules.has(Rules::ADD_FORMATS);
        (left && right || numbers && (left || right)).then_some(numbers)
    }

    /// What is in the slot of a register, or lent to it.
    pub(super) fn whole_word(&mut self, r: u32) -> Word {
        match self.loan(r) { Some((head, bits)) => [head, bits], None => [self.head(r), self.bits(MemKind::I64, r)] }
    }

    /// The word of a whole number.
    pub(super) fn whole_number(&mut self, bits: Value) -> Word { [self.b.iconst(Type::I64, i64::from(abi::INT)), bits] }

    /// How many own the text of the first operand `word`, all of which are at hand and give it up for the result in
    /// `dst`. 0 when somebody else may still read it, or when `dst` has something else to release.
    fn owners(&mut self, dst: u32, first: Option<u32>, word: Word) -> Value {
        let none = self.b.iconst(Type::I64, 0);
        let lent = self.overlay.as_ref().map(|o| o.lent.clone()).unwrap_or_default();
        let Some(first) = first else { return none };
        if first != dst && !self.ends.ends(self.pc, first as usize) { return none; }
        // The slot of a loan owns nothing.
        let (one, owns, held) = (self.b.iconst(Type::I64, 1), !lent.contains(&first), !lent.contains(&dst));
        let count = match (owns, held) {
            (false, false) => return none,
            (true, _) if first == dst => one,
            (true, false) => one,
            _ => {
                let own = [self.head(dst), self.bits(MemKind::I64, dst)];
                let same = own.into_iter().zip(word).map(|(x, y)| self.b.icmp(IntCC::Eq, x, y)).collect::<Vec<_>>();
                let same = self.all(&same);
                let two = self.b.iconst(Type::I64, 1 + i64::from(owns));
                let moved = match owns.then(|| self.tested_plain(dst)) {
                    None => none,
                    Some(None) => one,
                    Some(Some(plain)) => self.b.select(plain, one, none),
                };
                self.b.select(same, two, moved)
            }
        };
        let mut tests = vec![];
        for r in lent {
            if r == first || r == dst || self.ends.ends(self.pc, r as usize) { continue; }
            let other = self.bits(MemKind::I64, r);
            tests.push(self.b.icmp(IntCC::Ne, other, word[1]));
        }
        if tests.is_empty() { return count; }
        let alone = self.all(&tests);
        self.b.select(alone, count, none)
    }

    /// Take from `dst` what it has, for the caller to overwrite the whole word at once: what is left there may be
    /// released already. Control goes to `miss`, with nothing changed, where a loan could end with it.
    pub(super) fn give_way(&mut self, dst: u32, miss: Block) -> Result<(), String> {
        let lends = self.overlay.as_ref().is_some_and(|o| !o.lent.contains(&dst) && o.lent.iter().any(|&r| !self.ends.ends(self.pc, r as usize)));
        if !lends || self.known_plain(dst) { return self.replace(dst); }
        let at = self.b.iconst(Type::I64, i64::from(dst * abi::WORD_BYTES));
        let (slot, ready) = (self.b.binary(Bin::Iadd, self.base, at), self.b.create_block());
        direct::vacate(&mut self.b, slot, ready, miss);
        self.b.switch_to_block(ready);
        self.known.remove(&dst);
        Ok(())
    }

    /// `dst` becomes the text of these operands, of which `first` holds the first one. Control goes to `miss`, with
    /// nothing changed, for what takes the runtime.
    pub(super) fn join(&mut self, dst: u32, first: Option<u32>, parts: &[Word], numbers: bool, miss: Block) -> Result<(), String> {
        let (count, rules) = (parts.len(), self.rules);
        let id = super::super::helpers::JOIN + (count * 2 + usize::from(numbers)) as u32;
        let helper = self.build.reference(&mut self.b, &mut self.refs, id, signature(count), |build, sig| {
            let mut f = Function::new("join", sig.clone());
            let mut b = FunctionBuilder::new(&mut f);
            emit(&mut b, count, numbers, rules);
            b.finish();
            build.module.define_local(id, &f, &[], &[], 0, true)
        })?;
        let mut args = vec![self.owners(dst, first, parts[0])];
        args.extend(parts.iter().flatten());
        let made = self.b.call_fn(helper, &args)[0];
        let (none, appended) = (self.b.iconst(Type::I64, NONE), self.b.iconst(Type::I64, APPENDED));
        let some = self.b.icmp(IntCC::Ne, made, none);
        self.check(some, miss);
        let grown = self.b.icmp(IntCC::Eq, made, appended);
        let [behind, short, done] = std::array::from_fn(|_| self.b.create_block());
        self.b.brif(grown, behind, &[], short, &[]);
        self.b.switch_to_block(behind);
        if let Some(first) = first.filter(|&r| r != dst) {
            self.put_word(dst, parts[0][0], parts[0][1]);
            if self.overlay.as_ref().is_none_or(|o| !o.lent.contains(&first)) { self.put_word(first, none, none); }
        }
        self.b.jump(done, &[]);
        self.b.switch_to_block(short);
        self.give_way(dst, miss)?;
        let head = self.b.iconst(Type::I64, text_head(abi::SHORT, rules.units()));
        self.put_word(dst, head, made);
        self.b.jump(done, &[]);
        self.b.switch_to_block(done);
        self.known.remove(&dst);
        if let Some(first) = first { self.known.remove(&first); }
        Ok(())
    }

    /// [`Self::join`] of what these registers hold in the activation. `ask` does the rest.
    pub(super) fn join_or(&mut self, dst: u32, parts: &[u32], numbers: bool, ask: impl FnOnce(&mut Self) -> Result<(), String>) -> Result<(), String> {
        if self.cold() || self.overlay.is_some() || !(2..=MOST).contains(&parts.len()) { return ask(self); }
        let words: Vec<_> = parts.iter().map(|&r| self.whole_word(r)).collect();
        let miss = self.b.create_block();
        self.join(dst, Some(parts[0]), &words, numbers, miss)?;
        self.or(miss, ask)
    }
}

#[cfg(all(test, target_pointer_width = "64", target_endian = "little"))]
mod tests {
    use super::*;
    use crate::aot_abi::{BYTES, CODE_POINTS};
    use lumen_codegen::interp::{run, BufferEnv, Env};

    const ROOM: usize = 256;

    #[derive(Clone, Debug)]
    enum Given { Text(&'static str), Int(i64), Num(f64) }
    use Given::{Int, Num, Text};

    impl Given {
        fn shown(&self) -> String { match self { Text(s) => s.to_string(), Int(i) => i.to_string(), Num(n) => (n + 0.0).to_string() } }
    }

    fn rules(mode: u32, format: abi::NumberFormat) -> Rules { Rules(u128::from(mode) << 4 | (format as u128) << 8) }

    fn helper(count: usize, numbers: bool, rules: Rules) -> Function {
        let mut f = Function::new("join", signature(count));
        let mut b = FunctionBuilder::new(&mut f);
        emit(&mut b, count, numbers, rules);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        f
    }

    /// The text at `at`, with room for `room` bytes.
    fn lay(env: &mut BufferEnv, at: usize, text: &str, room: usize) {
        let hint = if text.is_ascii() { ASCII_HINT } else { 0 };
        for (offset, value) in [(STRONG_OFFSET, 1), (LEN_OFFSET, text.len() as u32), (CAP_OFFSET, room as u32 | hint), (HASH_OFFSET, 77)] {
            env.store((at + offset) as u64, 4, u64::from(value));
        }
        for (i, c) in text.bytes().enumerate() { env.store((at + DATA_OFFSET + i) as u64, 1, u64::from(c)); }
    }

    fn field(env: &mut BufferEnv, at: usize, offset: usize) -> u32 { env.load((at + offset) as u64, 4) as u32 }

    fn text_at(env: &mut BufferEnv, at: usize) -> String {
        let n = field(env, at, LEN_OFFSET) as usize;
        String::from_utf8(env.mem[at + DATA_OFFSET..at + DATA_OFFSET + n].to_vec()).unwrap()
    }

    /// Each operand has `ROOM` bytes of memory. The first one is as long as a text that lies there, or joins as it is.
    fn join(mode: u32, first: Option<(&str, usize)>, owners: u64, parts: &[Given]) -> (i64, BufferEnv) {
        let mut env = BufferEnv { mem: vec![0xaa; ROOM * (parts.len() + 1)] };
        let mut args = vec![owners];
        if let Some((text, room)) = first {
            lay(&mut env, 0, text, room);
            args.extend([text_head(abi::TEXT, mode) as u64, 0]);
        }
        for (n, part) in parts.iter().enumerate() {
            args.extend(match part {
                Text(s) => match abi::Word::short(mode, s.as_bytes()) {
                    Some(w) => [u64::from(w.tag) | u64::from(w.aux) << 32, w.bits],
                    None => {
                        lay(&mut env, ROOM * (n + 1), s, s.len());
                        // A hint of the name is no part of the text.
                        [text_head(abi::TEXT, mode) as u64 | 5 << (32 + abi::TEXT_NAME_SHIFT), (ROOM * (n + 1)) as u64]
                    }
                },
                Int(i) => [u64::from(abi::INT), *i as u64],
                Num(v) => [u64::from(abi::NUM), v.to_bits()],
            });
        }
        let f = helper(args.len() / 2, true, rules(mode, abi::NumberFormat::Shortest));
        (run(&f, &mut env, &args).unwrap()[0] as i64, env)
    }

    const NUMBERS: [i64; 27] = [0, 1, -1, 7, 9, 10, -10, 12, 99, 100, 101, 999, 1000, -4096, 9999, 10_000, 12_345, 99_999, 100_000, 999_999, 1_000_000,
        -1_234_567, 9_999_999, -9_999_999, 10_000_000, 12_345_678, 99_999_999];

    #[test]
    fn short_results_are_words() {
        let mut cases: Vec<Vec<Given>> = NUMBERS.iter().flat_map(|&n| [vec![Int(n), Text("")], vec![Text("a"), Num(n as f64)], vec![Num(n as f64), Text("é")]]).collect();
        cases.extend([vec![Text(""), Text("")], vec![Text("abc"), Text("defg")], vec![Text("abcd"), Text("efgh")], vec![Num(-0.0), Text("x")],
            vec![Text("a"), Int(1), Text("b"), Num(2.0)], vec![Text("x"), Text("not as short")], vec![Int(3), Int(4), Int(5)]]);
        for mode in [UTF16, CODE_POINTS] {
            for parts in &cases {
                let expected: String = parts.iter().map(Given::shown).collect();
                let expected = abi::Word::short(mode, expected.as_bytes()).map_or(NONE, |w| w.bits as i64);
                assert_eq!(join(mode, None, 0, parts).0, expected, "{parts:?}");
            }
        }
        assert_eq!(join(BYTES, None, 0, &[Int(1), Text("b")]).0, abi::Word::short(BYTES, b"1b").unwrap().bits as i64);
    }

    #[test]
    fn a_text_with_room_grows_in_place() {
        let long = "sixty-four characters are the most that are copied without a call";
        let mut cases: Vec<Vec<Given>> = NUMBERS.iter().map(|&n| vec![Num(n as f64)]).collect();
        cases.extend([vec![Text("")], vec![Text("eight ch")], vec![Text("nine char")], vec![Text("sixteen characte")], vec![Text("seventeen charact")],
            vec![Text(&long[..64])], vec![Text("word "), Int(1234), Text(", and more of it"), Int(-5)], vec![Text("é"), Text("x")], vec![Text("longer, with é")]]);
        for parts in &cases {
            let (first, room) = ("the first", 160);
            for owners in [1, 2] {
                let mut before = join(UTF16, Some((first, room)), 3, parts);
                assert_eq!((before.0, text_at(&mut before.1, 0).as_str(), field(&mut before.1, 0, HASH_OFFSET)), (NONE, first, 77));
                let (made, mut env) = join(UTF16, Some((first, room)), owners, parts);
                if owners == 2 { assert_eq!(made, NONE); continue; }
                let expected = parts.iter().fold(first.to_string(), |all, p| all + &p.shown());
                assert_eq!((made, text_at(&mut env, 0)), (APPENDED, expected.clone()), "{parts:?}");
                let hint = if expected.is_ascii() { ASCII_HINT } else { 0 };
                assert_eq!([STRONG_OFFSET, CAP_OFFSET, HASH_OFFSET].map(|at| field(&mut env, 0, at)), [1, room as u32 | hint, 0]);
            }
        }
        assert_eq!(join(UTF16, Some(("the first", 160)), 1, &[Text(long)]).0, NONE);
    }

    #[test]
    fn nothing_changes_where_the_runtime_has_to_join() {
        let first = "the first";
        for (room, parts) in [
            (16, vec![Text("abc")]), (17, vec![Text("eight ch"), Text("a")]), (9, vec![Int(1)]), (160, vec![Num(0.5)]), (160, vec![Num(f64::NAN)]),
            (160, vec![Num(f64::INFINITY)]), (160, vec![Int(100_000_000)]), (160, vec![Int(-10_000_000)]), (160, vec![Text("a"), Int(i64::MIN)]),
            (160, vec![Text("\u{10fc00}")]), (160, vec![Text("\u{10fc00} and more")]),
        ] {
            let (made, mut env) = join(UTF16, Some((first, room)), 1, &parts);
            assert_eq!((made, text_at(&mut env, 0).as_str(), field(&mut env, 0, HASH_OFFSET)), (NONE, first, 77), "{parts:?}");
        }
        let mut env = BufferEnv { mem: vec![] };
        let short = |mode, s: &[u8]| { let w = abi::Word::short(mode, s).unwrap(); [u64::from(w.tag) | u64::from(w.aux) << 32, w.bits] };
        let mut ask = |numbers, format, x: [u64; 2], y: [u64; 2]| run(&helper(2, numbers, rules(UTF16, format)), &mut env, &[0, x[0], x[1], y[0], y[1]]).unwrap()[0] as i64;
        let (a, one, zero) = (short(UTF16, b"a"), [u64::from(abi::NUM), 1f64.to_bits()], [u64::from(abi::NUM), (-0f64).to_bits()]);
        let (shortest, plain) = (abi::NumberFormat::Shortest, abi::NumberFormat::Plain);
        assert_ne!(ask(true, shortest, a, one), NONE);
        assert_ne!(ask(true, plain, a, one), NONE);
        assert_ne!(ask(true, shortest, a, zero), NONE);
        assert_eq!(ask(true, plain, a, zero), NONE);
        assert_eq!(ask(false, shortest, a, one), NONE);
        assert_eq!(ask(true, abi::NumberFormat::Repr, a, one), NONE);
        for other in [short(BYTES, b"a"), [a[0] | u64::from(abi::TEXT_SYMBOL) << 32, a[1]], [u64::from(abi::NIL), 0], [u64::from(abi::REF), 64]] {
            assert_eq!([ask(true, shortest, a, other), ask(true, shortest, other, a)], [NONE; 2]);
        }
    }
}
