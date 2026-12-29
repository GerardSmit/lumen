//! A step over the entries of a map or set, or the characters of a text, without the runtime. The entries lie next to each other in their order,
//! where an [`abi::Walk`] says. Every step finds them again, so what the program does to the map or set between
//! two steps is seen by the second.
use super::{abi, borrowed, characters, direct, emit, Bin, Block, ConvOp, Function, FunctionBuilder, IntCC, Lower, MemKind, Rules, Type, Value};
use crate::aot_abi;
use lumen_codegen::Signature;
use std::mem::offset_of;

const WALK: u32 = super::super::helpers::WALK;
/// What the step answers: nothing was done, it gave an entry, and there is none left.
const NOTHING: i32 = 0;
const STEPPED: i32 = 1;
const ENDED: i32 = 2;
/// Integers up to this are the same as numbers.
const EXACT: i64 = 1 << 53;

/// `(context, iterator, scratch, first, second, numbers)`: the addresses of the register of the iterator, of its
/// scratch words and of where the entry goes, the last one zero for one value, and whether a key that is an integer
/// is given as a number.
fn signature() -> Signature {
    use Type::{I32, I64};
    Signature::new(vec![I64, I64, I64, I64, I64, I32], vec![I32])
}

impl Lower<'_, '_, '_> {
    /// Step in place. Control stays here with the entry stored, and goes to `end` behind the last one and to
    /// `miss`, with nothing done, when the runtime has to step.
    pub(super) fn walk_entries(&mut self, words: [Value; 4], end: Block, miss: Block) -> Result<(), String> {
        let step = self.build.reference(&mut self.b, &mut self.refs, WALK, signature(), |build, sig| {
            let mut f = Function::new("walk", sig.clone());
            let mut b = FunctionBuilder::new(&mut f);
            emit_walk(&mut b);
            b.finish();
            build.module.define_local(WALK, &f, &[0, 1, 2, 3], &[], 0, false)
        })?;
        let numbers = self.rules.has(Rules::NUMERIC_KEYS_UNIFY) && self.rules.has(Rules::DOUBLE_NUMBERS);
        let numbers = self.int(u32::from(numbers));
        let [iterator, scratch, first, second] = words;
        let done = self.b.call_fn(step, &[self.ctx, iterator, scratch, first, second, numbers])[0];
        let stepped = self.is_status(done, STEPPED as u32);
        let (next, other) = (self.b.create_block(), self.b.create_block());
        self.b.brif(stepped, next, &[], other, &[]);
        self.b.switch_to_block(other);
        let ended = self.is_status(done, ENDED as u32);
        self.b.brif(ended, end, &[], miss, &[]);
        self.b.switch_to_block(next);
        Ok(())
    }
}

/// The two halves of the word at `word`, which must hold something.
fn halves(b: &mut FunctionBuilder<'_>, word: Value, miss: Block) -> [Value; 3] {
    let tag = borrowed::tag(b, word);
    let hole = b.iconst(Type::I32, i64::from(abi::HOLE));
    let present = b.icmp(IntCC::Ne, tag, hole);
    b.guard(present, miss);
    [tag, b.load(MemKind::I64, word, abi::TAG_OFFSET as i32), b.load(MemKind::I64, word, abi::BITS_OFFSET as i32)]
}

/// Give the word `[tag, head, bits]` another owner at the free place `at`.
fn give(b: &mut FunctionBuilder<'_>, [tag, head, bits]: [Value; 3], at: Value) {
    direct::retain(b, tag, bits);
    b.store(MemKind::I64, at, head, abi::TAG_OFFSET as i32);
    b.store(MemKind::I64, at, bits, abi::BITS_OFFSET as i32);
}

fn emit_walk(b: &mut FunctionBuilder<'_>) {
    let field = |offset: usize| offset as i32;
    let entry = b.create_entry_block();
    let p = b.block_params(entry).to_vec();
    let (ctx, iterator, scratch, first, second, numbers) = (p[0], p[1], p[2], p[3], p[4], p[5]);
    let [miss, end] = std::array::from_fn(|_| b.create_block());
    let zero = b.iconst(Type::I64, 0);
    let one = b.iconst(Type::I64, 1);

    let [entries, text] = std::array::from_fn(|_| b.create_block());
    let (tag, reference) = (borrowed::tag(b, iterator), b.iconst(Type::I32, i64::from(abi::REF)));
    let object = b.icmp(IntCC::Eq, tag, reference);
    b.brif(object, entries, &[], text, &[]);

    b.switch_to_block(text);
    let aux = b.load(MemKind::I32, iterator, abi::AUX_OFFSET as i32);
    let marker = b.iconst(Type::I32, i64::from(abi::FRAME_CHARACTERS as i32));
    let (above, modes) = (b.binary(Bin::Isub, aux, marker), b.iconst(Type::I32, 24));
    let mode = b.binary(Bin::Ushr, above, modes);
    let again = b.binary(Bin::Ishl, mode, modes);
    let most = b.iconst(Type::I32, i64::from(aot_abi::CODE_POINTS));
    let tests = [
        characters::is_text(b, tag), b.icmp(IntCC::Eq, above, again), b.icmp(IntCC::Ule, mode, most), b.icmp(IntCC::Eq, second, zero),
    ];
    let marked = emit::all(b, &tests);
    b.guard(marked, miss);
    let mode = b.convert(ConvOp::Uext, Type::I64, mode);
    let found = characters::character(b, [iterator, scratch], mode, end, miss);
    let free = b.create_block();
    direct::vacate(b, first, free, miss);
    b.switch_to_block(free);
    characters::store(b, found, mode, first, scratch);
    let stepped = b.iconst(Type::I32, i64::from(STEPPED));
    b.ret(&[stepped]);

    // The cursor is over entries, gives what is asked for and does not watch the size.
    b.switch_to_block(entries);
    let view = borrowed::view(b, iterator, miss);
    let aux = b.load(MemKind::I32, iterator, abi::AUX_OFFSET as i32);
    let (low, marker) = (b.iconst(Type::I32, 0xff_ffff), b.iconst(Type::I32, i64::from(abi::FRAME_POSITIONS & 0xff_ffff)));
    let (shift, both) = (b.iconst(Type::I32, 24), b.iconst(Type::I32, 2));
    let marked = b.binary(Bin::Band, aux, low);
    let kind = b.binary(Bin::Ushr, aux, shift);
    let (pairs, split) = (b.icmp(IntCC::Eq, kind, both), b.icmp(IntCC::Ne, second, zero));
    let size = b.load(MemKind::I64, scratch, 2 * abi::WORD_BYTES as i32 + abi::BITS_OFFSET as i32);
    let unwatched = b.iconst(Type::I64, -1);
    // Those of the library shape have no prototype, fields or hidden entries.
    let shape = b.load(MemKind::I64, view, field(offset_of!(abi::Direct, shape)));
    let [map, set] = [abi::MAP, abi::SET].map(|kind| {
        let [some, none] = [false, true].map(|empty| {
            let plain = b.iconst(Type::I64, abi::library_shape(kind, empty, false) as i64);
            b.icmp(IntCC::Eq, shape, plain)
        });
        b.binary(Bin::Bor, some, none)
    });
    let tests = [
        b.icmp(IntCC::Eq, marked, marker), b.icmp(IntCC::Ule, kind, both), b.icmp(IntCC::Eq, pairs, split),
        b.icmp(IntCC::Eq, size, unwatched), b.binary(Bin::Bor, map, set),
    ];
    let plain = emit::all(b, &tests);
    b.guard(plain, miss);

    let stack = b.load(MemKind::I64, ctx, 0);
    let walk = offset_of!(abi::CallStack, walk);
    let known = b.load(MemKind::I64U32, stack, field(walk + offset_of!(abi::Walk, table)));
    let here = b.icmp(IntCC::Ne, known, zero);
    b.guard(here, miss);
    let word = |b: &mut FunctionBuilder<'_>, base: Value, offset: usize| {
        let delta = b.load(MemKind::I64U32, stack, field(walk + offset));
        let at = b.binary(Bin::Iadd, base, delta);
        b.load(MemKind::I64, at, 0)
    };
    let elements = word(b, view, offset_of!(abi::Walk, elements));
    let hashed = b.icmp(IntCC::Eq, elements, zero);
    b.guard(hashed, miss);
    let own = b.binary(Bin::Iadd, view, known);
    let own = b.load(MemKind::I64, own, 0);
    let some = b.icmp(IntCC::Ne, own, zero);
    b.guard(some, end);
    let gaps = word(b, own, offset_of!(abi::Walk, gaps));
    let dense = b.icmp(IntCC::Eq, gaps, zero);
    let base = word(b, own, offset_of!(abi::Walk, base));
    let count = word(b, own, offset_of!(abi::Walk, count));
    let data = word(b, own, offset_of!(abi::Walk, first));

    // The entries before the first number are gone.
    let cursor = b.load(MemKind::I64, scratch, abi::WORD_BYTES as i32 + abi::BITS_OFFSET as i32);
    let later = b.icmp(IntCC::Ugt, cursor, base);
    let from = b.binary(Bin::Isub, cursor, base);
    let from = b.select(later, from, zero);
    let [head, look, gone, found, sparse, place] = std::array::from_fn(|_| b.create_block());
    let at = b.append_block_param(head, Type::I64);
    b.brif(dense, head, &[from], sparse, &[]);
    b.switch_to_block(sparse);
    b.brif(later, place, &[], head, &[zero]);
    // Another cursor than the last one has to be searched for.
    b.switch_to_block(place);
    let last = word(b, own, offset_of!(abi::Walk, cursor));
    let same = b.icmp(IntCC::Eq, last, cursor);
    b.guard(same, miss);
    let from = word(b, own, offset_of!(abi::Walk, place));
    b.jump(head, &[from]);
    b.switch_to_block(head);
    let more = b.icmp(IntCC::Ult, at, count);
    b.brif(more, look, &[], end, &[]);
    b.switch_to_block(look);
    let place = b.scaled_addr(data, at, i64::from(abi::ENTRY_BYTES));
    let (state, limit) = (b.load(MemKind::I64, place, 0), b.iconst(Type::I64, abi::ENTRY_GONE as i64));
    let live = b.icmp(IntCC::Ult, state, limit);
    b.brif(live, found, &[], gone, &[]);
    b.switch_to_block(gone);
    let next = b.binary(Bin::Iadd, at, one);
    b.jump(head, &[next]);

    b.switch_to_block(found);
    let accessor = b.load(MemKind::I32, place, abi::ENTRY_KIND as i32);
    let none = b.iconst(Type::I32, 0);
    let value = b.icmp(IntCC::Eq, accessor, none);
    b.guard(value, miss);
    let [key, value] = [abi::ENTRY_KEY, abi::ENTRY_VALUE].map(|offset| {
        let offset = b.iconst(Type::I64, i64::from(offset));
        b.binary(Bin::Iadd, place, offset)
    });
    // The values of a set are its keys.
    let keyed = b.icmp(IntCC::Ne, kind, none);
    let keyed = b.binary(Bin::Bor, keyed, set);
    let chosen = b.select(keyed, key, value);
    let [tag, top, bits] = halves(b, chosen, miss);
    let [whole, ready] = std::array::from_fn(|_| b.create_block());
    let one_word = [Type::I32, Type::I64, Type::I64].map(|ty| b.append_block_param(ready, ty));
    let integer = b.iconst(Type::I32, i64::from(abi::INT));
    let integer = b.icmp(IntCC::Eq, tag, integer);
    let numbers = b.icmp(IntCC::Ne, numbers, none);
    let converts = [integer, keyed, numbers];
    let converts = emit::all(b, &converts);
    b.brif(converts, whole, &[], ready, &[tag, top, bits]);
    b.switch_to_block(whole);
    let (least, span) = (b.iconst(Type::I64, EXACT), b.iconst(Type::I64, 2 * EXACT));
    let above = b.binary(Bin::Iadd, bits, least);
    let exact = b.icmp(IntCC::Ule, above, span);
    b.guard(exact, miss);
    let number = b.convert(ConvOp::FromSint, Type::F64, bits);
    let number = b.convert(ConvOp::Bitcast, Type::I64, number);
    let (number_tag, number_top) = (b.iconst(Type::I32, i64::from(abi::NUM)), b.iconst(Type::I64, i64::from(abi::NUM)));
    b.jump(ready, &[number_tag, number_top, number]);

    // Everything is known before the first change.
    b.switch_to_block(ready);
    let [pair, single, given, numbered, stepped] = std::array::from_fn(|_| b.create_block());
    b.brif(split, pair, &[], single, &[]);
    // What a register held before has other owners, or the runtime lets go of it.
    let vacate = |b: &mut FunctionBuilder<'_>, place: Value| {
        let free = b.create_block();
        direct::vacate(b, place, free, miss);
        b.switch_to_block(free);
    };
    b.switch_to_block(single);
    vacate(b, first);
    give(b, one_word, first);
    b.jump(given, &[]);

    b.switch_to_block(pair);
    let [valued, both] = std::array::from_fn(|_| b.create_block());
    let other = [Type::I32, Type::I64, Type::I64].map(|ty| b.append_block_param(both, ty));
    b.brif(set, both, &one_word, valued, &[]);
    b.switch_to_block(valued);
    let held = halves(b, value, miss);
    b.jump(both, &held);
    b.switch_to_block(both);
    vacate(b, first);
    vacate(b, second);
    give(b, one_word, first);
    give(b, other, second);
    b.jump(given, &[]);

    b.switch_to_block(given);
    let behind = b.append_block_param(stepped, Type::I64);
    let next = b.binary(Bin::Iadd, at, one);
    let cursor = b.binary(Bin::Iadd, base, next);
    b.brif(dense, stepped, &[cursor], numbered, &[]);
    b.switch_to_block(numbered);
    let numbers = word(b, own, offset_of!(abi::Walk, numbers));
    let number = b.scaled_addr(numbers, at, 4);
    let number = b.load(MemKind::I64U32, number, 0);
    let cursor = b.binary(Bin::Iadd, base, number);
    let cursor = b.binary(Bin::Iadd, cursor, one);
    for (offset, value) in [(offset_of!(abi::Walk, cursor), cursor), (offset_of!(abi::Walk, place), next)] {
        let delta = b.load(MemKind::I64U32, stack, field(walk + offset));
        let at = b.binary(Bin::Iadd, own, delta);
        b.store(MemKind::I64, at, value, 0);
    }
    b.jump(stepped, &[cursor]);
    b.switch_to_block(stepped);
    b.store(MemKind::I64, scratch, behind, abi::WORD_BYTES as i32 + abi::BITS_OFFSET as i32);
    let stepped = b.iconst(Type::I32, i64::from(STEPPED));
    b.ret(&[stepped]);

    for (block, answer) in [(end, ENDED), (miss, NOTHING)] {
        b.switch_to_block(block);
        let answer = b.iconst(Type::I32, i64::from(answer));
        b.ret(&[answer]);
    }
}

#[cfg(all(test, target_pointer_width = "64", target_endian = "little"))]
mod tests {
    use super::*;
    use lumen_codegen::interp::{run, BufferEnv};

    const STACK: usize = 64;
    /// The iterator, its three scratch words, and two registers for what it gives.
    const REGS: usize = 640;
    const SCRATCH: usize = REGS + 16;
    const GIVEN: usize = REGS + 64;
    const OBJECT: usize = 768;
    const VIEW: usize = 832;
    const TABLE: usize = 1088;
    const DATA: usize = 1152;
    const ITEM: usize = 1472;
    /// Offsets from the view, and from what has the entries.
    const ELEMENTS: usize = 200;
    const ENTRIES: usize = 208;
    const PLACES: [(usize, usize); 7] = [
        (offset_of!(abi::Walk, first), 8), (offset_of!(abi::Walk, count), 16), (offset_of!(abi::Walk, base), 24), (offset_of!(abi::Walk, gaps), 32),
        (offset_of!(abi::Walk, numbers), 40), (offset_of!(abi::Walk, cursor), 48), (offset_of!(abi::Walk, place), 56),
    ];

    fn put(m: &mut [u8], at: usize, value: u64) { m[at..at + 8].copy_from_slice(&value.to_le_bytes()); }
    fn put32(m: &mut [u8], at: usize, value: u32) { m[at..at + 4].copy_from_slice(&value.to_le_bytes()); }
    fn get(m: &[u8], at: usize) -> u64 { u64::from_le_bytes(m[at..at + 8].try_into().unwrap()) }
    fn get32(m: &[u8], at: usize) -> u32 { u32::from_le_bytes(m[at..at + 4].try_into().unwrap()) }
    fn word(m: &[u8], at: usize) -> (u32, u64) { (get32(m, at), get(m, at + 8)) }
    fn entry(n: usize) -> usize { DATA + n * abi::ENTRY_BYTES as usize }

    /// A table of `kind` whose entries have the numbers from 10 on: an integer and an object, one that is gone,
    /// and a text and a number. A cursor of the kind `mode` is before the first one.
    fn memory(kind: u32, mode: u32) -> Vec<u8> {
        assert!(STACK + std::mem::size_of::<abi::CallStack>() <= REGS && std::mem::size_of::<abi::Direct>() <= ELEMENTS);
        let mut m = vec![0; ITEM + 64];
        put(&mut m, 0, STACK as u64);
        let walk = STACK + offset_of!(abi::CallStack, walk);
        put32(&mut m, walk + offset_of!(abi::Walk, elements), ELEMENTS as u32);
        put32(&mut m, walk + offset_of!(abi::Walk, table), ENTRIES as u32);
        for (at, offset) in PLACES { put32(&mut m, walk + at, offset as u32); }
        put32(&mut m, REGS, abi::REF);
        put32(&mut m, REGS + 4, (abi::FRAME_POSITIONS & 0xff_ffff) | mode << 24);
        put(&mut m, REGS + 8, OBJECT as u64);
        put(&mut m, SCRATCH + 40, u64::MAX);
        put(&mut m, OBJECT + abi::VIEW_OFFSET as usize, VIEW as u64);
        put(&mut m, VIEW + offset_of!(abi::Direct, shape), abi::library_shape(kind, false, false));
        put(&mut m, VIEW + ENTRIES, TABLE as u64);
        for (offset, value) in [(8, DATA as u64), (16, 3), (24, 10)] { put(&mut m, TABLE + offset, value); }
        put(&mut m, entry(1), abi::ENTRY_GONE | 5);
        for (n, key, value) in [(0, (abi::INT, 7), (abi::REF, ITEM as u64)), (2, (abi::SHORT, 0x41), (abi::NUM, 1.5f64.to_bits()))] {
            for (offset, (tag, bits)) in [(abi::ENTRY_KEY, key), (abi::ENTRY_VALUE, value)] {
                put32(&mut m, entry(n) + offset as usize, tag);
                put(&mut m, entry(n) + offset as usize + 8, bits);
            }
        }
        put32(&mut m, ITEM, 1);
        m
    }

    fn step(mem: Vec<u8>, pair: bool, numbers: bool) -> (i32, Vec<u8>) {
        let mut f = Function::new("walk", signature());
        let mut b = FunctionBuilder::new(&mut f);
        emit_walk(&mut b);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let mut env = BufferEnv { mem };
        let second = if pair { GIVEN as u64 + 16 } else { 0 };
        let done = run(&f, &mut env, &[0, REGS as u64, SCRATCH as u64, GIVEN as u64, second, u64::from(numbers)]).unwrap()[0];
        (done as i32, env.mem)
    }

    #[test]
    fn a_cursor_gives_what_is_left_of_the_entries_in_their_order() {
        for (kind, mode) in [(abi::MAP, 0), (abi::MAP, 1), (abi::MAP, 2), (abi::SET, 0), (abi::SET, 1), (abi::SET, 2)] {
            for numbers in [false, true] {
                let (keyed, pair) = (mode != 0 || kind == abi::SET, mode == 2);
                let integer = if numbers { (abi::NUM, 7f64.to_bits()) } else { (abi::INT, 7) };
                let object = (abi::REF, ITEM as u64);
                let (done, m) = step(memory(kind, mode), pair, numbers);
                assert_eq!((done, word(&m, GIVEN)), (STEPPED, if keyed { integer } else { object }));
                if pair { assert_eq!(word(&m, GIVEN + 16), if kind == abi::SET { integer } else { object }); }
                let given = kind == abi::MAP && mode != 1;
                assert_eq!((get32(&m, ITEM), get(&m, SCRATCH + 24)), (1 + u32::from(given), 11));
                // The object that a register held goes back to its one owner.
                let (done, m) = step(m, pair, numbers);
                let (text, number) = ((abi::SHORT, 0x41), (abi::NUM, 1.5f64.to_bits()));
                assert_eq!((done, word(&m, GIVEN)), (STEPPED, if keyed { text } else { number }));
                if pair { assert_eq!(word(&m, GIVEN + 16), if kind == abi::SET { text } else { number }); }
                assert_eq!((get32(&m, ITEM), get(&m, SCRATCH + 24)), (1, 13));
                assert_eq!(step(m.clone(), pair, numbers), (ENDED, m));
            }
        }
    }

    #[test]
    fn a_cursor_over_a_text_gives_its_characters() {
        let short = |mode: u32, text: &[u8]| (abi::SHORT, abi::Word::short(mode, text).unwrap().bits);
        // How the text is held, how it counts its units, its bytes and how many of these each step takes.
        let whole = "x\u{e9}\u{20ac}\u{1f642}z\u{e9}".as_bytes();
        for (held, mode, text, steps) in [
            (abi::TEXT, aot_abi::UTF16, whole, &[1, 2, 3, 4, 1][..]), (abi::TEXT, aot_abi::CODE_POINTS, whole, &[1, 2, 3, 4, 1]),
            (abi::TEXT, aot_abi::BYTES, &[0xff, 0, 0x80], &[1, 1, 1]), (abi::SHORT, aot_abi::UTF16, b"ab", &[1, 1]),
            (abi::SHORT, aot_abi::UTF16, "\u{e9}abcd".as_bytes(), &[2, 1, 1, 1, 1]), (abi::TEXT, aot_abi::UTF16, b"", &[]),
        ] {
            let mut m = memory(abi::MAP, 0);
            put32(&mut m, REGS, held);
            put32(&mut m, REGS + 4, characters::marker(Rules(u128::from(mode) << 4)));
            put(&mut m, REGS + 8, if held == abi::SHORT { short(mode, text).1 } else { u64::MAX });
            put(&mut m, SCRATCH + 24, if held == abi::SHORT { 0 } else { DATA as u64 });
            put(&mut m, SCRATCH + 40, text.len() as u64);
            m[DATA..DATA + text.len()].copy_from_slice(text);
            // What the register held has another owner.
            put32(&mut m, ITEM, 2);
            put32(&mut m, GIVEN, abi::REF);
            put(&mut m, GIVEN + 8, ITEM as u64);
            let mut at = 0;
            for size in steps {
                let (done, after) = step(m, false, true);
                assert_eq!((done, word(&after, GIVEN)), (STEPPED, short(mode, &text[at..at + size])));
                assert_eq!((get32(&after, GIVEN + 4), get32(&after, ITEM)), (mode, 1));
                at += size;
                assert_eq!(get(&after, SCRATCH + 8), at as u64);
                m = after;
            }
            // The last bytes of a wide character are not looked at together, and the runtime tells of the end.
            let (done, after) = step(m.clone(), false, true);
            assert_eq!((done, after), (if at == text.len() { ENDED } else { NOTHING }, m));
        }
    }

    #[test]
    fn a_character_that_can_be_a_half_and_another_marker_are_left_to_the_runtime() {
        let text = "\u{10f000}abcd".as_bytes();
        let marker = characters::marker(Rules(u128::from(aot_abi::UTF16) << 4));
        for (tag, aux, pair, text) in [
            (abi::TEXT, marker, false, text), (abi::TEXT, 0, false, b"abcd"), (abi::NIL, marker, false, b"abcd"),
            (abi::TEXT, abi::FRAME_CHARACTERS + (3 << 24), false, b"abcd"), (abi::TEXT, marker, true, b"abcd"),
        ] {
            let mut m = memory(abi::MAP, 0);
            put32(&mut m, REGS, tag);
            put32(&mut m, REGS + 4, aux);
            put(&mut m, SCRATCH + 24, DATA as u64);
            put(&mut m, SCRATCH + 40, text.len() as u64);
            m[DATA..DATA + text.len()].copy_from_slice(text);
            assert_eq!(step(m.clone(), pair, true), (NOTHING, m), "{tag} {aux:x} {pair}");
        }
    }

    #[test]
    fn entries_whose_numbers_have_gaps_are_walked_from_the_last_cursor() {
        let mut m = memory(abi::MAP, 0);
        // The numbers 10, 15 and 30.
        for (at, value) in [(TABLE + 32, 3), (TABLE + 40, ITEM as u64 + 16), (TABLE + 48, u64::MAX)] { put(&mut m, at, value); }
        for (n, number) in [0, 5, 20].into_iter().enumerate() { put32(&mut m, ITEM + 16 + 4 * n, number); }
        let cursor = |m: &[u8]| [SCRATCH + 24, TABLE + 48, TABLE + 56].map(|at| get(m, at));
        let (done, m) = step(m, false, true);
        assert_eq!((done, word(&m, GIVEN), cursor(&m)), (STEPPED, (abi::REF, ITEM as u64), [11, 11, 1]));
        let mut other = m.clone();
        put(&mut other, TABLE + 48, 31);
        assert_eq!(step(other.clone(), false, true), (NOTHING, other));
        let (done, m) = step(m, false, true);
        assert_eq!((done, word(&m, GIVEN), cursor(&m)), (STEPPED, (abi::NUM, 1.5f64.to_bits()), [31, 31, 3]));
        assert_eq!(step(m.clone(), false, true), (ENDED, m));
    }

    #[test]
    fn a_map_without_entries_is_at_its_end() {
        for (at, value) in [(VIEW + ENTRIES, 0), (TABLE + 16, 0)] {
            let mut m = memory(abi::MAP, 0);
            put(&mut m, VIEW + offset_of!(abi::Direct, shape), abi::library_shape(abi::MAP, true, false));
            put(&mut m, at, value);
            assert_eq!(step(m.clone(), false, true), (ENDED, m));
        }
    }

    #[test]
    fn everything_else_changes_nothing() {
        let shape = VIEW + offset_of!(abi::Direct, shape);
        for (at, value) in [
            // Another kind of cursor, one that watches the size, elements and another shape.
            (REGS + 4, abi::FRAME_POSITIONS), (REGS + 4, abi::FRAME_ITEMS), (REGS, abi::TEXT), (SCRATCH + 40, 3),
            (VIEW + ELEMENTS, 1), (shape, 0), (shape, abi::library_shape(abi::MAP, false, true) as u32),
            // An accessor, a hole, a runtime that steps itself, and what a register held as the last owner.
            (entry(0) + abi::ENTRY_KIND as usize, 1), (entry(0) + abi::ENTRY_VALUE as usize, abi::HOLE),
            (STACK + offset_of!(abi::CallStack, walk) + offset_of!(abi::Walk, table), 0),
        ] {
            let mut m = memory(abi::MAP, 0);
            put32(&mut m, at, value);
            assert_eq!(step(m.clone(), false, true), (NOTHING, m), "a change at {at}");
        }
        let mut m = memory(abi::MAP, 1);
        put32(&mut m, GIVEN, abi::REF);
        put(&mut m, GIVEN + 8, ITEM as u64);
        assert_eq!(step(m.clone(), false, true), (NOTHING, m));
        // A pair that is wanted whole, and an integer that no number stands for.
        let m = memory(abi::MAP, 2);
        assert_eq!(step(m.clone(), false, true), (NOTHING, m));
        let mut m = memory(abi::SET, 0);
        put(&mut m, entry(0) + abi::ENTRY_KEY as usize + 8, (1 << 53) + 1);
        assert_eq!(step(m.clone(), false, true).0, NOTHING);
        assert_eq!(step(m, false, false).0, STEPPED);
    }
}
