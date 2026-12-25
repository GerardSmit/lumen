//! A read of a field whose place met other shapes last than the one it gets. The runtime keeps what such reads
//! gave for the whole program, by shape and name (see [`abi::Lookup`]): the slot of the field, a value a
//! prototype has, or NIL for a field found nowhere. One helper takes that for every place of a module. A
//! getter stays with the service.
use super::{abi, borrowed, direct, emit, words, Bin, FunctionBuilder, IntCC, Lower, MemKind, Type, Value};
use lumen_codegen::{ConvOp, Function, Signature};
use std::mem::offset_of;

const FIND: u32 = (1 << 27) + 0x50_0012;

/// `(context, registers, destination, object, name)`, the last three as I32. Answers whether it read.
fn signature() -> Signature {
    use Type::{I32, I64};
    Signature::new(vec![I64, I64, I32, I32, I32], vec![I32])
}

impl Lower<'_, '_, '_> {
    /// `dst = on.name` as the runtime found it for the shape before. The I32 result is 1 then. Otherwise
    /// nothing changed.
    pub(super) fn find_field(&mut self, dst: u32, on: u32, name: u32) -> Result<Value, String> {
        self.record_rules()?;
        let helper = self.build.reference(&mut self.b, &mut self.refs, FIND, signature(), |build, sig| {
            let mut f = Function::new("find_field", sig.clone());
            let mut body = FunctionBuilder::new(&mut f);
            emit_find(&mut body);
            body.finish();
            build.module.define_local(FIND, &f, &[0, 1], &[], 0, true)
        })?;
        let args = [self.ctx, self.base, self.int(dst), self.int(on), self.int(name)];
        Ok(self.b.call_fn(helper, &args)[0])
    }
}

fn emit_find(b: &mut FunctionBuilder<'_>) {
    let field = |offset: usize| offset as i32;
    let entry = b.create_entry_block();
    let p = b.block_params(entry).to_vec();
    let (ctx, regs, dst, on, name) = (p[0], p[1], p[2], p[3], p[4]);
    let miss = b.create_block();
    let word_at = |b: &mut FunctionBuilder<'_>, r: Value| {
        let wide = b.convert(ConvOp::Uext, Type::I64, r);
        b.scaled_addr(regs, wide, i64::from(abi::WORD_BYTES))
    };
    let object = word_at(b, on);
    let object = borrowed::object(b, object, miss);
    let fields = borrowed::fields(b, object, miss);
    let stack = b.load(MemKind::I64, ctx, 0);
    let first = b.load(MemKind::I64, stack, field(offset_of!(abi::CallStack, lookups)));
    let zero = b.iconst(Type::I64, 0);
    let any = b.icmp(IntCC::Ne, first, zero);
    b.guard(any, miss);

    // As `Lookup::key` and `Lookup::index` have it.
    let shape = fields.shape;
    let rules = b.load(MemKind::I64, stack, field(offset_of!(abi::CallStack, rules)));
    let half = b.iconst(Type::I64, 32);
    let rules = b.binary(Bin::Ishl, rules, half);
    let name = b.convert(ConvOp::Uext, Type::I64, name);
    let key = b.binary(Bin::Bor, rules, name);
    let sum = b.binary(Bin::Iadd, shape, key);
    let spread = b.iconst(Type::I64, abi::Lookup::SPREAD as i64);
    let mixed = b.binary(Bin::Imul, sum, spread);
    let shift = b.iconst(Type::I64, i64::from(abi::Lookup::SHIFT));
    let high = b.binary(Bin::Ushr, mixed, shift);
    let mask = b.load(MemKind::I64, stack, field(offset_of!(abi::CallStack, lookup_mask)));
    let index = b.binary(Bin::Band, high, mask);
    let record = b.scaled_addr(first, index, std::mem::size_of::<abi::Lookup>() as i64);
    let (kept_shape, kept_key) = (
        b.load(MemKind::I64, record, field(offset_of!(abi::Lookup, shape))),
        b.load(MemKind::I64, record, field(offset_of!(abi::Lookup, key))),
    );
    let tests = [
        b.icmp(IntCC::Ne, shape, zero),
        b.icmp(IntCC::Eq, shape, kept_shape),
        b.icmp(IntCC::Eq, key, kept_key),
    ];
    let hit = emit::all(b, &tests);
    b.guard(hit, miss);

    let (own, inherited, found) = (b.create_block(), b.create_block(), b.create_block());
    let at = b.append_block_param(found, Type::I64);
    let kind = b.load(MemKind::I32, record, field(offset_of!(abi::Lookup, kind)));
    let slot = b.iconst(Type::I32, i64::from(abi::LOOKUP_SLOT));
    let in_slot = b.icmp(IntCC::Eq, kind, slot);
    b.brif(in_slot, own, &[], inherited, &[]);

    b.switch_to_block(own);
    let place = b.load(MemKind::I64, record, field(offset_of!(abi::Lookup, value)) + abi::BITS_OFFSET as i32);
    let word = b.scaled_addr(fields.slots, place, i64::from(abi::WORD_BYTES));
    b.jump(found, &[word]);

    b.switch_to_block(inherited);
    let value = b.iconst(Type::I32, i64::from(abi::LOOKUP_VALUE));
    // Only a table has the shape of a record, so the view is that of one.
    let view = b.load(MemKind::I64, object, abi::VIEW_OFFSET as i32);
    let (proto, kept_proto) = (
        b.load(MemKind::I64, view, field(offset_of!(abi::Direct, proto))),
        b.load(MemKind::I64, record, field(offset_of!(abi::Lookup, proto))),
    );
    let counter = b.load(MemKind::I64, stack, field(offset_of!(abi::CallStack, changes)));
    let now = b.load(MemKind::I32, counter, 0);
    let then = b.load(MemKind::I32, record, field(offset_of!(abi::Lookup, changes)));
    let tests = [
        b.icmp(IntCC::Eq, kind, value),
        b.icmp(IntCC::Eq, proto, kept_proto),
        b.icmp(IntCC::Eq, now, then),
    ];
    let holds = emit::all(b, &tests);
    b.guard(holds, miss);
    let offset = b.iconst(Type::I64, offset_of!(abi::Lookup, value) as i64);
    let word = b.binary(Bin::Iadd, record, offset);
    b.jump(found, &[word]);

    // The value has another owner than the destination, which may hold the object itself.
    b.switch_to_block(found);
    borrowed::present(b, at, miss);
    let tag = borrowed::tag(b, at);
    let to = word_at(b, dst);
    let ready = b.create_block();
    direct::vacate(b, to, ready, miss);
    b.switch_to_block(ready);
    words::copy_into(b, at, tag, to);
    let read = b.iconst(Type::I32, 1);
    b.ret(&[read]);
    b.switch_to_block(miss);
    let missed = b.iconst(Type::I32, 0);
    b.ret(&[missed]);
}

#[cfg(all(test, target_pointer_width = "64"))]
mod tests {
    use super::*;
    use lumen_codegen::interp::{run, BufferEnv};

    const STACK: usize = 64;
    const COUNTER: usize = 512;
    const REGS: usize = 576;
    const BOX: usize = 640;
    const VIEW: usize = 704;
    const SLOTS: usize = 832;
    const OTHER: usize = 896;
    const RECORDS: usize = 960;
    const COUNT: u64 = 4;
    const SHAPE: u64 = 0x1230;
    const NAME: u32 = 9;

    fn put(mem: &mut [u8], at: usize, value: u64) { mem[at..at + 8].copy_from_slice(&value.to_le_bytes()); }
    fn put32(mem: &mut [u8], at: usize, value: u32) { mem[at..at + 4].copy_from_slice(&value.to_le_bytes()); }
    fn get(mem: &[u8], at: usize) -> u64 { u64::from_le_bytes(mem[at..at + 8].try_into().unwrap()) }
    fn record() -> usize { RECORDS + 64 * abi::Lookup::index(SHAPE, abi::Lookup::key(NAME, 0), COUNT - 1) as usize }

    /// An object with two fields in register 1 and a record of `kind` for its shape.
    fn memory(kind: u32, value: abi::Word) -> Vec<u8> {
        let mut m = vec![0; RECORDS + 64 * COUNT as usize];
        put(&mut m, 0, STACK as u64);
        put(&mut m, STACK + offset_of!(abi::CallStack, lookups), RECORDS as u64);
        put(&mut m, STACK + offset_of!(abi::CallStack, lookup_mask), COUNT - 1);
        put(&mut m, STACK + offset_of!(abi::CallStack, changes), COUNTER as u64);
        put32(&mut m, COUNTER, 5);
        put32(&mut m, REGS, abi::INT);
        put(&mut m, REGS + 8, 77);
        put32(&mut m, REGS + 16, abi::REF);
        put(&mut m, REGS + 24, BOX as u64);
        put32(&mut m, BOX + abi::STRONG_OFFSET as usize, 2);
        put32(&mut m, OTHER + abi::STRONG_OFFSET as usize, 3);
        put(&mut m, BOX + abi::VIEW_OFFSET as usize, VIEW as u64);
        put(&mut m, VIEW + offset_of!(abi::Direct, shape), SHAPE);
        put(&mut m, VIEW + offset_of!(abi::Direct, proto), 0x40);
        put(&mut m, VIEW + offset_of!(abi::Direct, slots), SLOTS as u64);
        put32(&mut m, SLOTS + 16, abi::INT);
        put(&mut m, SLOTS + 24, 42);
        let r = record();
        put(&mut m, r + offset_of!(abi::Lookup, shape), SHAPE);
        put(&mut m, r + offset_of!(abi::Lookup, key), u64::from(NAME));
        put(&mut m, r + offset_of!(abi::Lookup, proto), 0x40);
        put32(&mut m, r + offset_of!(abi::Lookup, changes), 5);
        put32(&mut m, r + offset_of!(abi::Lookup, kind), kind);
        put32(&mut m, r + offset_of!(abi::Lookup, value), value.tag);
        put(&mut m, r + offset_of!(abi::Lookup, value) + abi::BITS_OFFSET as usize, value.bits);
        m
    }

    fn find(mem: Vec<u8>, dst: u64) -> (u64, Vec<u8>) {
        let mut f = Function::new("find", signature());
        let mut b = FunctionBuilder::new(&mut f);
        emit_find(&mut b);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let mut env = BufferEnv { mem };
        let result = run(&f, &mut env, &[0, REGS as u64, dst, 1, u64::from(NAME)]).unwrap()[0];
        (result, env.mem)
    }

    fn slot(n: u64) -> abi::Word { abi::Word { tag: abi::NIL, aux: 0, bits: n } }
    fn reference() -> abi::Word { abi::Word { tag: abi::REF, aux: 0, bits: OTHER as u64 } }

    #[test]
    fn a_slot_an_inherited_value_and_an_absent_field_are_read() {
        let (read, m) = find(memory(abi::LOOKUP_SLOT, slot(1)), 0);
        assert_eq!((read, get(&m, REGS) as u32, get(&m, REGS + 8)), (1, abi::INT, 42));
        let (read, m) = find(memory(abi::LOOKUP_VALUE, abi::Word::NIL), 0);
        assert_eq!((read, get(&m, REGS) as u32), (1, abi::NIL));
        let (read, m) = find(memory(abi::LOOKUP_VALUE, reference()), 0);
        assert_eq!((read, get(&m, REGS) as u32, get(&m, REGS + 8)), (1, abi::REF, OTHER as u64));
        assert_eq!(get(&m, OTHER + abi::STRONG_OFFSET as usize) as u32, 4);
        // Over the object itself, which has another owner.
        let (read, m) = find(memory(abi::LOOKUP_SLOT, slot(1)), 1);
        assert_eq!((read, get(&m, REGS + 24), get(&m, BOX + abi::STRONG_OFFSET as usize) as u32), (1, 42, 1));
    }

    #[test]
    fn a_record_is_read_at_its_own_address() {
        let mut m = memory(abi::LOOKUP_SLOT, slot(1));
        m.resize(2048, 0);
        // The object moves to where its fields fit behind it. Its view names another shape.
        const RECORD: usize = 1536;
        put(&mut m, REGS + 24, RECORD as u64);
        put32(&mut m, RECORD + abi::STRONG_OFFSET as usize, 2);
        put(&mut m, RECORD + abi::VIEW_OFFSET as usize, VIEW as u64);
        put(&mut m, VIEW + offset_of!(abi::Direct, shape), 0x7770);
        put(&mut m, RECORD + abi::RECORD_SHAPE as usize, SHAPE);
        put32(&mut m, RECORD + abi::RECORD_FIELDS as usize + 16, abi::INT);
        put(&mut m, RECORD + abi::RECORD_FIELDS as usize + 24, 43);
        let (read, m) = find(m, 0);
        assert_eq!((read, get(&m, REGS) as u32, get(&m, REGS + 8)), (1, abi::INT, 43));
    }

    #[test]
    fn anything_else_changes_nothing() {
        let unchanged = |m: Vec<u8>, dst: u64, why: &str| assert_eq!(find(m.clone(), dst), (0, m), "{why}");
        unchanged(memory(abi::LOOKUP_GETTER, reference()), 0, "a getter");
        let lookup = |f: usize| record() + f;
        for (at, value) in [
            (COUNTER, 6), (REGS + 16, abi::INT), (VIEW + offset_of!(abi::Direct, proto), 1),
            (VIEW + offset_of!(abi::Direct, shape), 0), (lookup(offset_of!(abi::Lookup, key)), 8),
            (lookup(offset_of!(abi::Lookup, shape)), 0x1240), (STACK + offset_of!(abi::CallStack, lookups), 0),
            (STACK + offset_of!(abi::CallStack, rules), 1),
        ] {
            let mut m = memory(abi::LOOKUP_VALUE, abi::Word::NIL);
            put32(&mut m, at, value);
            unchanged(m, 0, &format!("a change at {at}"));
        }
        let mut m = memory(abi::LOOKUP_SLOT, slot(1));
        put32(&mut m, SLOTS + 16, abi::HOLE);
        unchanged(m, 0, "a hole");
        // The last owner of an object lets go of it in the service.
        let mut m = memory(abi::LOOKUP_SLOT, slot(1));
        put32(&mut m, BOX + abi::STRONG_OFFSET as usize, 1);
        unchanged(m, 1, "the last owner");
    }
}
