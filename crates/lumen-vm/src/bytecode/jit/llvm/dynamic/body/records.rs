//! Making a record that the program writes with its names or a short list, without the runtime: a free slot of the heap
//! gets the image that the runtime keeps of one like it (see [`abi::CallStack::literals`]), and then its own values.
use super::{abi, borrowed, direct, words, Bin, Block, Const, ConvOp, Function, FunctionBuilder, IntCC, Lower, MemKind, Op, Refs, Rules, Service, Type};
use super::super::{births, image};
use lumen_codegen::{FuncRef, Signature};
use std::mem::{offset_of, size_of};

const RECORD: u32 = super::super::helpers::RECORD;
const LISTS: u32 = super::super::helpers::LISTS;
const INSTANCES: u32 = super::super::helpers::INSTANCES;
/// The most values: those that have room in a slot of the heap.
const MOST: usize = abi::SHORT_LIST as usize;
/// How many instructions before the record are searched for its names.
const NEAR: usize = 200;

/// `(context, registers, destination, first pair or element, number of the names)`. Answers 1, or 0 with nothing
/// changed.
fn signature() -> Signature {
    use Type::{I32, I64};
    Signature::new(vec![I64, I64, I32, I32, I32], vec![I32])
}

impl Lower<'_, '_, '_> {
    /// The constant that the register `r` was set to last before the current instruction, in the order of the code.
    /// Control can come from elsewhere, so this has to be checked where it matters.
    pub(super) fn text_before(&self, r: usize) -> Option<&Const> {
        for i in self.f.code[..self.pc].iter().rev().take(NEAR) {
            if let Op::Const { dst, value } = &i.op { if *dst == r { return Some(value).filter(|v| matches!(v, Const::Text(_))); } }
            let mut written = false;
            i.op.visit(&mut |x, writes| written |= writes && x == r);
            if written { return None; }
        }
        None
    }

    /// `dst =` the record of the pairs of names and values in the registers `items`, which follow each other.
    pub(super) fn new_record(&mut self, dst: u32, items: &[usize]) -> Result<(), String> {
        let (first, count) = (super::first(items), items.len() / 2);
        let names: Option<Vec<Const>> = if self.cold() || count > MOST { None } else { items.chunks_exact(2).map(|pair| self.text_before(pair[0]).cloned()).collect() };
        let Some(names) = names else { return self.call(Service::New, dst, first, count as u32, abi::OBJECT) };
        let keys: Vec<u32> = names.iter().map(|name| self.build.pool.add(name)).collect();
        if keys.is_empty() { return self.record_of(dst, first, &keys); }
        // The registers hold other names only where control came another way than it seems.
        let other = self.b.create_block();
        for (i, (name, &key)) in names.iter().zip(&keys).enumerate() {
            let r = first + 2 * i as u32;
            self.holds_text(r, name, key, other);
        }
        self.record_of(dst, first, &keys)?;
        self.or(other, |l| l.call(Service::New, dst, first, count as u32, abi::OBJECT))
    }

    /// Go on where the register `r` holds the text `name`, which is the constant `key`.
    pub(super) fn holds_text(&mut self, r: u32, name: &Const, key: u32, other: Block) {
        let (head, bits) = match image::inline_text(&self.build.sets, name, key) {
            Some(word) => (self.b.iconst(Type::I64, (u64::from(word.aux) << 32 | u64::from(word.tag)) as i64), self.b.iconst(Type::I64, word.bits as i64)),
            None => {
                let at = borrowed::constant_at(&mut self.b, self.ctx, key);
                (self.b.load(MemKind::I64, at, abi::TAG_OFFSET as i32), self.b.load(MemKind::I64, at, abi::BITS_OFFSET as i32))
            }
        };
        let (held, held_bits) = (self.head(r), self.bits(MemKind::I64, r));
        let tests = [self.b.icmp(IntCC::Eq, held, head), self.b.icmp(IntCC::Eq, held_bits, bits)];
        let same = self.all(&tests);
        self.check(same, other);
    }

    /// `dst =` the record of as many pairs from the register `first` on as there are `keys`, the constants that the
    /// names in the registers are.
    pub(super) fn record_of(&mut self, dst: u32, first: u32, keys: &[u32]) -> Result<(), String> {
        self.record_like(dst, first, keys.len(), keys)
    }

    /// `dst =` a new record with room for `room` fields.
    pub(super) fn sized_record(&mut self, dst: u32, room: u32) -> Result<(), String> {
        if room == 0 || room as usize > MOST { return self.call(Service::New, dst, room, 0, abi::OBJECT); }
        // No constant has that index, so these are the names of nothing else.
        self.record_like(dst, room, 0, &[u32::MAX, room])
    }

    /// `dst =` the record of `count` pairs from the register `first` on that looks like others with these `marks`.
    /// Without pairs `first` is how many fields it has room for.
    fn record_like(&mut self, dst: u32, first: u32, count: usize, marks: &[u32]) -> Result<(), String> {
        let number = if self.cold() || count > MOST || self.rules.has(Rules::NIL_REMOVES) { None } else { self.build.literal(marks) };
        let Some(number) = number else { return self.call(Service::New, dst, first, count as u32, abi::OBJECT) };
        self.made_like(dst, first, count, number, RECORD + count as u32, Values::Pairs, abi::OBJECT)
    }

    /// `dst =` a new object with the prototype in the register `proto` and the pairs `items` behind it.
    pub(super) fn new_instance(&mut self, dst: u32, proto: u32, items: &[usize]) -> Result<(), String> {
        let (first, count) = (proto + 1, items.len() / 2);
        let names: Option<Vec<Const>> = if self.cold() || count > MOST || self.rules.has(Rules::NIL_REMOVES) { None }
            else { items.chunks_exact(2).map(|pair| self.text_before(pair[0]).cloned()).collect() };
        let marks = names.map(|names| [u32::MAX, u32::MAX].into_iter().chain(names.iter().map(|name| self.build.pool.add(name))).collect::<Vec<_>>());
        let Some(number) = marks.and_then(|marks| self.build.literal(&marks)) else {
            return self.call(Service::New, dst, first, count as u32, abi::OBJECT | abi::INHERITS);
        };
        self.made_like(dst, first, count, number, INSTANCES + count as u32, Values::Instance, abi::OBJECT | abi::INHERITS)
    }

    /// `dst =` a list or tuple of the elements in the registers `items`, which follow each other. Without any it has
    /// room for `room`.
    pub(super) fn new_list(&mut self, dst: u32, kind: u32, items: &[usize], room: u32) -> Result<(), String> {
        let count = items.len();
        let first = if count == 0 { room } else { super::first(items) };
        let takes = count != 0 && items.iter().all(|&i| self.ends.ends(self.pc, i));
        let flag = if takes { abi::TAKES_ITEMS } else { 0 };
        let number = if self.cold() || count.max(room as usize) > MOST { None } else { self.build.literal(&[u32::MAX, u32::MAX - kind, count as u32, room]) };
        let Some(number) = number else { return self.call(Service::New, dst, first, count as u32, kind | flag) };
        let (id, values) = if takes { (LISTS + (MOST + 1 + count) as u32, Values::Taken) } else { (LISTS + count as u32, Values::Copied) };
        self.made_like(dst, first, count, number, id, values, kind | flag)
    }

    /// `dst =` what is like the image `number` with `count` values of its own, made by the helper `id` or else by the
    /// service, which keeps the image then.
    #[allow(clippy::too_many_arguments)]
    fn made_like(&mut self, dst: u32, first: u32, count: usize, number: u32, id: u32, values: Values, kind: u32) -> Result<(), String> {
        let helper = self.build.reference(&mut self.b, &mut self.refs, id, signature(), |build, sig| {
            let mut f = Function::new("record", sig.clone());
            let mut b = FunctionBuilder::new(&mut f);
            let clear = build.service(&mut b, &mut Refs::new(), Service::Clear)?;
            emit_record(&mut b, clear, count, values);
            b.finish();
            build.module.define_local(id, &f, &[0, 1], &[], 0, true)
        })?;
        let args = [self.ctx, self.base, self.int(dst), self.int(first), self.int(number)];
        let made = self.b.call_fn(helper, &args)[0];
        self.known.clear();
        let other = self.b.create_block();
        self.check(made, other);
        self.or(other, |l| l.call(Service::New, dst, first, count as u32, kind | (number + 1) << abi::LITERAL_SHIFT))
    }
}

/// How the values lie in the registers.
#[derive(Clone, Copy, PartialEq)]
enum Values {
    /// Each behind its name.
    Pairs,
    /// The same with the prototype before the first name.
    Instance,
    Copied,
    /// The registers are NIL after that.
    Taken,
}

fn emit_record(b: &mut FunctionBuilder<'_>, clear: FuncRef, count: usize, values: Values) {
    let field = |offset: usize| offset as i32;
    let entry = b.create_entry_block();
    let p = b.block_params(entry).to_vec();
    let (ctx, regs, to, first, number) = (p[0], p[1], p[2], p[3], p[4]);
    let miss = b.create_block();
    let stack = b.load(MemKind::I64, ctx, 0);
    let kept = b.load(MemKind::I64, stack, field(offset_of!(abi::CallStack, literal_count)));
    let number = b.convert(ConvOp::Uext, Type::I64, number);
    let inside = b.icmp(IntCC::Ult, number, kept);
    b.guard(inside, miss);
    let records = b.load(MemKind::I64, stack, field(offset_of!(abi::CallStack, literals)));
    let record = b.scaled_addr(records, number, size_of::<abi::Birth>() as i64);
    let image = b.load(MemKind::I64, record, field(offset_of!(abi::Birth, image)));
    let zero = b.iconst(Type::I64, 0);
    let any = b.icmp(IntCC::Ne, image, zero);
    b.guard(any, miss);
    let pairs = births::word_at(b, regs, first);
    let (new, made) = (b.create_block(), b.create_block());
    let slot = b.append_block_param(made, Type::I64);
    let shape = b.load(MemKind::I64, record, field(offset_of!(abi::Birth, shape)));
    if matches!(values, Values::Pairs | Values::Instance) {
        let proto = if values == Values::Instance {
            let proto = b.load(MemKind::I64, pairs, abi::BITS_OFFSET as i32 - abi::WORD_BYTES as i32);
            let kept = b.load(MemKind::I64, record, field(offset_of!(abi::Birth, proto)));
            let same = b.icmp(IntCC::Eq, proto, kept);
            b.guard(same, miss);
            proto
        } else {
            // As `abi::Direct::proto` has it for an object without a prototype of its own.
            b.iconst(Type::I64, 1)
        };
        let shaped = b.icmp(IntCC::Ne, shape, zero);
        b.guard(shaped, new);
        let waited = births::again(b, shape, proto, new);
        b.jump(made, &[waited]);
        b.switch_to_block(new);
        let taken = births::take(b, record, miss);
        if values == Values::Instance { births::make(b, record, taken, 1, None); } else { births::fill_record(b, record, taken, None); }
        b.jump(made, &[taken]);
    } else {
        let waits = b.icmp(IntCC::Ne, shape, zero);
        b.guard(waits, new);
        let none = b.iconst(Type::I64, 1);
        let waited = births::again(b, shape, none, new);
        // All but the length is as in the image.
        let at = |offset: usize| abi::RECORD_FIELDS as i32 + field(offset);
        let (both, one_more) = (b.iconst(Type::I64, (count as i64) << 32 | count as i64), b.iconst(Type::I32, count as i64 + 1));
        const { assert!(offset_of!(abi::Direct, writable) == offset_of!(abi::Direct, readable) + 4) };
        b.store(MemKind::I64, waited, both, at(offset_of!(abi::Direct, readable)));
        b.store(MemKind::I32, waited, one_more, at(offset_of!(abi::Direct, count)));
        let length = b.iconst(Type::I64, count as i64);
        b.store(MemKind::I64, waited, length, abi::SHORT_ITEMS as i32 + abi::LIST_LENGTH_OFFSET);
        b.jump(made, &[waited]);
        b.switch_to_block(new);
        let taken = births::take(b, record, miss);
        births::fill(b, record, taken);
        b.jump(made, &[taken]);
    }
    b.switch_to_block(made);

    // Nothing failed. The record is complete before what the register held goes, which can be a value.
    for i in 0..count as i64 {
        let from = b.iconst(Type::I64, if matches!(values, Values::Pairs | Values::Instance) { 2 * i + 1 } else { i } * i64::from(abi::WORD_BYTES));
        let from = b.binary(Bin::Iadd, pairs, from);
        let first = if matches!(values, Values::Pairs | Values::Instance) { abi::RECORD_FIELDS } else { abi::SHORT_ELEMENTS };
        let at = b.iconst(Type::I64, i64::from(first) + i * i64::from(abi::WORD_BYTES));
        let at = b.binary(Bin::Iadd, slot, at);
        if values == Values::Taken {
            words::give_into(b, from, at);
        } else {
            let tag = borrowed::tag(b, from);
            words::copy_into(b, from, tag, at);
        }
    }
    let cell = births::word_at(b, regs, to);
    direct::release(b, clear, ctx, regs, to, cell);
    births::put_object(b, cell, slot);
    let made = b.iconst(Type::I32, 1);
    b.ret(&[made]);
    b.switch_to_block(miss);
    let none = b.iconst(Type::I32, 0);
    b.ret(&[none]);
}

#[cfg(all(test, target_pointer_width = "64", target_endian = "little"))]
mod tests {
    use super::*;
    use lumen_codegen::interp::{run, BufferEnv};

    const STACK: usize = 64;
    const REGS: usize = 384;
    const HEAP: usize = 512;
    const HELD: usize = 576;
    const IMAGE: usize = 640;
    const RECORDS: usize = 1024;
    const SLOT: usize = 1536;
    const END: usize = 2560;
    /// Where the words past the head go, behind two values.
    const REST: usize = abi::RECORD_FIELDS as usize + 32;
    const NUMBER: u32 = 1;

    fn put(m: &mut [u8], at: usize, value: u64) { m[at..at + 8].copy_from_slice(&value.to_le_bytes()); }
    fn put32(m: &mut [u8], at: usize, value: u32) { m[at..at + 4].copy_from_slice(&value.to_le_bytes()); }
    fn get(m: &[u8], at: usize) -> u64 { u64::from_le_bytes(m[at..at + 8].try_into().unwrap()) }
    fn get32(m: &[u8], at: usize) -> u32 { u32::from_le_bytes(m[at..at + 4].try_into().unwrap()) }
    fn record() -> usize { RECORDS + NUMBER as usize * size_of::<abi::Birth>() }

    /// Two pairs from register 1 on, with a number and an object that has two owners, and one free slot.
    fn memory() -> Vec<u8> {
        let (words, first) = ((abi::Birth::HEAD + abi::Birth::LEAST) as usize, IMAGE + abi::Birth::WORDS as usize);
        assert!(first + words * 8 <= RECORDS && record() + size_of::<abi::Birth>() <= SLOT);
        let mut m = vec![0; END];
        put(&mut m, 0, STACK as u64);
        put(&mut m, STACK + offset_of!(abi::CallStack, literals), RECORDS as u64);
        put(&mut m, STACK + offset_of!(abi::CallStack, literal_count), 2);
        for (r, tag, bits) in [(2, abi::NUM, 1.5f64.to_bits()), (4, abi::REF, HELD as u64)] {
            put32(&mut m, REGS + r * 16, tag);
            put(&mut m, REGS + r * 16 + 8, bits);
        }
        put32(&mut m, HELD, 2);
        for (n, value) in [7, 9, SLOT as u64].into_iter().enumerate() { put(&mut m, HEAP + n * 8, value); }
        put(&mut m, SLOT + abi::VIEW_OFFSET as usize, 0x77);
        for n in 0..abi::Birth::MOVED as usize { put(&mut m, IMAGE + n * 8, u64::from(abi::VIEW_OFFSET) | (REST as u64) << 32); }
        for n in 0..words { put(&mut m, first + n * 8, n as u64 + 100); }
        put(&mut m, first, 1 | 1 << 32);
        for (offset, value) in [
            (offset_of!(abi::Birth, image), IMAGE), (offset_of!(abi::Birth, left), HEAP), (offset_of!(abi::Birth, due), HEAP + 8),
            (offset_of!(abi::Birth, free), HEAP + 16), (offset_of!(abi::Birth, most), 3),
        ] { put(&mut m, record() + offset, value as u64); }
        put32(&mut m, record() + offset_of!(abi::Birth, at), REST as u32);
        put32(&mut m, record() + offset_of!(abi::Birth, rest), abi::Birth::LEAST);
        m
    }

    fn make(mem: Vec<u8>, to: u64) -> (u64, Vec<u8>) { make_of(mem, to, 1, Values::Pairs) }

    fn make_of(mem: Vec<u8>, to: u64, first: u64, values: Values) -> (u64, Vec<u8>) {
        let mut f = Function::new("record", signature());
        let mut b = FunctionBuilder::new(&mut f);
        let clear = b.func.import_function(Signature::new(vec![Type::I64, Type::I64, Type::I32, Type::I32, Type::I32, Type::I32], vec![Type::I32]), 1);
        emit_record(&mut b, clear, 2, values);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let mut env = BufferEnv { mem };
        let made = run(&f, &mut env, &[0, REGS as u64, to, first, u64::from(NUMBER)]).unwrap()[0];
        (made, env.mem)
    }

    #[test]
    fn a_record_is_the_image_with_its_own_values() {
        // Also into the register of a value, which the record then holds.
        for to in [0, 4] {
            let (made, m) = make(memory(), to);
            assert_eq!(made, 1);
            assert_eq!((get(&m, HEAP), get(&m, HEAP + 16)), (6, 0x77));
            // The head says what it is, and there is no more behind the values.
            assert_eq!(get(&m, SLOT), 1 | 1 << 32);
            for n in 1..abi::Birth::HEAD as usize { assert_eq!(get(&m, SLOT + n * 8), n as u64 + 100); }
            assert_eq!(get(&m, SLOT + REST), 0);
            let values = SLOT + abi::RECORD_FIELDS as usize;
            assert_eq!((get32(&m, values), get(&m, values + 8)), (abi::NUM, 1.5f64.to_bits()));
            assert_eq!((get32(&m, values + 16), get(&m, values + 24)), (abi::REF, HELD as u64));
            assert_eq!(get32(&m, HELD), if to == 4 { 2 } else { 3 });
            let at = REGS + to as usize * 16;
            assert_eq!((get32(&m, at), get(&m, at + 8)), (abi::REF, SLOT as u64));
        }
    }

    #[test]
    fn an_instance_is_made_of_an_image_with_its_prototype() {
        // The object that register 4 holds is a value and, in register 2, the prototype of the pairs from register 3 on.
        let mut m = memory();
        put(&mut m, record() + offset_of!(abi::Birth, proto), HELD as u64);
        for (r, tag, bits) in [(2, abi::REF, HELD as u64), (6, abi::NUM, 2.5f64.to_bits())] {
            put32(&mut m, REGS + r * 16, tag);
            put(&mut m, REGS + r * 16 + 8, bits);
        }
        let (made, after) = make_of(m.clone(), 0, 3, Values::Instance);
        assert_eq!(made, 1);
        assert_eq!((get32(&after, HELD), get(&after, REGS + 8)), (4, SLOT as u64));
        let values = SLOT + abi::RECORD_FIELDS as usize;
        assert_eq!([8, 24].map(|at| get(&after, values + at)), [HELD as u64, 2.5f64.to_bits()]);

        put(&mut m, record() + offset_of!(abi::Birth, proto), SLOT as u64);
        assert_eq!(make_of(m.clone(), 0, 3, Values::Instance), (0, m));
    }

    #[test]
    fn a_list_takes_its_elements_out_of_registers_that_end() {
        for values in [Values::Copied, Values::Taken] {
            let (made, m) = make_of(memory(), 0, 3, values);
            assert_eq!(made, 1);
            assert_eq!((get(&m, SLOT), get(&m, SLOT + abi::VIEW_OFFSET as usize)), (1 | 1 << 32, (SLOT + REST) as u64));
            for n in 0..abi::Birth::LEAST as usize { assert_eq!(get(&m, SLOT + REST + n * 8), u64::from(abi::Birth::HEAD) + n as u64 + 100); }
            let elements = SLOT + abi::SHORT_ELEMENTS as usize;
            // Register 3 is NIL, and 4 an object with two owners.
            assert_eq!((get32(&m, elements), get32(&m, elements + 16), get(&m, elements + 24)), (abi::NIL, abi::REF, HELD as u64));
            let taken = values == Values::Taken;
            assert_eq!(get32(&m, HELD), if taken { 2 } else { 3 });
            assert_eq!(get32(&m, REGS + 4 * 16), if taken { abi::NIL } else { abi::REF });
            assert_eq!((get32(&m, REGS), get(&m, REGS + 8)), (abi::REF, SLOT as u64));
        }
    }

    #[test]
    fn a_list_that_waited_gets_an_owner_a_length_and_elements() {
        const SPARES: usize = SLOT + 512;
        const PLACE: usize = SPARES + size_of::<abi::Spares>();
        const { assert!(PLACE + 8 <= END && SPARES >= SLOT + abi::SHORT_ELEMENTS as usize + 32) };
        let mut m = memory();
        put(&mut m, record() + offset_of!(abi::Birth, shape), (SPARES - abi::Spares::AT as usize) as u64);
        put32(&mut m, SPARES + offset_of!(abi::Spares, count), 1);
        put(&mut m, SPARES + offset_of!(abi::Spares, proto), 1);
        put(&mut m, SPARES + offset_of!(abi::Spares, list), PLACE as u64);
        put(&mut m, PLACE, SLOT as u64);
        put32(&mut m, SLOT + abi::SCRATCH_OFFSET as usize, 77);
        put(&mut m, HEAP + 16, 0);
        let (made, after) = make_of(m.clone(), 0, 3, Values::Copied);
        assert_eq!((made, get32(&after, SPARES), get(&after, REGS + 8), get(&after, HEAP)), (1, 0, SLOT as u64, 7));
        assert_eq!((get32(&after, SLOT), get32(&after, SLOT + abi::SCRATCH_OFFSET as usize)), (1, 0));
        let view = SLOT + abi::RECORD_FIELDS as usize;
        let seen = [offset_of!(abi::Direct, readable), offset_of!(abi::Direct, writable), offset_of!(abi::Direct, count)];
        assert_eq!(seen.map(|at| get32(&after, view + at)), [2, 2, 3]);
        assert_eq!(get(&after, SLOT + abi::SHORT_ITEMS as usize + abi::LIST_LENGTH_OFFSET as usize), 2);
        let elements = SLOT + abi::SHORT_ELEMENTS as usize;
        assert_eq!((get32(&after, elements), get32(&after, elements + 16), get(&after, elements + 24)), (abi::NIL, abi::REF, HELD as u64));
        // When none waits it is made as others are, and there is no slot for that here.
        put32(&mut m, SPARES + offset_of!(abi::Spares, count), 0);
        assert_eq!(make_of(m.clone(), 0, 3, Values::Copied), (0, m));
    }

    #[test]
    fn without_an_image_or_a_slot_nothing_changes() {
        for (at, value) in [
            (STACK + offset_of!(abi::CallStack, literal_count), 1), (record() + offset_of!(abi::Birth, image), 0),
            (HEAP + 16, 0), (HEAP, 1), (record() + offset_of!(abi::Birth, most), 2),
        ] {
            let mut m = memory();
            put(&mut m, at, value);
            assert_eq!(make(m.clone(), 0), (0, m), "{at}");
        }
    }
}
