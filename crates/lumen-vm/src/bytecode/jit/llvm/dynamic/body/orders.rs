//! The order of two texts whose bytes are at hand, found without the runtime.
use super::*;
use crate::aot_abi::BYTES;
use crate::string::{CAP_OFFSET, CONS, DATA_OFFSET, LEN_OFFSET, VIEW};
use lumen_codegen::Signature;

const ORDER: u32 = super::super::helpers::ORDER;

/// What the helper gives. Nothing of it when the runtime has to look.
const LESS: u32 = 1;
const EQUAL: u32 = 2;
const GREATER: u32 = 4;
/// The texts differ first in characters whose order their bytes do not tell.
const OTHER: u32 = 8;

/// `(head, bits, head, bits)` of two words.
fn signature() -> Signature { Signature::new(vec![Type::I64; 4], vec![Type::I32]) }

/// The answers with which a comparison holds, and those that decide it.
fn holds(op: Compare) -> Option<(u32, u32)> {
    let order = LESS | EQUAL | GREATER;
    Some(match op {
        Compare::Lt => (LESS, order),
        Compare::Le => (LESS | EQUAL, order),
        Compare::Gt => (GREATER, order),
        Compare::Ge => (GREATER | EQUAL, order),
        Compare::Eq | Compare::Strict => (EQUAL, order | OTHER),
        Compare::Ne => (LESS | GREATER | OTHER, order | OTHER),
        Compare::Same => return None,
    })
}

impl Lower<'_, '_, '_> {
    /// Whether a comparison of these registers is expected to need the order of texts.
    fn orders_texts(&self, op: Compare, x: u32, y: u32) -> bool {
        !matches!(op, Compare::Eq | Compare::Ne | Compare::Strict | Compare::Same) && self.build.types.get(self.unit as usize)
            .is_some_and(|t| [x, y].into_iter().any(|r| t.expected(self.pc, r as usize) == ir::Type::Text))
    }

    /// Compare what two registers hold as far as that needs no service. The truth goes to the block that this gives.
    pub(super) fn compare_quick(&mut self, op: Compare, x: u32, y: u32) -> Result<Option<Block>, String> {
        if self.orders_texts(op, x, y) {
            let out = self.compare_texts(op, x, y, None)?;
            let Some(other) = self.compare_scalars(op, x, y) else { return Ok(out) };
            let Some(out) = out else { return Ok(Some(other)) };
            let (next, truth) = (self.b.current_block().ok_or("no current block")?, self.b.block_params(other)[0]);
            self.b.switch_to_block(other);
            self.b.jump(out, &[truth]);
            self.b.switch_to_block(next);
            return Ok(Some(out));
        }
        let out = self.compare_scalars(op, x, y);
        self.compare_texts(op, x, y, out)
    }

    /// Compare two registers that can hold texts. The truth goes to the block that this gives, `out` if there is one.
    /// Control goes on for whatever else they hold.
    fn compare_texts(&mut self, op: Compare, x: u32, y: u32, out: Option<Block>) -> Result<Option<Block>, String> {
        let types = self.build.types.get(self.unit as usize);
        let text = |r: u32| self.tag_of(r).is_none_or(|t| t == abi::SHORT)
            && types.is_none_or(|t| matches!(t.expected(self.pc, r as usize), ir::Type::Any | ir::Type::Text));
        if self.cold() || op == Compare::Same || !text(x) || !text(y) { return Ok(out); }
        let out = match out { Some(out) => out, None => self.status_block() };
        let next = self.b.create_block();
        let truth = self.text_order(op, x, y, next)?;
        self.b.jump(out, &[truth]);
        self.b.switch_to_block(next);
        Ok(Some(out))
    }

    /// The truth of a comparison of two texts. Goes to `miss` when the runtime has to look.
    pub(super) fn text_order(&mut self, op: Compare, x: u32, y: u32, miss: Block) -> Result<Value, String> {
        let (yes, decided) = holds(op).ok_or("a comparison that is not one of texts")?;
        let rules = self.rules;
        let order = self.build.reference(&mut self.b, &mut self.refs, ORDER, signature(), |build, sig| {
            let mut f = Function::new("order", sig.clone());
            let mut b = FunctionBuilder::new(&mut f);
            emit_order(&mut b, rules.units());
            b.finish();
            build.module.define_local(ORDER, &f, &[], &[], 0, true)
        })?;
        let mut words = Vec::new();
        for r in [x, y] {
            let (head, bits) = match self.loan(r) { Some(word) => word, None => (self.head(r), self.bits(MemKind::I64, r)) };
            words.extend([head, bits]);
        }
        let answer = self.b.call_fn(order, &words)[0];
        let decided = self.int(decided);
        let some = self.b.binary(Bin::Band, answer, decided);
        self.check(some, miss);
        let yes = self.int(yes);
        let truth = self.b.binary(Bin::Band, answer, yes);
        Ok(emit::int_truth(&mut self.b, truth))
    }
}

fn emit_order(b: &mut FunctionBuilder<'_>, mode: u32) {
    use Type::{I32, I64};
    let entry = b.create_entry_block();
    let p = b.block_params(entry).to_vec();
    let (left, a, right, c) = (p[0], p[1], p[2], p[3]);
    let (less, greater, eight) = (b.iconst(I32, i64::from(LESS)), b.iconst(I32, i64::from(GREATER)), b.iconst(I64, 8));
    let [shorts, open, mixed, longs, again, more, last, lengths, differ, bytes, unknown, equal, prefix] = std::array::from_fn(|_| b.create_block());
    let ret = |b: &mut FunctionBuilder<'_>, answer: u32| {
        let answer = b.iconst(I32, i64::from(answer));
        b.ret(&[answer]);
    };
    let is = |b: &mut FunctionBuilder<'_>, head: Value, tag: u32| {
        let flags = b.iconst(I64, (i64::from(abi::TEXT_MODE | abi::TEXT_SYMBOL) << 32) | i64::from(u32::MAX));
        let head = b.binary(Bin::Band, head, flags);
        let wanted = b.iconst(I64, i64::from(mode & abi::TEXT_MODE) << 32 | i64::from(tag));
        b.icmp(IntCC::Eq, head, wanted)
    };
    let (short_a, short_c) = (is(b, left, abi::SHORT), is(b, right, abi::SHORT));
    let both = b.binary(Bin::Band, short_a, short_c);
    b.brif(both, shorts, &[], open, &[]);

    // The length is above the bytes of a text in its word, so it decides last.
    b.switch_to_block(shorts);
    let same = b.icmp(IntCC::Eq, a, c);
    b.brif(same, equal, &[], differ, &[a, c]);

    b.switch_to_block(open);
    let (long_a, long_c) = (is(b, left, abi::TEXT), is(b, right, abi::TEXT));
    let both = b.binary(Bin::Band, long_a, long_c);
    b.brif(both, longs, &[], mixed, &[]);

    let flat = |b: &mut FunctionBuilder<'_>, caps: Value| {
        let elsewhere = b.iconst(I32, i64::from(CONS | VIEW));
        let elsewhere = b.binary(Bin::Band, caps, elsewhere);
        let flat = b.unary(UnaryOp::Eqz, elsewhere);
        b.guard(flat, unknown);
    };
    b.switch_to_block(mixed);
    let one = b.binary(Bin::Band, long_a, short_c);
    let other = b.binary(Bin::Band, short_a, long_c);
    let texts = b.binary(Bin::Bor, one, other);
    b.guard(texts, unknown);
    let long = b.select(long_a, a, c);
    let short = b.select(long_a, c, a);
    let cap = b.load(MemKind::I32, long, CAP_OFFSET as i32);
    flat(b, cap);
    let n = b.load(MemKind::I64U32, long, LEN_OFFSET as i32);
    let whole = b.icmp(IntCC::Uge, n, eight);
    b.guard(whole, unknown);
    let mask = b.iconst(I64, (1 << 56) - 1);
    let short = b.binary(Bin::Band, short, mask);
    let word = b.load(MemKind::I64, long, DATA_OFFSET as i32);
    let (x, y) = (b.select(long_a, word, short), b.select(long_a, short, word));
    let same = b.icmp(IntCC::Eq, x, y);
    b.brif(same, prefix, &[], differ, &[x, y]);

    b.switch_to_block(prefix);
    let answer = b.select(long_a, greater, less);
    b.ret(&[answer]);

    b.switch_to_block(longs);
    let same = b.icmp(IntCC::Eq, a, c);
    let apart = b.create_block();
    b.brif(same, equal, &[], apart, &[]);
    b.switch_to_block(apart);
    let caps = [a, c].map(|text| b.load(MemKind::I32, text, CAP_OFFSET as i32));
    let caps = b.binary(Bin::Bor, caps[0], caps[1]);
    flat(b, caps);
    let [m, n] = [a, c].map(|text| b.load(MemKind::I64U32, text, LEN_OFFSET as i32));
    let fewer = b.icmp(IntCC::Ult, m, n);
    let least = b.select(fewer, m, n);
    let whole = b.icmp(IntCC::Uge, least, eight);
    b.guard(whole, unknown);
    let tail = b.binary(Bin::Isub, least, eight);
    let zero = b.iconst(I64, 0);
    let words = |b: &mut FunctionBuilder<'_>, at: Value, next: Block| {
        let [x, y] = [a, c].map(|text| {
            let from = b.binary(Bin::Iadd, text, at);
            b.load(MemKind::I64, from, DATA_OFFSET as i32)
        });
        let same = b.icmp(IntCC::Eq, x, y);
        b.brif(same, next, &[], differ, &[x, y]);
        b.switch_to_block(next);
    };
    b.jump(again, &[zero]);
    let at = b.append_block_param(again, I64);
    b.switch_to_block(again);
    words(b, at, more);
    let next = b.binary(Bin::Iadd, at, eight);
    let within = b.icmp(IntCC::Ult, next, tail);
    b.brif(within, again, &[next], last, &[]);
    // The last word can repeat what was compared.
    b.switch_to_block(last);
    words(b, tail, lengths);
    let same = b.icmp(IntCC::Eq, m, n);
    let by_length = b.create_block();
    b.brif(same, equal, &[], by_length, &[]);
    b.switch_to_block(by_length);
    let answer = b.select(fewer, less, greater);
    b.ret(&[answer]);

    let (x, y) = (b.append_block_param(differ, I64), b.append_block_param(differ, I64));
    b.switch_to_block(differ);
    let different = b.binary(Bin::Bxor, x, y);
    let bit = b.unary(UnaryOp::Ctz, different);
    let start = b.iconst(I64, 56);
    let at = b.binary(Bin::Band, bit, start);
    let byte = b.iconst(I64, 0xff);
    let [x, y] = [x, y].map(|word| {
        let low = b.binary(Bin::Ushr, word, at);
        b.binary(Bin::Band, low, byte)
    });
    if mode != BYTES {
        // An ASCII character comes before every other one, in bytes and in units.
        let either = b.binary(Bin::Band, x, y);
        let limit = b.iconst(I64, 0x80);
        let ascii = b.icmp(IntCC::Ult, either, limit);
        b.guard(ascii, bytes);
    }
    let less_first = b.icmp(IntCC::Ult, x, y);
    let answer = b.select(less_first, less, greater);
    b.ret(&[answer]);

    if mode != BYTES {
        b.switch_to_block(bytes);
        ret(b, OTHER);
    }
    b.switch_to_block(equal);
    ret(b, EQUAL);
    b.switch_to_block(unknown);
    ret(b, 0);
}

#[cfg(all(test, target_pointer_width = "64", target_endian = "little"))]
mod tests {
    use super::*;
    use crate::aot_abi::{CODE_POINTS, UTF16};
    use lumen_codegen::interp::{run, BufferEnv, Env};

    /// A word with the text, which lies at `at` in `env` when it does not fit in the word.
    fn word(env: &mut BufferEnv, at: u64, mode: u32, text: &[u8], cap: u32) -> [u64; 2] {
        if let Some(w) = abi::Word::short(mode, text) { return [u64::from(w.tag) | u64::from(w.aux) << 32, w.bits]; }
        env.store(at + LEN_OFFSET as u64, 4, text.len() as u64);
        env.store(at + CAP_OFFSET as u64, 4, u64::from(text.len() as u32 | cap));
        for (i, c) in text.iter().enumerate() { env.store(at + (DATA_OFFSET + i) as u64, 1, u64::from(*c)); }
        // A hint of the name is no part of the text.
        [u64::from(abi::TEXT) | u64::from(mode | 5 << abi::TEXT_NAME_SHIFT) << 32, at]
    }

    fn helper(mode: u32) -> Function {
        let mut f = Function::new("order", signature());
        let mut b = FunctionBuilder::new(&mut f);
        emit_order(&mut b, mode);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        f
    }

    #[test]
    fn texts_have_the_order_of_their_bytes() {
        let texts: Vec<Vec<u8>> = ["", "a", "a\0", "ab", "abcdefg", "abcdefgh", "abcdefg\0", "abcdefgi", "abcdefghijklmnop", "abcdefghijklmnoq",
            "abcdefghijklmnopq", "abcdefghijklmnopqrstuvwxyz", "abcdefghijklmnopqrstuvwxyy", "abcdefghijXlmnopqrstuvwxyz", "é", "abcdefghé"]
            .iter().map(|t| t.as_bytes().to_vec()).collect();
        for mode in [BYTES, UTF16, CODE_POINTS] {
            let f = helper(mode);
            for x in &texts {
                for y in &texts {
                    let mut env = BufferEnv { mem: vec![0xaa; 256] };
                    let args = [word(&mut env, 0, mode, x, 0), word(&mut env, 128, mode, y, 0)].concat();
                    let expected = match x.cmp(y) { std::cmp::Ordering::Less => LESS, std::cmp::Ordering::Equal => EQUAL, _ => GREATER };
                    assert_eq!(run(&f, &mut env, &args).unwrap(), [u64::from(expected)], "{x:?} {y:?}");
                }
            }
        }
    }

    #[test]
    fn the_runtime_orders_what_bytes_do_not_tell() {
        let order = |mode, [x, y]: [&str; 2], caps: [u32; 2]| {
            let mut env = BufferEnv { mem: vec![0; 256] };
            let args = [word(&mut env, 0, mode, x.as_bytes(), caps[0]), word(&mut env, 128, mode, y.as_bytes(), caps[1])].concat();
            run(&helper(mode), &mut env, &args).unwrap()[0] as u32
        };
        for texts in [["é", "ü"], ["long enough é", "long enough ü"], ["\u{10000}", "\u{ffff}"]] {
            assert_eq!(order(UTF16, texts, [0; 2]), OTHER);
            assert!(order(BYTES, texts, [0; 2]) & (LESS | GREATER) != 0);
        }
        for caps in [[VIEW, 0], [0, CONS]] {
            assert_eq!(order(UTF16, ["not at hand", "here it is"], caps), 0);
            assert_eq!(order(UTF16, ["not at hand", "short"][..].try_into().unwrap(), [caps[0] | caps[1], 0]), 0);
        }
        let f = helper(UTF16);
        let [tag, bits] = word(&mut BufferEnv { mem: vec![] }, 0, UTF16, b"a", 0);
        let number = [u64::from(abi::NUM), 1f64.to_bits()];
        let symbol = [tag | u64::from(abi::TEXT_SYMBOL) << 32, bits];
        for other in [number, symbol, [tag ^ u64::from(UTF16 ^ BYTES) << 32, bits]] {
            for args in [[tag, bits, other[0], other[1]], [other[0], other[1], tag, bits]] {
                assert_eq!(run(&f, &mut BufferEnv { mem: vec![] }, &args).unwrap(), [0]);
            }
        }
    }
}
