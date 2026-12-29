//! Whether an object is an instance of a class. The runtime keeps what it found by prototype and class (see
//! [`abi::Lookup::INSTANCES`]), and one helper reads that for every place of a module.
use super::{abi, borrowed, found, Bin, Block, FunctionBuilder, IntCC, Lower, MemKind, Service, Type, Value};
use super::super::births::word_at;
use lumen_codegen::{ConvOp, Function, Signature};
use std::mem::offset_of;

const INSTANCE_OF: u32 = super::super::helpers::INSTANCE_OF;
/// The answer of the helper when the runtime must tell.
const UNKNOWN: i64 = 2;

/// `(context, address of the word of the object, address of the word of the class)`. Answers 0, 1 or [`UNKNOWN`].
fn signature() -> Signature { Signature::new(vec![Type::I64; 3], vec![Type::I32]) }

impl Lower<'_, '_, '_> {
    pub(super) fn instance_of(&mut self, dst: u32, src: u32, class: u32) -> Result<(), String> {
        let ask = |l: &mut Self| l.call(Service::InstanceOf, dst, src, class, 0);
        if self.cold() { return ask(self); }
        let slow = self.b.create_block();
        self.record_rules()?;
        let helper = self.build.reference(&mut self.b, &mut self.refs, INSTANCE_OF, signature(), |build, sig| {
            let mut f = Function::new("instance_of", sig.clone());
            let mut b = FunctionBuilder::new(&mut f);
            emit_instance_of(&mut b);
            b.finish();
            build.module.define_local(INSTANCE_OF, &f, &[0, 1, 2], &[], 0, true)
        })?;
        let [object, class] = [src, class].map(|at| {
            let index = self.int(at);
            word_at(&mut self.b, self.base, index)
        });
        let args = [self.ctx, object, class];
        let answer = self.b.call_fn(helper, &args)[0];
        let unknown = self.b.iconst(Type::I32, UNKNOWN);
        let known = self.b.icmp(IntCC::Ne, answer, unknown);
        self.check(known, slow);
        self.store_flag(dst, answer)?;
        self.or(slow, ask)
    }
}

/// The prototype of the object in the word at `word` as [`abi::Direct::proto`] has it, and what kind of table it is.
/// See [`abi::Lookup::INSTANCES`].
fn inherits(b: &mut FunctionBuilder<'_>, stack: Value, word: Value, slow: Block) -> (Value, Value) {
    let [other, some, fields, apart, elements, table, held, found] = std::array::from_fn(|_| b.create_block());
    let [proto, kind] = [Type::I64, Type::I32].map(|t| b.append_block_param(found, t));
    let (none, reference) = (b.iconst(Type::I64, 1), b.iconst(Type::I32, i64::from(abi::REF)));
    let tag = borrowed::tag(b, word);
    let refers = b.icmp(IntCC::Eq, tag, reference);
    b.brif(refers, some, &[], other, &[]);
    b.switch_to_block(other);
    let plain = b.iconst(Type::I32, i64::from(abi::Lookup::PLAIN));
    let plain = b.binary(Bin::Bor, tag, plain);
    b.jump(found, &[none, plain]);

    b.switch_to_block(some);
    let object = b.load(MemKind::I64, word, abi::BITS_OFFSET as i32);
    let shape = b.load(MemKind::I64, object, abi::RECORD_SHAPE as i32);
    let own = borrowed::has_fields(b, shape);
    b.brif(own, fields, &[], apart, &[]);
    b.switch_to_block(fields);
    let inherits = b.load(MemKind::I64, object, abi::RECORD_PROTO as i32);
    let plain = b.iconst(Type::I32, i64::from(abi::OBJECT));
    b.jump(found, &[inherits, plain]);

    b.switch_to_block(apart);
    let zero = b.iconst(Type::I64, 0);
    let alone = b.icmp(IntCC::Ne, shape, zero);
    b.brif(alone, elements, &[], table, &[]);
    b.switch_to_block(elements);
    // As `abi::library_kind` has it.
    let three = b.iconst(Type::I64, 3);
    let listed = b.binary(Bin::Ushr, shape, three);
    let listed = b.convert(ConvOp::Wrap, Type::I32, listed);
    let byte = b.iconst(Type::I32, 0xff);
    let listed = b.binary(Bin::Band, listed, byte);
    b.jump(found, &[none, listed]);

    b.switch_to_block(table);
    let tag = b.load(MemKind::I32, object, abi::RECORD_KIND as i32);
    let is = b.iconst(Type::I32, i64::from(abi::KIND_TABLE));
    let is = b.icmp(IntCC::Eq, tag, is);
    b.guard(is, slow);
    let view = b.load(MemKind::I64, object, abi::VIEW_OFFSET as i32);
    let word = borrowed::prototype(b, stack, view);
    let at = b.load(MemKind::I64, stack, offset_of!(abi::CallStack, kind) as i32);
    let at = b.binary(Bin::Iadd, word, at);
    let which = b.load(MemKind::I32, at, 0);
    let tag = borrowed::tag(b, word);
    let nil = b.iconst(Type::I32, i64::from(abi::NIL));
    let nil = b.icmp(IntCC::Eq, tag, nil);
    b.brif(nil, found, &[none, which], held, &[]);
    b.switch_to_block(held);
    let refers = b.icmp(IntCC::Eq, tag, reference);
    b.guard(refers, slow);
    let inherits = b.load(MemKind::I64, word, abi::BITS_OFFSET as i32);
    b.jump(found, &[inherits, which]);
    b.switch_to_block(found);
    (proto, kind)
}

fn emit_instance_of(b: &mut FunctionBuilder<'_>) {
    let entry = b.create_entry_block();
    let p = b.block_params(entry).to_vec();
    let miss = b.create_block();
    let class = borrowed::object(b, p[2], miss);
    let (stack, rules) = found::recorded(b, p[0]);
    let (proto, kind) = inherits(b, stack, p[1], miss);
    // As `Lookup::instances` has it.
    let above = b.iconst(Type::I64, i64::from(abi::Lookup::INSTANCES_RULES));
    let rules = b.binary(Bin::Ishl, rules, above);
    let key = b.binary(Bin::Bor, rules, class);
    let bits = b.iconst(Type::I64, abi::Lookup::INSTANCES as i64);
    let key = b.binary(Bin::Bor, key, bits);
    let record = found::probe_key(b, stack, proto, key, miss);
    let kind = b.convert(ConvOp::Uext, Type::I64, kind);
    found::holds(b, stack, record, kind, miss);
    let kind = b.load(MemKind::I32, record, offset_of!(abi::Lookup, kind) as i32);
    let is = b.iconst(Type::I32, i64::from(abi::LOOKUP_INSTANCE));
    let is = b.icmp(IntCC::Eq, kind, is);
    b.ret(&[is]);

    b.switch_to_block(miss);
    b.mark_cold();
    let unknown = b.iconst(Type::I32, UNKNOWN);
    b.ret(&[unknown]);
}

#[cfg(all(test, target_pointer_width = "64", target_endian = "little"))]
mod tests {
    use super::*;
    use lumen_codegen::interp::{run, BufferEnv};

    const STACK: usize = 64;
    const COUNTER: usize = 512;
    const WORDS: usize = 560;
    const OBJECT: usize = 608;
    const CLASS: usize = 672;
    const VIEW: usize = 736;
    const RECORDS: usize = 896;
    const COUNT: u64 = 4;
    const PROTO: u64 = 0x1230;
    /// Where the word with the prototype is from the view, and the kind from there.
    const HELD: usize = 96;
    const KIND: usize = 24;
    const RULES: u64 = 3;
    const RECORD: usize = std::mem::size_of::<abi::Lookup>();

    fn put(m: &mut [u8], at: usize, value: u64) { m[at..at + 8].copy_from_slice(&value.to_le_bytes()); }
    fn put32(m: &mut [u8], at: usize, value: u32) { m[at..at + 4].copy_from_slice(&value.to_le_bytes()); }

    /// An object with a table and a class, and a record with the kind `kind` for both.
    fn memory(kind: u32) -> (Vec<u8>, usize) {
        let mut m = vec![0; RECORDS + RECORD * COUNT as usize];
        put(&mut m, 0, STACK as u64);
        put(&mut m, STACK + offset_of!(abi::CallStack, rules), RULES);
        put(&mut m, STACK + offset_of!(abi::CallStack, lookups), RECORDS as u64);
        put(&mut m, STACK + offset_of!(abi::CallStack, lookup_mask), COUNT - 1);
        put(&mut m, STACK + offset_of!(abi::CallStack, changes), COUNTER as u64);
        put(&mut m, STACK + offset_of!(abi::CallStack, prototype), HELD as u64);
        put(&mut m, STACK + offset_of!(abi::CallStack, kind), KIND as u64);
        put32(&mut m, COUNTER, 5);
        for (i, at) in [OBJECT, CLASS].into_iter().enumerate() {
            let word = WORDS + i * abi::WORD_BYTES as usize;
            put32(&mut m, word, abi::REF);
            put(&mut m, word + abi::BITS_OFFSET as usize, at as u64);
        }
        put(&mut m, OBJECT + abi::VIEW_OFFSET as usize, VIEW as u64);
        put32(&mut m, OBJECT + abi::RECORD_KIND as usize, abi::KIND_TABLE);
        put32(&mut m, VIEW + HELD, abi::REF);
        put(&mut m, VIEW + HELD + abi::BITS_OFFSET as usize, PROTO);
        put32(&mut m, VIEW + HELD + KIND, abi::MAP);
        let key = abi::Lookup::instances(CLASS as u64, RULES).unwrap();
        let r = RECORDS + RECORD * abi::Lookup::index(PROTO, key, COUNT - 1) as usize;
        put(&mut m, r + offset_of!(abi::Lookup, shape), PROTO);
        put(&mut m, r + offset_of!(abi::Lookup, key), key);
        put(&mut m, r + offset_of!(abi::Lookup, proto), u64::from(abi::MAP));
        put32(&mut m, r + offset_of!(abi::Lookup, changes), 5);
        put32(&mut m, r + offset_of!(abi::Lookup, kind), kind);
        (m, r)
    }

    fn answer(mem: Vec<u8>) -> i64 {
        let mut f = Function::new("instance_of", signature());
        let mut b = FunctionBuilder::new(&mut f);
        emit_instance_of(&mut b);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let mut env = BufferEnv { mem: mem.clone() };
        let answer = run(&f, &mut env, &[0, WORDS as u64, WORDS as u64 + u64::from(abi::WORD_BYTES)]).unwrap()[0];
        assert_eq!(env.mem, mem);
        answer as i64
    }

    #[test]
    fn a_record_of_the_class_tells_what_is_an_instance_while_it_holds() {
        assert_eq!([abi::LOOKUP_INSTANCE, abi::LOOKUP_NO_INSTANCE].map(|kind| answer(memory(kind).0)), [1, 0]);
        let (_, r) = memory(abi::LOOKUP_INSTANCE);
        for (at, value) in [
            (COUNTER, 6), (WORDS, abi::NUM), (WORDS + abi::WORD_BYTES as usize, abi::NUM), (VIEW + HELD, abi::NULL), (VIEW + HELD + KIND, abi::OBJECT),
            (STACK + offset_of!(abi::CallStack, rules), 4), (r + offset_of!(abi::Lookup, shape), 7), (r + offset_of!(abi::Lookup, key), 8),
        ] {
            let (mut m, _) = memory(abi::LOOKUP_INSTANCE);
            put32(&mut m, at, value);
            assert_eq!(answer(m), UNKNOWN, "{at}");
        }
    }

    #[test]
    fn an_object_without_a_table_says_itself_what_it_inherits_from() {
        let (mut m, r) = memory(abi::LOOKUP_INSTANCE);
        put(&mut m, OBJECT + abi::RECORD_SHAPE as usize, 0x7770);
        put(&mut m, OBJECT + abi::RECORD_PROTO as usize, PROTO);
        assert_eq!(answer(m.clone()), UNKNOWN);
        put(&mut m, r + offset_of!(abi::Lookup, proto), u64::from(abi::OBJECT));
        assert_eq!(answer(m), 1);
    }

    #[test]
    fn a_value_that_is_no_object_is_known_by_its_tag() {
        let (mut m, r) = memory(abi::LOOKUP_NO_INSTANCE);
        put32(&mut m, WORDS, abi::NUM);
        assert_eq!(answer(m.clone()), UNKNOWN);
        let (record, key) = (m[r..r + RECORD].to_vec(), abi::Lookup::instances(CLASS as u64, RULES).unwrap());
        m[RECORDS..].fill(0);
        let r = RECORDS + RECORD * abi::Lookup::index(1, key, COUNT - 1) as usize;
        m[r..r + RECORD].copy_from_slice(&record);
        put(&mut m, r + offset_of!(abi::Lookup, shape), 1);
        put(&mut m, r + offset_of!(abi::Lookup, proto), u64::from(abi::Lookup::PLAIN | abi::NUM));
        assert_eq!(answer(m.clone()), 0);
        put32(&mut m, WORDS, abi::NULL);
        assert_eq!(answer(m), UNKNOWN);
    }
}
