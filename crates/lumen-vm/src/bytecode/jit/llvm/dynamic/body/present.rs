//! Whether an object has or inherits a field that the program names. The runtime keeps what it found by shape and name
//! (see [`abi::Lookup::HAS`]), and one helper reads that for every place of a module.
use super::{abi, borrowed, first, found, named, Bin, Block, Const, FunctionBuilder, IntCC, Intrinsic, Lower, MemKind, Service, Type, Value};
use super::super::births::word_at;
use lumen_codegen::{ConvOp, Function, Signature};
use std::mem::offset_of;

const HAS: u32 = super::super::helpers::HAS_FIELD;
/// The answer of the helper when the runtime must tell.
const UNKNOWN: i64 = 2;

/// `(context, address of the word of the object, name)`. Answers 0, 1 or [`UNKNOWN`].
fn signature() -> Signature { Signature::new(vec![Type::I64, Type::I64, Type::I32], vec![Type::I32]) }

impl Lower<'_, '_, '_> {
    /// [`Intrinsic::HasAttribute`] of the object and the name in the registers `args`.
    pub(super) fn has_field(&mut self, dst: u32, args: &[usize]) -> Result<(), String> {
        let at = first(args);
        let ask = |l: &mut Self| l.call(Service::Intrinsic, dst, at, 2, Intrinsic::HasAttribute as u32);
        if self.cold() || self.tag_of(at + 1).is_some_and(|t| !matches!(t, abi::SHORT | abi::TEXT)) { return ask(self); }
        let slow = self.b.create_block();
        let key = match self.text_before(args[1]).cloned() {
            Some(name @ Const::Text(_)) => {
                let key = self.build.pool.add(&name);
                self.holds_text(at + 1, &name, key, slow);
                self.int(key)
            }
            Some(_) => { self.b.jump(slow, &[]); return self.or(slow, ask); }
            None => {
                let head = self.head(at + 1);
                named::name_of(&mut self.b, head, slow)
            }
        };
        self.record_rules()?;
        let helper = self.build.reference(&mut self.b, &mut self.refs, HAS, signature(), |build, sig| {
            let mut f = Function::new("has_field", sig.clone());
            let mut b = FunctionBuilder::new(&mut f);
            emit_has(&mut b);
            b.finish();
            build.module.define_local(HAS, &f, &[0, 1], &[], 0, true)
        })?;
        let index = self.int(at);
        let word = word_at(&mut self.b, self.base, index);
        let args = [self.ctx, word, key];
        let answer = self.b.call_fn(helper, &args)[0];
        let unknown = self.b.iconst(Type::I32, UNKNOWN);
        let known = self.b.icmp(IntCC::Ne, answer, unknown);
        self.check(known, slow);
        self.store_flag(dst, answer)?;
        self.or(slow, ask)
    }
}

fn emit_has(b: &mut FunctionBuilder<'_>) {
    let entry = b.create_entry_block();
    let p = b.block_params(entry).to_vec();
    let (ctx, word, name) = (p[0], p[1], p[2]);
    let [miss, own, other]: [Block; 3] = std::array::from_fn(|_| b.create_block());
    let object = borrowed::object(b, word, miss);
    let told = borrowed::told(b, object, miss);
    let (stack, record) = found::probe(b, ctx, told.shape, name, abi::Lookup::HAS, miss);
    found::holds(b, stack, record, told.proto, miss);
    let answer = b.load(MemKind::I64, record, offset_of!(abi::Lookup, value) as i32 + abi::BITS_OFFSET as i32);
    let slots = b.iconst(Type::I64, abi::Lookup::HAS_SLOTS as i64);
    let in_slot = b.icmp(IntCC::Uge, answer, slots);
    b.brif(in_slot, own, &[], other, &[]);

    b.switch_to_block(other);
    let answer32: Value = b.convert(ConvOp::Wrap, Type::I32, answer);
    b.ret(&[answer32]);

    b.switch_to_block(own);
    // The field can be gone from this object.
    let slot = b.binary(Bin::Isub, answer, slots);
    let value = b.scaled_addr(told.slots, slot, i64::from(abi::WORD_BYTES));
    borrowed::present(b, value, miss);
    let yes = b.iconst(Type::I32, 1);
    b.ret(&[yes]);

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
    const WORD: usize = 560;
    const OBJECT: usize = 576;
    const VIEW: usize = 640;
    const SLOTS: usize = 800;
    const RECORDS: usize = 960;
    const COUNT: u64 = 4;
    const SHAPE: u64 = 0x1230;
    const NAME: u32 = 9;

    fn put(m: &mut [u8], at: usize, value: u64) { m[at..at + 8].copy_from_slice(&value.to_le_bytes()); }
    fn put32(m: &mut [u8], at: usize, value: u32) { m[at..at + 4].copy_from_slice(&value.to_le_bytes()); }
    fn key() -> u64 { abi::Lookup::key(NAME, 0) | abi::Lookup::HAS }
    fn record() -> usize { RECORDS + std::mem::size_of::<abi::Lookup>() * abi::Lookup::index(SHAPE, key(), COUNT - 1) as usize }

    /// An object whose view has fields with two set slots, and a record that says `value` of the name.
    fn memory(value: u64) -> Vec<u8> {
        let mut m = vec![0; RECORDS + std::mem::size_of::<abi::Lookup>() * COUNT as usize];
        put(&mut m, 0, STACK as u64);
        put(&mut m, STACK + offset_of!(abi::CallStack, lookups), RECORDS as u64);
        put(&mut m, STACK + offset_of!(abi::CallStack, lookup_mask), COUNT - 1);
        put(&mut m, STACK + offset_of!(abi::CallStack, changes), COUNTER as u64);
        put32(&mut m, COUNTER, 5);
        put32(&mut m, WORD, abi::REF);
        put(&mut m, WORD + abi::BITS_OFFSET as usize, OBJECT as u64);
        put(&mut m, OBJECT + abi::VIEW_OFFSET as usize, VIEW as u64);
        put(&mut m, VIEW + offset_of!(abi::Direct, shape), SHAPE);
        put(&mut m, VIEW + offset_of!(abi::Direct, proto), 1);
        put(&mut m, VIEW + offset_of!(abi::Direct, slots), SLOTS as u64);
        put32(&mut m, SLOTS + abi::WORD_BYTES as usize, abi::NUM);
        put32(&mut m, SLOTS + 2 * abi::WORD_BYTES as usize, abi::HOLE);
        let r = record();
        put(&mut m, r + offset_of!(abi::Lookup, shape), SHAPE);
        put(&mut m, r + offset_of!(abi::Lookup, key), key());
        put(&mut m, r + offset_of!(abi::Lookup, proto), 1);
        put32(&mut m, r + offset_of!(abi::Lookup, changes), 5);
        put32(&mut m, r + offset_of!(abi::Lookup, kind), abi::LOOKUP_HAS);
        put(&mut m, r + offset_of!(abi::Lookup, value) + abi::BITS_OFFSET as usize, value);
        m
    }

    /// The answer, with nothing changed.
    fn answer(mem: Vec<u8>) -> i64 {
        let mut f = Function::new("has_field", signature());
        let mut b = FunctionBuilder::new(&mut f);
        emit_has(&mut b);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let mut env = BufferEnv { mem: mem.clone() };
        let answer = run(&f, &mut env, &[0, WORD as u64, u64::from(NAME)]).unwrap()[0];
        assert_eq!(env.mem, mem);
        answer as i64
    }

    #[test]
    fn a_record_tells_what_is_inherited_and_which_slot_has_the_field() {
        assert_eq!([0, 1].map(|v| answer(memory(v))), [0, 1]);
        let slot = |n: u64| answer(memory(abi::Lookup::HAS_SLOTS + n));
        assert_eq!((slot(1), slot(2)), (1, UNKNOWN));
    }

    #[test]
    fn what_does_not_hold_any_more_tells_nothing() {
        for (at, value) in [
            (COUNTER, 6), (WORD, abi::NUM), (VIEW + offset_of!(abi::Direct, proto), abi::NO_METHODS as u32),
            (STACK + offset_of!(abi::CallStack, lookups), 0), (record() + offset_of!(abi::Lookup, shape), 7), (record() + offset_of!(abi::Lookup, key), 8),
        ] {
            let mut m = memory(1);
            put32(&mut m, at, value);
            assert_eq!(answer(m), UNKNOWN, "{at}");
        }
    }
}
