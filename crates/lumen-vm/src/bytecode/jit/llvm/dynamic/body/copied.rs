//! Copying the fields of a record into a new one without the runtime. What the runtime found out about the shape of
//! the source is kept by that shape (see [`abi::LOOKUP_COPY`]): a table of it that holds nothing else is copied word
//! by word, and the new record has that shape at once.
use super::{abi, added, borrowed, emit, found, released, words, Bin, Function, FunctionBuilder, IntCC, Intrinsic, Lower, MemKind, Rules, Service, Type, Value};
use super::super::births::word_at;
use lumen_codegen::Signature;
use std::mem::offset_of;

const COPY: u32 = super::super::helpers::COPY_FIELDS;

/// `(context, registers, target, source)`, the last two as I32. Answers 1, or 0 with nothing changed.
fn signature() -> Signature {
    use Type::{I32, I64};
    Signature::new(vec![I64, I64, I32, I32], vec![I32])
}

impl Lower<'_, '_, '_> {
    /// Copy the properties of the value in the register after `at` into the object in `at`, which `dst` gets, too.
    pub(super) fn copy_fields(&mut self, dst: u32, at: u32) -> Result<(), String> {
        let service = |l: &mut Self| l.call(Service::Intrinsic, dst, at, 2, Intrinsic::CopyProperties as u32);
        if self.cold() || self.rules.has(Rules::NIL_REMOVES) || self.rules.has(Rules::FIELD_ROLES) { return service(self); }
        self.record_rules()?;
        let helper = self.build.reference(&mut self.b, &mut self.refs, COPY, signature(), |build, sig| {
            let mut f = Function::new("copy_fields", sig.clone());
            let mut b = FunctionBuilder::new(&mut f);
            emit_copy(&mut b);
            b.finish();
            build.module.define_local(COPY, &f, &[0, 1], &[], 0, true)
        })?;
        let args = [self.ctx, self.base, self.int(at), self.int(at + 1)];
        let copied = self.b.call_fn(helper, &args)[0];
        let other = self.b.create_block();
        self.check(copied, other);
        self.copy(dst, at)?;
        self.or(other, service)
    }
}

/// Run what `body` writes for every number below `count`.
fn each(b: &mut FunctionBuilder<'_>, count: Value, body: impl FnOnce(&mut FunctionBuilder<'_>, Value)) {
    let [head, run, done] = std::array::from_fn(|_| b.create_block());
    let i = b.append_block_param(head, Type::I64);
    let zero = b.iconst(Type::I64, 0);
    b.jump(head, &[zero]);
    b.switch_to_block(head);
    let more = b.icmp(IntCC::Ult, i, count);
    b.brif(more, run, &[], done, &[]);
    b.switch_to_block(run);
    body(b, i);
    let one = b.iconst(Type::I64, 1);
    let next = b.binary(Bin::Iadd, i, one);
    b.jump(head, &[next]);
    b.switch_to_block(done);
}

fn emit_copy(b: &mut FunctionBuilder<'_>) {
    let field = |offset: usize| offset as i32;
    let entry = b.create_entry_block();
    let p = b.block_params(entry).to_vec();
    let (ctx, regs, to, from) = (p[0], p[1], p[2], p[3]);
    let miss = b.create_block();
    let (target, source) = (word_at(b, regs, to), word_at(b, regs, from));
    let (into, of) = (borrowed::object(b, target, miss), borrowed::object(b, source, miss));
    let borrowed::Told { shape, proto: alone, slots: first, view } = borrowed::told(b, of, miss);
    let name = b.iconst(Type::I32, 0);
    let (stack, record) = found::probe(b, ctx, shape, name, abi::Lookup::COPIES, miss);

    // The source has the fields of its shape alone, and the target has none but room for them.
    let kind = b.load(MemKind::I32, record, field(offset_of!(abi::Lookup, kind)));
    let root = b.load(MemKind::I64, record, field(offset_of!(abi::Lookup, proto)));
    let count = b.load(MemKind::I64U32, record, field(offset_of!(abi::Lookup, value) + abi::AUX_OFFSET as usize));
    let empty = b.load(MemKind::I64, into, abi::RECORD_SHAPE as i32);
    let room = b.load(MemKind::I64U32, into, abi::RECORD_ROOM as i32);
    let burial = b.load(MemKind::I64, stack, field(offset_of!(abi::CallStack, burial)));
    let (wanted, zero) = (b.iconst(Type::I32, i64::from(abi::LOOKUP_COPY)), b.iconst(Type::I64, 0));
    let tests = [
        b.icmp(IntCC::Eq, kind, wanted),
        b.icmp(IntCC::Ne, alone, zero),
        b.icmp(IntCC::Eq, empty, root),
        b.icmp(IntCC::Ne, count, zero),
        b.icmp(IntCC::Ule, count, room),
        b.icmp(IntCC::Ne, burial, zero),
    ];
    let hit = emit::all(b, &tests);
    b.guard(hit, miss);
    // A table can hold more than fields.
    let (table, plain) = (b.create_block(), b.create_block());
    let own_room = b.load(MemKind::I32, of, abi::RECORD_ROOM as i32);
    let none = b.iconst(Type::I32, 0);
    let bare = b.icmp(IntCC::Ne, own_room, none);
    b.brif(bare, plain, &[], table, &[]);
    b.switch_to_block(table);
    b.mark_cold();
    for offset in [offset_of!(abi::Burial, elements), offset_of!(abi::Burial, rest)] {
        let place = released::at(b, burial, view, offset);
        released::nothing(b, place, miss);
    }
    b.jump(plain, &[]);
    b.switch_to_block(plain);
    let own = borrowed::own_fields(b, into).slots;
    each(b, count, |b, i| {
        let word = b.scaled_addr(first, i, i64::from(abi::WORD_BYTES));
        borrowed::present(b, word, miss);
    });

    // From here on nothing fails.
    each(b, count, |b, i| {
        let (word, place) = (b.scaled_addr(first, i, i64::from(abi::WORD_BYTES)), b.scaled_addr(own, i, i64::from(abi::WORD_BYTES)));
        let tag = borrowed::tag(b, word);
        words::copy_into(b, word, tag, place);
    });
    added::publish(b, into, shape, count);
    let copied = b.iconst(Type::I32, 1);
    b.ret(&[copied]);
    b.switch_to_block(miss);
    let none = b.iconst(Type::I32, 0);
    b.ret(&[none]);
}

#[cfg(all(test, target_pointer_width = "64", target_endian = "little"))]
mod tests {
    use super::*;
    use lumen_codegen::interp::{run, BufferEnv};
    use std::mem::size_of;

    const STACK: usize = 64;
    const BURIAL: usize = 512;
    const REGS: usize = 640;
    const TARGET: usize = 704;
    const SOURCE: usize = 832;
    const OF: usize = 1280;
    const OWN: usize = TARGET + abi::RECORD_FIELDS as usize;
    const FIRST: usize = SOURCE + abi::RECORD_FIELDS as usize;
    const CHILD: usize = 1728;
    const RECORDS: usize = 1792;
    const COUNT: u64 = 4;
    /// Offsets from the view of a table, behind what is described there.
    const ELEMENTS: usize = 200;
    const REST: usize = 208;
    const ROOT: u64 = 0x5000;
    const SHAPE: u64 = 0x7000;

    fn put(m: &mut [u8], at: usize, value: u64) { m[at..at + 8].copy_from_slice(&value.to_le_bytes()); }
    fn put32(m: &mut [u8], at: usize, value: u32) { m[at..at + 4].copy_from_slice(&value.to_le_bytes()); }
    fn get(m: &[u8], at: usize) -> u64 { u64::from_le_bytes(m[at..at + 8].try_into().unwrap()) }
    fn get32(m: &[u8], at: usize) -> u32 { u32::from_le_bytes(m[at..at + 4].try_into().unwrap()) }
    fn record() -> usize { RECORDS + size_of::<abi::Lookup>() * abi::Lookup::index(SHAPE, abi::Lookup::key(0, 0) | abi::Lookup::COPIES, COUNT - 1) as usize }

    /// A new record without a table in register 0, and a table with a number and an object in register 1.
    fn memory() -> Vec<u8> {
        assert!(size_of::<abi::Direct>() <= ELEMENTS && STACK + size_of::<abi::CallStack>() <= BURIAL);
        let mut m = vec![0; RECORDS + size_of::<abi::Lookup>() * COUNT as usize];
        put(&mut m, 0, STACK as u64);
        put(&mut m, STACK + offset_of!(abi::CallStack, lookups), RECORDS as u64);
        put(&mut m, STACK + offset_of!(abi::CallStack, lookup_mask), COUNT - 1);
        put(&mut m, STACK + offset_of!(abi::CallStack, burial), BURIAL as u64);
        put32(&mut m, BURIAL + offset_of!(abi::Burial, elements), ELEMENTS as u32);
        put32(&mut m, BURIAL + offset_of!(abi::Burial, rest), REST as u32);
        for (r, object, shape) in [(0, TARGET, ROOT), (1, SOURCE, SHAPE)] {
            put32(&mut m, REGS + r * 16, abi::REF);
            put(&mut m, REGS + r * 16 + 8, object as u64);
            put(&mut m, object + abi::RECORD_SHAPE as usize, shape);
            put(&mut m, object + abi::RECORD_PROTO as usize, 1);
        }
        put(&mut m, SOURCE + abi::VIEW_OFFSET as usize, OF as u64);
        put32(&mut m, TARGET + abi::RECORD_ROOM as usize, 2);
        put32(&mut m, FIRST, abi::NUM);
        put(&mut m, FIRST + 8, 1.5f64.to_bits());
        put32(&mut m, FIRST + 16, abi::REF);
        put(&mut m, FIRST + 24, CHILD as u64);
        put32(&mut m, CHILD, 1);
        let r = record();
        put(&mut m, r + offset_of!(abi::Lookup, shape), SHAPE);
        put(&mut m, r + offset_of!(abi::Lookup, key), abi::Lookup::key(0, 0) | abi::Lookup::COPIES);
        put(&mut m, r + offset_of!(abi::Lookup, proto), ROOT);
        put32(&mut m, r + offset_of!(abi::Lookup, kind), abi::LOOKUP_COPY);
        put32(&mut m, r + offset_of!(abi::Lookup, value) + abi::AUX_OFFSET as usize, 2);
        m
    }

    fn copy(mem: Vec<u8>) -> (u64, Vec<u8>) {
        let mut f = Function::new("copy", signature());
        let mut b = FunctionBuilder::new(&mut f);
        emit_copy(&mut b);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let mut env = BufferEnv { mem };
        let copied = run(&f, &mut env, &[0, REGS as u64, 0, 1]).unwrap()[0];
        (copied, env.mem)
    }

    #[test]
    fn a_new_record_gets_the_fields_and_the_shape_of_another_one() {
        let (copied, m) = copy(memory());
        assert_eq!(copied, 1);
        assert_eq!((get32(&m, OWN), get(&m, OWN + 8)), (abi::NUM, 1.5f64.to_bits()));
        assert_eq!((get32(&m, OWN + 16), get(&m, OWN + 24), get32(&m, CHILD)), (abi::REF, CHILD as u64, 2));
        assert_eq!((get(&m, TARGET + abi::RECORD_SHAPE as usize), get32(&m, TARGET + abi::RECORD_COUNT as usize)), (SHAPE, 2));
        // One without a table has nothing else that is to be looked at.
        let mut m = memory();
        put32(&mut m, SOURCE + abi::RECORD_ROOM as usize, 2);
        put(&mut m, SOURCE + abi::VIEW_OFFSET as usize, u64::MAX - 4095);
        assert_eq!(copy(m).0, 1);
    }

    #[test]
    fn anything_more_than_plain_fields_changes_nothing() {
        for (at, value) in [
            (REGS + 16, abi::TEXT), (record() + offset_of!(abi::Lookup, kind), abi::LOOKUP_SLOT), (record() + offset_of!(abi::Lookup, shape), 8),
            (SOURCE + abi::RECORD_PROTO as usize, 0), (TARGET + abi::RECORD_SHAPE as usize, 0x6000), (TARGET + abi::RECORD_ROOM as usize, 1),
            (TARGET + abi::RECORD_ROOM as usize, 0), (OF + ELEMENTS, 1), (OF + REST, 1), (FIRST + 16, abi::HOLE), (STACK + offset_of!(abi::CallStack, burial), 0),
        ] {
            let mut m = memory();
            put32(&mut m, at, value);
            assert_eq!(copy(m.clone()), (0, m), "a change at {at}");
        }
    }
}
