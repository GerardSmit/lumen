//! Letting an object go that loses its last owner, without the runtime: a record whose fields lie in its slot, a list
//! or tuple whose elements do, a closure or a cell, that no weak handle knows of. What it holds loses an owner, and what dies with that goes the
//! same way. Then the slot is the next free one of its kind. Where these things lie is in an [`abi::Burial`].
//!
//! Everything else is for [`abi::Service::Clear`], whose place [`release`] takes for all code of a module.
use super::{abi, aot_abi, borrowed, Bin, Block, ConvOp, Function, FunctionBuilder, IntCC, MemKind, Refs, Type, Value};
use super::super::births::word_at;
use super::super::program::Build;
use lumen_codegen::{FuncRef, Signature};
use std::mem::offset_of;

const RELEASE: u32 = (1 << 27) + 0x50_0048;
const BURY: u32 = (1 << 27) + 0x50_0049;
/// How deep objects that die with others go this way. The runtime takes no native stack for deeper ones.
const DEEPEST: i64 = 24;

fn field(offset: usize) -> i32 { offset as i32 }

/// Clears registers as [`abi::Service::Clear`] does.
pub(in super::super) fn release(build: &mut Build<'_>, b: &mut FunctionBuilder<'_>, refs: &mut Refs) -> Result<FuncRef, String> {
    use Type::{I32, I64};
    let sig = Signature::new(vec![I64, I64, I32, I32, I32, I32], vec![I32]);
    build.reference(b, refs, RELEASE, sig, |build, sig| {
        let mut f = Function::new("release", sig.clone());
        let mut b = FunctionBuilder::new(&mut f);
        let mut refs = Refs::new();
        let clear = build.clear(&mut b, &mut refs)?;
        let bury = bury(build, &mut b, &mut refs)?;
        emit_release(&mut b, clear, bury);
        b.finish();
        build.module.define_local(RELEASE, &f, &[0, 1], &[], 0, true)
    })
}

/// `(context, registers, register, object, depth)`. The object has one owner, which goes. Answers 1, or 0 with nothing
/// changed. The register is used on the way and holds nothing after that.
fn bury(build: &mut Build<'_>, b: &mut FunctionBuilder<'_>, refs: &mut Refs) -> Result<FuncRef, String> {
    use Type::{I32, I64};
    let sig = Signature::new(vec![I64, I64, I32, I64, I32], vec![I32]);
    build.reference(b, refs, BURY, sig, |build, sig| {
        let mut f = Function::new("bury", sig.clone());
        let mut b = FunctionBuilder::new(&mut f);
        let mut refs = Refs::new();
        let clear = build.clear(&mut b, &mut refs)?;
        // It is declared by now, so this is only the reference to itself.
        let again = bury(build, &mut b, &mut refs)?;
        emit_bury(&mut b, clear, again);
        b.finish();
        build.module.define_local(BURY, &f, &[0, 1], &[], 0, true)
    })
}

fn emit_release(b: &mut FunctionBuilder<'_>, clear: FuncRef, bury: FuncRef) {
    let entry = b.create_entry_block();
    let p = b.block_params(entry).to_vec();
    let (ctx, regs, index, more) = (p[0], p[1], p[2], p[3]);
    let other = b.create_block();
    let zero = b.iconst(Type::I32, 0);
    let one = b.icmp(IntCC::Eq, more, zero);
    b.guard(one, other);
    let cell = word_at(b, regs, index);
    let tag = b.load(MemKind::I32, cell, abi::TAG_OFFSET as i32);
    let reference = b.iconst(Type::I32, i64::from(abi::REF));
    let object = b.icmp(IntCC::Eq, tag, reference);
    b.guard(object, other);
    let bits = b.load(MemKind::I64, cell, abi::BITS_OFFSET as i32);
    let gone = b.call_fn(bury, &[ctx, regs, index, bits, zero])[0];
    b.guard(gone, other);
    empty(b, cell);
    let ok = b.iconst(Type::I32, i64::from(aot_abi::OK));
    b.ret(&[ok]);
    b.switch_to_block(other);
    let status = b.call_fn(clear, &p)[0];
    b.ret(&[status]);
}

fn empty(b: &mut FunctionBuilder<'_>, cell: Value) {
    let nil = b.iconst(Type::I64, 0);
    b.store(MemKind::I64, cell, nil, abi::TAG_OFFSET as i32);
    b.store(MemKind::I64, cell, nil, abi::BITS_OFFSET as i32);
}

/// The word at the address `base` plus what the descriptor says at `offset`.
pub(super) fn at(b: &mut FunctionBuilder<'_>, burial: Value, base: Value, offset: usize) -> Value {
    let delta = b.load(MemKind::I64U32, burial, field(offset));
    b.binary(Bin::Iadd, base, delta)
}

/// Go on where the word at the address `at` is zero.
pub(super) fn nothing(b: &mut FunctionBuilder<'_>, at: Value, miss: Block) {
    let (held, zero) = (b.load(MemKind::I64, at, 0), b.iconst(Type::I64, 0));
    let none = b.icmp(IntCC::Eq, held, zero);
    b.guard(none, miss);
}

fn emit_bury(b: &mut FunctionBuilder<'_>, clear: FuncRef, again: FuncRef) {
    let entry = b.create_entry_block();
    let p = b.block_params(entry).to_vec();
    let (ctx, regs, index, object, depth) = (p[0], p[1], p[2], p[3], p[4]);
    let miss = b.create_block();
    let zero = b.iconst(Type::I64, 0);
    let one = b.iconst(Type::I64, 1);
    let stack = b.load(MemKind::I64, ctx, 0);
    let burial = b.load(MemKind::I64, stack, field(offset_of!(abi::CallStack, burial)));
    let any = b.icmp(IntCC::Ne, burial, zero);
    b.guard(any, miss);
    // One owner, only the implicit weak handle, and no borrow.
    let header = b.load(MemKind::I64, object, 0);
    let alone = b.iconst(Type::I64, 1 | 1 << 32);
    let alone = b.icmp(IntCC::Eq, header, alone);
    b.guard(alone, miss);

    // The address and the number of the words it holds next to each other, and the address of another one or zero.
    let [record, other, cell, whole, list, function, held] = std::array::from_fn(|_| b.create_block());
    let first = b.append_block_param(held, Type::I64);
    let count = b.append_block_param(held, Type::I64);
    let extra = b.append_block_param(held, Type::I64);
    let view = b.load(MemKind::I64, object, abi::VIEW_OFFSET as i32);
    let own = b.load(MemKind::I64, object, abi::RECORD_SHAPE as i32);
    let is_record = b.icmp(IntCC::Ne, own, zero);
    b.brif(is_record, record, &[], other, &[]);

    // A plain object says where it grows. It must have no more than its fields.
    b.switch_to_block(record);
    let grown = b.load(MemKind::I64, view, field(offset_of!(abi::Direct, grown)));
    let grows = b.icmp(IntCC::Ne, grown, zero);
    b.guard(grows, miss);
    let shape = b.load(MemKind::I64, grown, abi::GROWN_SHAPE_OFFSET);
    let lasting = b.iconst(Type::I64, abi::GROWN_LASTING as i64);
    let lasts = b.binary(Bin::Band, shape, lasting);
    let lasts = b.icmp(IntCC::Ne, lasts, zero);
    b.guard(lasts, miss);
    for offset in [offset_of!(abi::Burial, elements), offset_of!(abi::Burial, entries), offset_of!(abi::Burial, rest)] {
        let place = at(b, burial, view, offset);
        nothing(b, place, miss);
    }
    let fields = b.load(MemKind::I64, grown, abi::GROWN_COUNT_OFFSET);
    let start = b.iconst(Type::I64, i64::from(abi::RECORD_FIELDS));
    let start = b.binary(Bin::Iadd, object, start);
    let proto = borrowed::prototype(b, stack, view);
    b.jump(held, &[start, fields, proto]);

    b.switch_to_block(other);
    let odd = b.binary(Bin::Band, view, one);
    let is_cell = b.icmp(IntCC::Ne, odd, zero);
    b.brif(is_cell, cell, &[], whole, &[]);
    b.switch_to_block(cell);
    let start = b.binary(Bin::Isub, view, one);
    b.jump(held, &[start, one, zero]);

    // A list or tuple with nothing but its elements, which has no prototype then.
    b.switch_to_block(whole);
    let shape = b.load(MemKind::I64, view, field(offset_of!(abi::Direct, shape)));
    let [bare, fixed] = [abi::LIST, abi::TUPLE].map(|kind| b.iconst(Type::I64, abi::library_shape(kind, true, false) as i64));
    let (bare, fixed) = (b.icmp(IntCC::Eq, shape, bare), b.icmp(IntCC::Eq, shape, fixed));
    let is_list = b.binary(Bin::Bor, bare, fixed);
    b.brif(is_list, list, &[], function, &[]);
    b.switch_to_block(list);
    for offset in [offset_of!(abi::Burial, entries), offset_of!(abi::Burial, rest)] {
        let place = at(b, burial, view, offset);
        nothing(b, place, miss);
    }
    let elements = at(b, burial, view, offset_of!(abi::Burial, elements));
    let room = b.load(MemKind::I64, elements, 0);
    let inside = b.icmp(IntCC::Slt, room, zero);
    b.guard(inside, miss);
    let start = b.load(MemKind::I64, elements, -abi::LIST_CAPACITY_OFFSET);
    let elements = b.load(MemKind::I64, elements, abi::LIST_LENGTH_OFFSET - abi::LIST_CAPACITY_OFFSET);
    b.jump(held, &[start, elements, zero]);

    // A closure as written, with its captures behind it.
    b.switch_to_block(function);
    let marker = b.load(MemKind::I64, view, field(offset_of!(abi::Direct, length)));
    let three = b.iconst(Type::I64, 3);
    let low = b.binary(Bin::Band, marker, three);
    let closure = b.icmp(IntCC::Eq, low, three);
    b.guard(closure, miss);
    let place = at(b, burial, view, offset_of!(abi::Burial, extras));
    nothing(b, place, miss);
    let (shift, mask) = (b.iconst(Type::I64, 16), b.iconst(Type::I64, 0xffff));
    let captures = b.binary(Bin::Ushr, marker, shift);
    let captures = b.binary(Bin::Band, captures, mask);
    let start = at(b, burial, view, offset_of!(abi::Burial, captures));
    let data = b.load(MemKind::I64, view, field(offset_of!(abi::Direct, data)));
    let (none, inside) = (b.icmp(IntCC::Eq, captures, zero), b.icmp(IntCC::Eq, data, start));
    let here = b.binary(Bin::Bor, none, inside);
    b.guard(here, miss);
    let properties = at(b, burial, view, offset_of!(abi::Burial, properties));
    b.jump(held, &[start, captures, properties]);

    // The heap wants to be asked now and then, and when a chunk gets empty.
    b.switch_to_block(held);
    let names = b.load(MemKind::I64, burial, field(offset_of!(abi::Burial, chunk)));
    let chunk = b.binary(Bin::Band, object, names);
    let list = at(b, burial, chunk, offset_of!(abi::Burial, free));
    let list = b.load(MemKind::I64, list, 0);
    let listed = b.icmp(IntCC::Ne, list, zero);
    b.guard(listed, miss);
    let pushed_at = at(b, burial, list, offset_of!(abi::Burial, pushed));
    let pushed = b.load(MemKind::I64, pushed_at, 0);
    let pushed = b.binary(Bin::Iadd, pushed, one);
    let most = b.load(MemKind::I64U32, burial, field(offset_of!(abi::Burial, most)));
    let below = b.icmp(IntCC::Ult, pushed, most);
    b.guard(below, miss);
    let used_at = at(b, burial, chunk, offset_of!(abi::Burial, used));
    let used = b.load(MemKind::I32, used_at, 0);
    let single = b.iconst(Type::I32, 1);
    let shared = b.icmp(IntCC::Ugt, used, single);
    b.guard(shared, miss);

    // From here on it is dead. The counts are right before anything else dies.
    let dead = b.iconst(Type::I32, 0);
    b.store(MemKind::I32, object, dead, abi::STRONG_OFFSET);
    b.store(MemKind::I64, pushed_at, pushed, 0);
    let used = b.binary(Bin::Isub, used, single);
    b.store(MemKind::I32, used_at, used, 0);
    let left_at = at(b, burial, chunk, offset_of!(abi::Burial, left));
    let left_at = b.load(MemKind::I64, left_at, 0);
    let left = b.load(MemKind::I64, left_at, 0);
    let left = b.binary(Bin::Iadd, left, one);
    b.store(MemKind::I64, left_at, left, 0);

    let [head, body, last, final_word, free] = std::array::from_fn(|_| b.create_block());
    let n = b.append_block_param(head, Type::I64);
    b.jump(head, &[zero]);
    b.switch_to_block(head);
    let more = b.icmp(IntCC::Ult, n, count);
    b.brif(more, body, &[], last, &[]);
    b.switch_to_block(body);
    let word = b.scaled_addr(first, n, i64::from(abi::WORD_BYTES));
    let deeper = Deeper { ctx, regs, index, depth, clear, again };
    deeper.release(b, word);
    let next = b.binary(Bin::Iadd, n, one);
    b.jump(head, &[next]);
    b.switch_to_block(last);
    let has = b.icmp(IntCC::Ne, extra, zero);
    b.brif(has, final_word, &[], free, &[]);
    b.switch_to_block(final_word);
    deeper.release(b, extra);
    b.jump(free, &[]);

    // A slot without any count is a free one.
    b.switch_to_block(free);
    b.store(MemKind::I64, object, zero, 0);
    let next = b.load(MemKind::I64, list, 0);
    b.store(MemKind::I64, object, next, abi::VIEW_OFFSET as i32);
    b.store(MemKind::I64, list, object, 0);
    let done = b.iconst(Type::I32, 1);
    b.ret(&[done]);
    b.switch_to_block(miss);
    let not = b.iconst(Type::I32, 0);
    b.ret(&[not]);
}

/// How what an object holds goes with it.
struct Deeper { ctx: Value, regs: Value, index: Value, depth: Value, clear: FuncRef, again: FuncRef }

impl Deeper {
    /// The word at the address `word` loses its value, and nothing reads it again.
    fn release(&self, b: &mut FunctionBuilder<'_>, word: Value) {
        let [counted, fewer, last, nested, service, done] = std::array::from_fn(|_| b.create_block());
        let head = b.load(MemKind::I64, word, abi::TAG_OFFSET as i32);
        let tag = b.convert(ConvOp::Wrap, Type::I32, head);
        let reference = b.iconst(Type::I32, i64::from(abi::REF));
        let plain = b.icmp(IntCC::Ult, tag, reference);
        b.brif(plain, done, &[], counted, &[]);
        b.switch_to_block(counted);
        let bits = b.load(MemKind::I64, word, abi::BITS_OFFSET as i32);
        let owners = b.load(MemKind::I32, bits, abi::STRONG_OFFSET);
        let one = b.iconst(Type::I32, 1);
        let dies = b.icmp(IntCC::Eq, owners, one);
        b.brif(dies, last, &[], fewer, &[]);
        b.switch_to_block(fewer);
        let sticky = b.iconst(Type::I32, i64::from(abi::STRONG_STICKY as i32));
        let counts = b.icmp(IntCC::Ne, owners, sticky);
        let less = b.binary(Bin::Isub, owners, counts);
        b.store(MemKind::I32, bits, less, abi::STRONG_OFFSET);
        b.jump(done, &[]);

        b.switch_to_block(last);
        let deepest = b.iconst(Type::I32, DEEPEST);
        let shallow = b.icmp(IntCC::Ult, self.depth, deepest);
        let object = b.icmp(IntCC::Eq, tag, reference);
        let here = b.binary(Bin::Band, shallow, object);
        b.brif(here, nested, &[], service, &[]);
        b.switch_to_block(nested);
        let depth = b.binary(Bin::Iadd, self.depth, one);
        let gone = b.call_fn(self.again, &[self.ctx, self.regs, self.index, bits, depth])[0];
        b.brif(gone, done, &[], service, &[]);
        // The register that is cleared has room for it.
        b.switch_to_block(service);
        let cell = word_at(b, self.regs, self.index);
        b.store(MemKind::I64, cell, head, abi::TAG_OFFSET as i32);
        b.store(MemKind::I64, cell, bits, abi::BITS_OFFSET as i32);
        let zero = b.iconst(Type::I32, 0);
        b.call_fn(self.clear, &[self.ctx, self.regs, self.index, zero, zero, zero]);
        b.jump(done, &[]);
        b.switch_to_block(done);
    }
}

#[cfg(all(test, target_pointer_width = "64", target_endian = "little"))]
mod tests {
    use super::*;
    use lumen_codegen::{interp::{run, BufferEnv, Env}, ExtFunc};

    const STACK: usize = 64;
    const BURIAL: usize = 512;
    const REGS: usize = 640;
    const LEFT: usize = 704;
    const LIST: usize = 768;
    /// The chunk starts at a power of two, and so do the offsets that name the parts of its header.
    const CHUNK: usize = 4096;
    const FREE: u32 = 0;
    const COUNTED: u32 = 8;
    const USED: u32 = 16;
    const PUSHED: u32 = 8;
    /// Behind the view of a table and of a function.
    const ELEMENTS: u32 = 128;
    const ENTRIES: u32 = 168;
    const REST: u32 = 144;
    const PROTO: u32 = 152;
    const EXTRAS: u32 = 128;
    const PROPERTIES: u32 = 136;
    const CAPTURES: u32 = 152;
    const GROWN: usize = 176;
    const CLEAR: u32 = 1;
    const AGAIN: u32 = 2;

    fn sig(params: Vec<Type>) -> Signature { Signature::new(params, vec![Type::I32]) }

    /// Memory whose `again` runs the function itself and whose service notes the word it was to clear.
    struct Heap<'f> { mem: BufferEnv, bury: &'f Function, cleared: Vec<(u32, u64)> }

    impl Env for Heap<'_> {
        fn load(&mut self, addr: u64, bytes: u32) -> u64 { self.mem.load(addr, bytes) }
        fn store(&mut self, addr: u64, bytes: u32, value: u64) { self.mem.store(addr, bytes, value) }
        fn call(&mut self, f: &ExtFunc, _: &Signature, args: &[u64]) -> Result<Vec<u64>, u32> {
            if f.id == AGAIN { let bury = self.bury; return run(bury, self, args); }
            assert_eq!((f.id, args), (CLEAR, &[0, REGS as u64, 1, 0, 0, 0][..]));
            let at = REGS as u64 + 16;
            let word = (self.load(at, 4) as u32, self.load(at + 8, 8));
            self.cleared.push(word);
            self.store(at, 8, 0);
            self.store(at + 8, 8, 0);
            Ok(vec![0])
        }
        fn call_indirect(&mut self, _: &Signature, _: u64, _: &[u64]) -> Result<Vec<u64>, u32> { unreachable!() }
    }

    fn put(m: &mut [u8], at: usize, value: u64) { m[at..at + 8].copy_from_slice(&value.to_le_bytes()); }
    fn put32(m: &mut [u8], at: usize, value: u32) { m[at..at + 4].copy_from_slice(&value.to_le_bytes()); }
    fn get(m: &[u8], at: usize) -> u64 { u64::from_le_bytes(m[at..at + 8].try_into().unwrap()) }
    fn get32(m: &[u8], at: usize) -> u32 { u32::from_le_bytes(m[at..at + 4].try_into().unwrap()) }
    fn slot(n: usize) -> usize { CHUNK + 512 + n * 512 }

    fn memory() -> Vec<u8> {
        let mut m = vec![0; 2 * CHUNK];
        put(&mut m, 0, STACK as u64);
        put(&mut m, STACK + offset_of!(abi::CallStack, burial), BURIAL as u64);
        put(&mut m, STACK + offset_of!(abi::CallStack, prototype), u64::from(PROTO));
        put(&mut m, BURIAL + offset_of!(abi::Burial, chunk), !(CHUNK as u64 - 1));
        for (offset, value) in [
            (offset_of!(abi::Burial, free), FREE), (offset_of!(abi::Burial, left), COUNTED), (offset_of!(abi::Burial, used), USED),
            (offset_of!(abi::Burial, pushed), PUSHED), (offset_of!(abi::Burial, most), 100),
            (offset_of!(abi::Burial, elements), ELEMENTS), (offset_of!(abi::Burial, entries), ENTRIES), (offset_of!(abi::Burial, rest), REST),
            (offset_of!(abi::Burial, extras), EXTRAS),
            (offset_of!(abi::Burial, properties), PROPERTIES), (offset_of!(abi::Burial, captures), CAPTURES),
        ] { put32(&mut m, BURIAL + offset, value); }
        put(&mut m, CHUNK + FREE as usize, LIST as u64);
        put(&mut m, CHUNK + COUNTED as usize, LEFT as u64);
        put32(&mut m, CHUNK + USED as usize, 9);
        put(&mut m, LIST, 0x77);
        put(&mut m, LEFT, 40);
        m
    }

    fn word(m: &mut [u8], at: usize, tag: u32, bits: u64) { put32(m, at, tag); put(m, at + 8, bits); }

    /// A record in slot `n` with these fields, whose table is 256 bytes behind its start.
    fn record(m: &mut [u8], n: usize, fields: &[(u32, u64)]) {
        let (at, view) = (slot(n), slot(n) + 256);
        put(m, at, 1 | 1 << 32);
        put(m, at + abi::VIEW_OFFSET as usize, view as u64);
        put(m, at + abi::RECORD_SHAPE as usize, 0x1230);
        put(m, view + offset_of!(abi::Direct, grown), (view + GROWN) as u64);
        put(m, view + GROWN + abi::GROWN_SHAPE_OFFSET as usize, 0x1230 | abi::GROWN_LASTING);
        put(m, view + GROWN + abi::GROWN_COUNT_OFFSET as usize, fields.len() as u64);
        for (i, &(tag, bits)) in fields.iter().enumerate() { word(m, at + abi::RECORD_FIELDS as usize + i * 16, tag, bits); }
    }

    /// What burying the object in slot 0 answers, the memory after that, and what the service was given.
    fn bury(mem: Vec<u8>) -> (u64, Vec<u8>, Vec<(u32, u64)>) {
        use Type::{I32, I64};
        let mut f = Function::new("bury", sig(vec![I64, I64, I32, I64, I32]));
        let mut b = FunctionBuilder::new(&mut f);
        let clear = b.func.import_function(sig(vec![I64, I64, I32, I32, I32, I32]), CLEAR);
        let again = b.func.import_function(sig(vec![I64, I64, I32, I64, I32]), AGAIN);
        emit_bury(&mut b, clear, again);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let mut env = Heap { mem: BufferEnv { mem }, bury: &f, cleared: vec![] };
        let gone = run(&f, &mut env, &[0, REGS as u64, 1, slot(0) as u64, 0]).unwrap()[0];
        (gone, env.mem.mem, env.cleared)
    }

    #[test]
    fn a_record_goes_with_what_only_it_holds() {
        let mut m = memory();
        // A number, a record of its own, one with four owners, a text, and the last owner of something else.
        record(&mut m, 0, &[(abi::NUM, 7), (abi::REF, slot(1) as u64), (abi::REF, slot(2) as u64), (abi::TEXT, slot(3) as u64), (abi::REF, slot(4) as u64)]);
        record(&mut m, 1, &[(abi::REF, slot(2) as u64)]);
        put(&mut m, slot(2), 4 | 1 << 32);
        put(&mut m, slot(3), 1);
        put(&mut m, slot(4), 1 | 2 << 32);
        word(&mut m, slot(0) + 256 + PROTO as usize, abi::REF, slot(2) as u64);
        let (gone, m, cleared) = bury(m);
        assert_eq!(gone, 1);
        assert_eq!(cleared, [(abi::TEXT, slot(3) as u64), (abi::REF, slot(4) as u64)]);
        assert_eq!(get32(&m, slot(2)), 1, "three owners went");
        // Both slots are free, the outer one first.
        assert_eq!((get(&m, slot(0)), get(&m, slot(1))), (0, 0));
        assert_eq!((get(&m, LIST), get(&m, slot(0) + 8), get(&m, slot(1) + 8)), (slot(0) as u64, slot(1) as u64, 0x77));
        assert_eq!((get(&m, LIST + PUSHED as usize), get32(&m, CHUNK + USED as usize), get(&m, LEFT)), (2, 7, 42));
    }

    #[test]
    fn closures_and_cells_go_with_what_they_hold() {
        for captures in [None, Some(0), Some(2)] {
            let mut m = memory();
            let (at, view) = (slot(0), slot(0) + 80);
            put(&mut m, at, 1 | 1 << 32);
            put(&mut m, slot(2), 5 | 1 << 32);
            let first = match captures {
                None => { put(&mut m, at + 8, at as u64 + 48 + 1); at + 48 }
                Some(n) => {
                    put(&mut m, at + 8, view as u64);
                    put(&mut m, view + offset_of!(abi::Direct, length), abi::closure_marker(3, n));
                    if n != 0 { put(&mut m, view + offset_of!(abi::Direct, data), view as u64 + u64::from(CAPTURES)); }
                    view + CAPTURES as usize
                }
            };
            let count = captures.unwrap_or(1);
            for i in 0..usize::from(count) { word(&mut m, first + i * 16, abi::REF, slot(2) as u64); }
            let (gone, after, cleared) = bury(m.clone());
            assert_eq!((gone, cleared.len(), get32(&after, slot(2))), (1, 0, 5 - u32::from(count)));
            assert_eq!(get(&after, LIST), at as u64);
            // With something bound, or captures elsewhere, it is for the runtime.
            if captures.is_some() {
                for (offset, value) in [(EXTRAS as usize, 1), (offset_of!(abi::Direct, length), 8)] {
                    let mut m = m.clone();
                    put(&mut m, view + offset, value);
                    assert_eq!(bury(m.clone()), (0, m, vec![]));
                }
            }
        }
    }

    #[test]
    fn a_list_goes_with_the_elements_in_its_slot() {
        for kind in [abi::LIST, abi::TUPLE] {
            let mut m = memory();
            let (at, view) = (slot(0), slot(0) + 256);
            put(&mut m, at, 1 | 1 << 32);
            put(&mut m, at + 8, view as u64);
            put(&mut m, view + offset_of!(abi::Direct, shape), abi::library_shape(kind, true, false));
            let first = at + abi::RECORD_FIELDS as usize;
            let storage = view + ELEMENTS as usize - abi::LIST_CAPACITY_OFFSET as usize;
            put(&mut m, storage, first as u64);
            put(&mut m, storage + abi::LIST_CAPACITY_OFFSET as usize, 4 | abi::LIST_IN_SLOT);
            put(&mut m, storage + abi::LIST_LENGTH_OFFSET as usize, 2);
            // Past the end nothing counts.
            for i in 0..3 { word(&mut m, first + i * 16, abi::REF, slot(2) as u64); }
            put(&mut m, slot(2), 5 | 1 << 32);
            let (gone, after, cleared) = bury(m.clone());
            assert_eq!((gone, cleared.len(), get32(&after, slot(2)), get(&after, LIST)), (1, 0, 3, at as u64));
            for (place, value) in [
                (storage + abi::LIST_CAPACITY_OFFSET as usize, 4), (view + REST as usize, 1), (view + ENTRIES as usize, 1),
                (view + offset_of!(abi::Direct, shape), abi::library_shape(kind, true, true)),
            ] {
                let mut m = m.clone();
                put(&mut m, place, value);
                assert_eq!(bury(m.clone()), (0, m, vec![]), "{place} {value}");
            }
        }
    }

    #[test]
    fn what_the_runtime_has_to_see_changes_nothing() {
        let (at, view) = (slot(0), slot(0) + 256);
        for (place, value) in [
            (STACK + offset_of!(abi::CallStack, burial), 0), (at, 2 | 1 << 32), (at, 1 | 2 << 32), (at, 1 | 1 << 32 | 1 << 48),
            (view + offset_of!(abi::Direct, grown), 0), (view + GROWN + abi::GROWN_SHAPE_OFFSET as usize, 0x1230),
            (view + ELEMENTS as usize, 1), (view + ENTRIES as usize, 1), (view + REST as usize, 1),
            (CHUNK + FREE as usize, 0), (LIST + PUSHED as usize, 99), (CHUNK + USED as usize, 1), (at + abi::RECORD_SHAPE as usize, 0),
        ] {
            let mut m = memory();
            record(&mut m, 0, &[(abi::REF, slot(2) as u64)]);
            put(&mut m, slot(2), 2 | 1 << 32);
            put(&mut m, place, value);
            assert_eq!(bury(m.clone()), (0, m, vec![]), "{place} {value}");
        }
    }
}
