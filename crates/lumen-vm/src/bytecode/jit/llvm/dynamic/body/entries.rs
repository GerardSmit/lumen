//! The entries of maps and sets, found without the runtime: for a key that is an integer or an object through the
//! [`abi::Index`], and for a text where one was found lately, see [`abi::CallStack::places`].
use super::{abi, emit, Build, FuncRef, Refs, Bin, Block, Function, FunctionBuilder, IntCC, Lower, MemKind, Type, Value};
use crate::ir;
use lumen_codegen::{Signature, UnaryOp};
use std::mem::offset_of;

const FIND_ENTRY: u32 = super::super::helpers::FIND_ENTRY;
const NEAR_ENTRY: u32 = super::super::helpers::NEAR_ENTRY;

/// `(stack, view, bits, tag)`: the address of the value of the entry whose key is the word `(tag, bits)`, that of
/// [`abi::CallStack::absent`] without one, and zero for an accessor.
fn signature() -> Signature { Signature::new(vec![Type::I64, Type::I64, Type::I64, Type::I32], vec![Type::I64]) }

fn finder(build: &mut Build<'_>, b: &mut FunctionBuilder<'_>, refs: &mut Refs) -> Result<FuncRef, String> {
    build.reference(b, refs, FIND_ENTRY, signature(), |build, sig| {
        let mut f = Function::new("find_entry", sig.clone());
        let mut b = FunctionBuilder::new(&mut f);
        emit_find(&mut b);
        b.finish();
        build.module.define_local(FIND_ENTRY, &f, &[0, 1], &[], 0, false)
    })
}

impl Lower<'_, '_, '_> {
    /// The address of the value that the map or set of `kinds` in the register `on` has for the integer `key`, or that
    /// of [`abi::CallStack::absent`], and the latter. Goes to `miss` when the runtime has to look.
    pub(super) fn find_entry(&mut self, on: u32, kinds: ir::Kinds, key: Value, miss: Block) -> Result<(Value, Value), String> {
        let find = finder(self.build, &mut self.b, &mut self.refs)?;
        let (stack, _, view) = self.ready_table(on, kinds, miss)?;
        let integer = self.int(abi::INT);
        let found = self.b.call_fn(find, &[stack, view, key, integer])[0];
        let zero = self.b.iconst(Type::I64, 0);
        let known = self.b.icmp(IntCC::Ne, found, zero);
        self.check(known, miss);
        let absent = absent(&mut self.b, stack);
        Ok((found, absent))
    }

    /// The call stack, and the address and the view of the map or set of `kinds` in the register `on`, whose entries alone
    /// tell what the library finds. Goes to `miss` for anything else.
    fn ready_table(&mut self, on: u32, kinds: ir::Kinds, miss: Block) -> Result<(Value, Value, Value), String> {
        let object = self.object(on, miss);
        let view = self.b.load(MemKind::I64, object, abi::VIEW_OFFSET as i32);
        self.even(view, true, miss);
        let stack = self.b.load(MemKind::I64, self.ctx, 0);
        let own = self.b.load(MemKind::I32, view, offset_of!(abi::Direct, own_native) as i32);
        let mut ready = None;
        for (i, _) in [abi::ON_MAP, abi::ON_SET].into_iter().enumerate().filter(|&(_, kind)| kinds.has(kind)) {
            let token = self.b.load(MemKind::I32, stack, (offset_of!(abi::CallStack, ready) + 4 * i) as i32);
            let same = self.b.icmp(IntCC::Eq, own, token);
            ready = Some(match ready { Some(other) => self.b.binary(Bin::Bor, other, same), None => same });
        }
        let ready = ready.ok_or("neither a map nor a set")?;
        self.check(ready, miss);
        Ok((stack, object, view))
    }

    /// The address of the value that the map or set of `kinds` in the register `on` has for the object in the register
    /// `key`, or for a text that was found lately. Goes to `miss` when the runtime has to look.
    pub(super) fn near_entry(&mut self, on: u32, kinds: ir::Kinds, key: u32, miss: Block) -> Result<Value, String> {
        let sig = Signature::new(vec![Type::I64, Type::I64, Type::I64, Type::I32, Type::I64], vec![Type::I64]);
        let near = self.build.reference(&mut self.b, &mut self.refs, NEAR_ENTRY, sig, |build, sig| {
            let mut f = Function::new("near_entry", sig.clone());
            let mut b = FunctionBuilder::new(&mut f);
            let find = finder(build, &mut b, &mut Refs::new())?;
            emit_near(&mut b, find);
            b.finish();
            build.module.define_local(NEAR_ENTRY, &f, &[0, 1, 2], &[], 0, false)
        })?;
        let (tag, least) = (self.tag(key), self.int(abi::SHORT));
        let kept = self.b.icmp(IntCC::Uge, tag, least);
        self.check(kept, miss);
        let (stack, object, view) = self.ready_table(on, kinds, miss)?;
        let bits = self.bits(MemKind::I64, key);
        let found = self.b.call_fn(near, &[stack, object, view, tag, bits])[0];
        let zero = self.b.iconst(Type::I64, 0);
        let known = self.b.icmp(IntCC::Ne, found, zero);
        self.check(known, miss);
        Ok(found)
    }

    /// Give the entry of the map in `on` for the integer `key` the value in the register `src`. Goes to `miss`, with
    /// nothing changed, without such an entry.
    pub(super) fn replace_entry(&mut self, on: u32, key: Value, src: u32, miss: Block) -> Result<(), String> {
        let (at, absent) = self.find_entry(on, ir::Kinds::of(&[abi::ON_MAP]), key, miss)?;
        let there = self.b.icmp(IntCC::Ne, at, absent);
        self.check(there, miss);
        self.replace_word(src, at, miss)
    }
}

/// Continues when `n`, which is what a double converts to, is an integer as a key, too, see [`abi::EXACT`].
pub(super) fn integer_key(b: &mut FunctionBuilder<'_>, n: Value, other: Block) {
    let (most, span) = (b.iconst(Type::I64, abi::EXACT - 1), b.iconst(Type::I64, 2 * (abi::EXACT - 1)));
    let above = b.binary(Bin::Iadd, n, most);
    let exact = b.icmp(IntCC::Ule, above, span);
    b.guard(exact, other);
}

fn absent(b: &mut FunctionBuilder<'_>, stack: Value) -> Value {
    let offset = b.iconst(Type::I64, offset_of!(abi::CallStack, absent) as i64);
    b.binary(Bin::Iadd, stack, offset)
}

/// The address of the value of the entry that the table with the address `object` and this view had lately for the word
/// `(tag, bits)`, which is the word that a table keeps of such a key. Goes to `other` when it is at neither of its two
/// places, and for an accessor.
pub(super) fn near(b: &mut FunctionBuilder<'_>, stack: Value, (object, view): (Value, Value), (tag, bits): (Value, Value), other: Block) -> Value {
    use Type::{I32, I64};
    let mixed = b.binary(Bin::Bxor, object, bits);
    let factor = b.iconst(I64, abi::KEY_FACTOR as i64);
    let mixed = b.binary(Bin::Imul, mixed, factor);
    let rest = b.iconst(I64, i64::from(u64::BITS - abi::PLACE_BITS));
    let first = b.binary(Bin::Ushr, mixed, rest);
    let places = b.load(MemKind::I64, stack, offset_of!(abi::CallStack, places) as i32);
    let walk = |b: &mut FunctionBuilder<'_>, at: usize| b.load(MemKind::I64U32, stack, (offset_of!(abi::CallStack, walk) + at) as i32);
    let offset = walk(b, offset_of!(abi::Walk, table));
    let table = b.binary(Bin::Iadd, view, offset);
    let table = b.load(MemKind::I64, table, 0);
    let zero = b.iconst(I64, 0);
    let any = b.icmp(IntCC::Ne, table, zero);
    b.guard(any, other);
    let offset = walk(b, offset_of!(abi::Walk, count));
    let count = b.binary(Bin::Iadd, table, offset);
    let count = b.load(MemKind::I64, count, 0);
    let entries = b.load(MemKind::I64, table, offset_of!(abi::Index, entries) as i32);
    let [look, read, again, found] = std::array::from_fn(|_| b.create_block());
    let (place, wrong) = (b.append_block_param(look, I64), b.append_block_param(again, I64));
    b.jump(look, &[first]);
    b.switch_to_block(again);
    let one = b.iconst(I64, 1);
    let second = b.binary(Bin::Bxor, first, one);
    let more = b.icmp(IntCC::Eq, wrong, first);
    b.brif(more, look, &[second], other, &[]);

    b.switch_to_block(look);
    let position = b.scaled_addr(places, place, 4);
    let position = b.load(MemKind::I64U32, position, 0);
    let inside = b.icmp(IntCC::Ult, position, count);
    b.brif(inside, read, &[], again, &[place]);
    b.switch_to_block(read);
    let entry = b.scaled_addr(entries, position, i64::from(abi::ENTRY_BYTES));
    let state = b.load(MemKind::I64, entry, 0);
    let gone = b.iconst(I64, abi::ENTRY_GONE as i64);
    let held = b.load(MemKind::I64, entry, (abi::ENTRY_KEY + abi::BITS_OFFSET) as i32);
    let held_tag = b.load(MemKind::I32, entry, (abi::ENTRY_KEY + abi::TAG_OFFSET) as i32);
    let kind = b.load(MemKind::I32, entry, abi::ENTRY_KIND as i32);
    let plain = b.iconst(I32, 0);
    let tests = [
        b.icmp(IntCC::Ult, state, gone), b.icmp(IntCC::Eq, held, bits), b.icmp(IntCC::Eq, held_tag, tag), b.icmp(IntCC::Eq, kind, plain),
    ];
    let same = emit::all(b, &tests);
    b.brif(same, found, &[], again, &[place]);
    b.switch_to_block(found);
    let offset = b.iconst(I64, i64::from(abi::ENTRY_VALUE));
    b.binary(Bin::Iadd, entry, offset)
}

/// `(stack, object, view, tag, bits)`: what [`near`] gives for a text and what `find` gives for an object, or zero
/// where there is no such entry.
fn emit_near(b: &mut FunctionBuilder<'_>, find: FuncRef) {
    let entry = b.create_entry_block();
    let p = b.block_params(entry).to_vec();
    let [text, object, there, other] = std::array::from_fn(|_| b.create_block());
    let kind = b.iconst(Type::I32, i64::from(abi::REF));
    let is_object = b.icmp(IntCC::Eq, p[3], kind);
    b.brif(is_object, object, &[], text, &[]);
    b.switch_to_block(object);
    let at = b.call_fn(find, &[p[0], p[2], p[4], p[3]])[0];
    let none = absent(b, p[0]);
    let any = b.icmp(IntCC::Ne, at, none);
    b.brif(any, there, &[], other, &[]);
    b.switch_to_block(there);
    b.ret(&[at]);
    b.switch_to_block(text);
    let at = near(b, p[0], (p[1], p[2]), (p[3], p[4]), other);
    b.ret(&[at]);
    b.switch_to_block(other);
    let zero = b.iconst(Type::I64, 0);
    b.ret(&[zero]);
}

fn emit_find(b: &mut FunctionBuilder<'_>) {
    use Type::{I32, I64};
    let entry = b.create_entry_block();
    let p = b.block_params(entry).to_vec();
    let (stack, view, key, tag) = (p[0], p[1], p[2], p[3]);
    let [some, few, look, turn, group, marks, candidate, wrong, last, further, found, none, value, accessor] = std::array::from_fn(|_| b.create_block());
    let walk = |at: usize| (offset_of!(abi::CallStack, walk) + at) as i32;
    let zero = b.iconst(I64, 0);
    let one = b.iconst(I64, 1);
    let offset = b.load(MemKind::I64U32, stack, walk(offset_of!(abi::Walk, table)));
    let place = b.binary(Bin::Iadd, view, offset);
    let own = b.load(MemKind::I64, place, 0);
    let any = b.icmp(IntCC::Ne, own, zero);
    b.brif(any, some, &[], none, &[]);

    b.switch_to_block(some);
    let [groups, mask, entries] = [offset_of!(abi::Index, groups), offset_of!(abi::Index, mask), offset_of!(abi::Index, entries)]
        .map(|at| b.load(MemKind::I64, own, at as i32));
    let (factor, half) = (b.iconst(I64, abi::KEY_FACTOR as i64), b.iconst(I64, 32));
    let product = b.binary(Bin::Imul, key, factor);
    let high = b.binary(Bin::Ushr, product, half);
    let mixed = b.binary(Bin::Bxor, product, high);
    let kept = b.iconst(I64, (abi::ENTRY_GONE - 1) as i64);
    let hash = b.binary(Bin::Band, mixed, kept);
    let (three, seven) = (b.iconst(I64, 3), b.iconst(I64, 7));
    let first = b.binary(Bin::Ushr, hash, three);
    let first = b.binary(Bin::Band, first, mask);
    let [lows, tops] = [0x0101_0101_0101_0101_u64, 0x8080_8080_8080_8080].map(|n| b.iconst(I64, n as i64));
    let (above, byte) = (b.iconst(I64, 55), b.iconst(I64, 0x7f));
    let mark = b.binary(Bin::Ushr, hash, above);
    let mark = b.binary(Bin::Band, mark, byte);
    let pattern = b.binary(Bin::Imul, mark, lows);
    let at = b.append_block_param(found, I64);
    let (n, stride) = (b.append_block_param(group, I64), b.append_block_param(group, I64));
    let indexed = b.icmp(IntCC::Ne, groups, zero);
    b.brif(indexed, group, &[first, zero], few, &[]);

    // An entry that is gone has no hash.
    let same = |b: &mut FunctionBuilder<'_>, at: Value| {
        let held = b.load(MemKind::I64, at, 0);
        let kind = b.load(MemKind::I32, at, (abi::ENTRY_KEY + abi::TAG_OFFSET) as i32);
        let bits = b.load(MemKind::I64, at, (abi::ENTRY_KEY + abi::BITS_OFFSET) as i32);
        let tests = [b.icmp(IntCC::Eq, held, hash), b.icmp(IntCC::Eq, bits, key), b.icmp(IntCC::Eq, kind, tag)];
        emit::all(b, &tests)
    };
    b.switch_to_block(few);
    let offset = b.load(MemKind::I64U32, stack, walk(offset_of!(abi::Walk, count)));
    let place = b.binary(Bin::Iadd, own, offset);
    let count = b.load(MemKind::I64, place, 0);
    let end = b.scaled_addr(entries, count, i64::from(abi::ENTRY_BYTES));
    let here = b.append_block_param(look, I64);
    b.jump(look, &[entries]);
    b.switch_to_block(look);
    let more = b.icmp(IntCC::Ne, here, end);
    b.brif(more, turn, &[], none, &[]);
    b.switch_to_block(turn);
    let hit = same(b, here);
    let size = b.iconst(I64, i64::from(abi::ENTRY_BYTES));
    let after = b.binary(Bin::Iadd, here, size);
    b.brif(hit, found, &[here], look, &[after]);

    b.switch_to_block(group);
    let base = b.scaled_addr(groups, n, i64::from(abi::GROUP_BYTES));
    let held = b.load(MemKind::I64, base, abi::GROUP_MARKS as i32);
    // The high bit of each byte that is the one of the hash, and perhaps of one above it.
    let other = b.binary(Bin::Bxor, held, pattern);
    let less = b.binary(Bin::Isub, other, lows);
    let ones = b.iconst(I64, -1);
    let inverse = b.binary(Bin::Bxor, other, ones);
    let hits = b.binary(Bin::Band, less, inverse);
    let hits = b.binary(Bin::Band, hits, tops);
    let left = b.append_block_param(marks, I64);
    b.jump(marks, &[hits]);
    b.switch_to_block(marks);
    let some = b.icmp(IntCC::Ne, left, zero);
    b.brif(some, candidate, &[], last, &[]);
    b.switch_to_block(candidate);
    let bit = b.unary(UnaryOp::Ctz, left);
    // Eight bits for each position, which has four bytes.
    let bit = b.binary(Bin::Bxor, bit, seven);
    let position = b.binary(Bin::Ushr, bit, one);
    let place = b.binary(Bin::Iadd, base, position);
    let position = b.load(MemKind::I64U32, place, 0);
    let here = b.scaled_addr(entries, position, i64::from(abi::ENTRY_BYTES));
    let hit = same(b, here);
    b.brif(hit, found, &[here], wrong, &[]);
    b.switch_to_block(wrong);
    let less = b.binary(Bin::Isub, left, one);
    let rest = b.binary(Bin::Band, left, less);
    b.jump(marks, &[rest]);
    b.switch_to_block(last);
    let shifted = b.binary(Bin::Ishl, held, one);
    let free = b.binary(Bin::Band, held, shifted);
    let free = b.binary(Bin::Band, free, tops);
    let ends = b.icmp(IntCC::Ne, free, zero);
    b.brif(ends, none, &[], further, &[]);
    b.switch_to_block(further);
    let stride = b.binary(Bin::Iadd, stride, one);
    let next = b.binary(Bin::Iadd, n, stride);
    let next = b.binary(Bin::Band, next, mask);
    b.jump(group, &[next, stride]);

    b.switch_to_block(found);
    let kind = b.load(MemKind::I32, at, abi::ENTRY_KIND as i32);
    let plain = b.iconst(I32, 0);
    let plain = b.icmp(IntCC::Eq, kind, plain);
    b.brif(plain, value, &[], accessor, &[]);
    b.switch_to_block(value);
    let offset = b.iconst(I64, i64::from(abi::ENTRY_VALUE));
    let at = b.binary(Bin::Iadd, at, offset);
    b.ret(&[at]);
    b.switch_to_block(accessor);
    b.ret(&[zero]);
    b.switch_to_block(none);
    let at = absent(b, stack);
    b.ret(&[at]);
}

#[cfg(all(test, target_pointer_width = "64", target_endian = "little"))]
mod tests {
    use super::*;
    use lumen_codegen::interp::{run, BufferEnv};

    const VIEW: usize = 640;
    const TABLE: usize = 768;
    const GROUPS: usize = 896;
    const ENTRIES: usize = 1088;
    /// Offsets from the view, and from what has the entries.
    const OWN: usize = 64;
    const COUNT: usize = 40;

    fn put(m: &mut [u8], at: usize, value: u64) { m[at..at + 8].copy_from_slice(&value.to_le_bytes()); }
    fn put32(m: &mut [u8], at: usize, value: u32) { m[at..at + 4].copy_from_slice(&value.to_le_bytes()); }
    fn entry(n: usize) -> usize { ENTRIES + n * abi::ENTRY_BYTES as usize }
    fn hash(key: i64) -> u64 {
        let x = (key as u64).wrapping_mul(abi::KEY_FACTOR);
        (x ^ x >> 32) & (abi::ENTRY_GONE - 1)
    }

    /// A map with an entry for each of `keys`, in as many groups as `groups` says.
    fn memory(keys: &[i64], groups: usize) -> Vec<u8> {
        assert!(std::mem::size_of::<abi::CallStack>() <= VIEW);
        let mut m = vec![0; entry(keys.len().max(1))];
        let walk = offset_of!(abi::CallStack, walk);
        put32(&mut m, walk + offset_of!(abi::Walk, table), OWN as u32);
        put32(&mut m, walk + offset_of!(abi::Walk, count), COUNT as u32);
        put(&mut m, VIEW + OWN, TABLE as u64);
        put(&mut m, TABLE + COUNT, keys.len() as u64);
        put(&mut m, TABLE + offset_of!(abi::Index, entries), ENTRIES as u64);
        if groups != 0 {
            put(&mut m, TABLE + offset_of!(abi::Index, groups), GROUPS as u64);
            put(&mut m, TABLE + offset_of!(abi::Index, mask), groups as u64 - 1);
            for g in 0..groups { put(&mut m, GROUPS + g * abi::GROUP_BYTES as usize + abi::GROUP_MARKS as usize, u64::MAX); }
        }
        for (i, &key) in keys.iter().enumerate() {
            put(&mut m, entry(i), hash(key));
            put32(&mut m, entry(i) + abi::ENTRY_KEY as usize, abi::INT);
            put(&mut m, entry(i) + 16, key as u64);
            let (mut at, mut stride) = (hash(key) as usize >> 3, 0);
            while groups != 0 {
                let group = GROUPS + (at & (groups - 1)) * abi::GROUP_BYTES as usize;
                let marks = group + abi::GROUP_MARKS as usize;
                if let Some(free) = (0..8).find(|&n| m[marks + n] >= 0x80) {
                    m[marks + free] = (hash(key) >> 55) as u8 & 0x7f;
                    put32(&mut m, group + 4 * free, i as u32);
                    break;
                }
                stride += 1;
                at += stride;
            }
        }
        m
    }

    /// The number of the entry that is found, or an error with what the answer is instead.
    fn find(m: &[u8], key: i64) -> Result<usize, u64> {
        let mut f = Function::new("find_entry", signature());
        let mut b = FunctionBuilder::new(&mut f);
        emit_find(&mut b);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let mut env = BufferEnv { mem: m.to_vec() };
        let at = run(&f, &mut env, &[0, VIEW as u64, key as u64, u64::from(abi::INT)]).unwrap()[0];
        assert_eq!(env.mem, m);
        let first = (entry(0) + abi::ENTRY_VALUE as usize) as u64;
        if at < first { return Err(at); }
        assert_eq!((at - first) % u64::from(abi::ENTRY_BYTES), 0);
        Ok((at - first) as usize / abi::ENTRY_BYTES as usize)
    }

    const ABSENT: u64 = offset_of!(abi::CallStack, absent) as u64;

    #[test]
    fn every_key_leads_to_its_entry_and_others_to_none() {
        let keys: Vec<i64> = (0..22).map(|n| n * 7 - 30).chain([i64::MAX, i64::MIN]).collect();
        for (count, groups) in [(0, 0), (1, 0), (8, 0), (1, 1), (7, 1), (14, 2), (24, 4)] {
            let m = memory(&keys[..count], groups);
            for (i, &key) in keys.iter().enumerate() {
                assert_eq!(find(&m, key), if i < count { Ok(i) } else { Err(ABSENT) }, "{key} of {count} in {groups}");
            }
        }
    }

    #[test]
    fn only_numbers_below_the_limit_are_integers_as_keys() {
        let mut f = Function::new("integer_key", Signature::new(vec![Type::I64], vec![Type::I64]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let n = b.block_params(entry)[0];
        let other = b.create_block();
        integer_key(&mut b, n, other);
        b.ret(&[n]);
        b.switch_to_block(other);
        let zero = b.iconst(Type::I64, 0);
        b.ret(&[zero]);
        b.finish();
        let limit = abi::EXACT;
        for n in [1, -1, limit - 1, 1 - limit] {
            assert_eq!(run(&f, &mut BufferEnv { mem: vec![] }, &[n as u64]).unwrap(), [n as u64]);
        }
        for n in [limit, -limit, i64::MAX, i64::MIN] {
            assert_eq!(run(&f, &mut BufferEnv { mem: vec![] }, &[n as u64]).unwrap(), [0]);
        }
    }

    #[test]
    fn a_group_without_a_free_place_leads_to_the_next_one() {
        let same: Vec<i64> = (0..).filter(|&k| hash(k) >> 3 & 3 == 1).take(17).collect();
        let m = memory(&same[..16], 4);
        for (i, &key) in same.iter().enumerate() { assert_eq!(find(&m, key), if i < 16 { Ok(i) } else { Err(ABSENT) }); }
    }

    #[test]
    fn what_is_gone_or_no_integer_or_an_accessor_is_no_hit() {
        for groups in [0, 1] {
            let m = memory(&[5, 6], groups);
            for (at, value, answer) in [
                (entry(1) + 4, 1 << 30, ABSENT), (entry(1) + abi::ENTRY_KEY as usize, abi::NUM, ABSENT),
                (entry(1) + 16, 7, ABSENT), (entry(1) + abi::ENTRY_KIND as usize, 1, 0),
            ] {
                let mut m = m.clone();
                put32(&mut m, at, value);
                assert_eq!((find(&m, 5), find(&m, 6)), (Ok(0), Err(answer)), "a change at {at}");
            }
        }
        let mut m = memory(&[5], 1);
        put(&mut m, VIEW + OWN, 0);
        assert_eq!(find(&m, 5), Err(ABSENT));
    }

    /// What the lookup of a key of any kind gives: the number of its entry, or None for the runtime.
    fn near_find(m: &[u8], (tag, bits): (u32, u64)) -> Option<usize> {
        /// Memory whose only function is [`emit_find`].
        struct Finds(BufferEnv);
        impl lumen_codegen::interp::Env for Finds {
            fn load(&mut self, at: u64, size: u32) -> u64 { self.0.load(at, size) }
            fn store(&mut self, _: u64, _: u32, _: u64) { panic!("a lookup stores nothing") }
            fn call(&mut self, _: &lumen_codegen::ir::ExtFunc, _: &Signature, args: &[u64]) -> Result<Vec<u64>, u32> {
                let mut f = Function::new("find_entry", signature());
                let mut b = FunctionBuilder::new(&mut f);
                emit_find(&mut b);
                b.finish();
                run(&f, &mut self.0, args)
            }
            fn call_indirect(&mut self, _: &Signature, _: u64, _: &[u64]) -> Result<Vec<u64>, u32> { unreachable!() }
        }
        let sig = Signature::new(vec![Type::I64, Type::I64, Type::I64, Type::I32, Type::I64], vec![Type::I64]);
        let mut f = Function::new("near_entry", sig);
        let find = f.import_function(signature(), 1);
        let mut b = FunctionBuilder::new(&mut f);
        emit_near(&mut b, find);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let mut env = Finds(BufferEnv { mem: m.to_vec() });
        let at = run(&f, &mut env, &[0, OBJECT, VIEW as u64, u64::from(tag), bits]).unwrap()[0] as usize;
        (at != 0).then(|| (at - entry(0) - abi::ENTRY_VALUE as usize) / abi::ENTRY_BYTES as usize)
    }

    const OBJECT: u64 = 0x5550;

    #[test]
    fn an_object_is_found_by_its_address() {
        for groups in [0, 2] {
            let mut m = memory(&[0x100, 0x200, 0x300], groups);
            assert_eq!(near_find(&m, (abi::REF, 0x200)), None);
            m.resize(m.len().max(4 << abi::PLACE_BITS), 0);
            for n in 0..3 { put32(&mut m, entry(n) + abi::ENTRY_KEY as usize, abi::REF); }
            for n in 0..3 { assert_eq!(near_find(&m, (abi::REF, 0x100 * (n as u64 + 1))), Some(n)); }
            assert_eq!((near_find(&m, (abi::REF, 0x400)), near_find(&m, (abi::TEXT, 0x100))), (None, None));
            put32(&mut m, entry(1) + abi::ENTRY_KIND as usize, 1);
            assert_eq!(near_find(&m, (abi::REF, 0x200)), None);
        }
    }

    #[test]
    fn a_text_is_found_at_the_two_places_where_it_can_have_been() {
        const NAME: u64 = 0x700;
        let mut m = memory(&[5, 6, NAME as i64], 0);
        put32(&mut m, entry(2) + abi::ENTRY_KEY as usize, abi::TEXT);
        let places = m.len();
        m.resize(places + (4 << abi::PLACE_BITS), 0xff);
        put(&mut m, offset_of!(abi::CallStack, places), places as u64);
        let first = ((OBJECT ^ NAME).wrapping_mul(abi::KEY_FACTOR) >> (64 - abi::PLACE_BITS)) as usize;
        let find = |m: &[u8]| near_find(m, (abi::TEXT, NAME));
        assert_eq!(find(&m), None);
        for (at, position, found) in [(first, 2, Some(2)), (first, 0, None), (first ^ 1, 2, Some(2)), (first ^ 1, 3, None), (first ^ 2, 2, None)] {
            put32(&mut m, places + 4 * at, position);
            assert_eq!(find(&m), found, "{position} at {at}, the first is {first}");
        }
        put32(&mut m, places + 4 * first, 2);
        for (at, value) in [(entry(2) + 4, 1 << 30), (entry(2) + abi::ENTRY_KIND as usize, 1), (entry(2) + abi::ENTRY_KEY as usize, abi::SHORT)] {
            let mut m = m.clone();
            put32(&mut m, at, value);
            assert_eq!(find(&m), None, "a change at {at}");
        }
        put(&mut m, VIEW + OWN, 0);
        assert_eq!(find(&m), None);
    }
}
