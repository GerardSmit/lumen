//! On a miss in the shape index, try the site's layouts and then the shared answers by shape and name
//! (see [`abi::Lookup`]). That is a slot of the object, the place that a record tells, or the word of the record,
//! which holds what a prototype has, or NIL for a field found nowhere. Nothing is copied and nothing changes.
use super::{abi, borrowed, found, Bin, Function, FunctionBuilder, IntCC, Lower, MemKind, Type, Value};
use lumen_codegen::Signature;
use std::mem::offset_of;

const LOCATE: u32 = super::super::helpers::LOCATE;

/// `(context, object, shape, slots, name, site)`, the last two as I32. Answers with the address, or zero.
fn signature() -> Signature {
    use Type::{I32, I64};
    Signature::new(vec![I64, I64, I64, I64, I32, I32], vec![I64])
}

impl Lower<'_, '_, '_> {
    /// The address of the word that the field with the constant `name` has for `object`, whose fields are `fields`,
    /// or zero. With `own` only what the object has itself counts, where a store may go.
    pub(super) fn locate(&mut self, object: Value, fields: borrowed::Fields, name: u32, own: bool) -> Result<Value, String> {
        self.record_rules()?;
        let id = LOCATE + u32::from(own);
        let helper = self.build.reference(&mut self.b, &mut self.refs, id, signature(), |build, sig| {
            let mut f = Function::new(if own { "locate_own" } else { "locate" }, sig.clone());
            let mut b = FunctionBuilder::new(&mut f);
            emit_locate(&mut b, own);
            b.finish();
            build.module.define_local(id, &f, &[0], &[], 0, true)
        })?;
        let site = self.build.field_site(self.unit, self.pc);
        let args = [self.ctx, object, fields.shape, fields.slots, self.int(name), self.int(site)];
        Ok(self.b.call_fn(helper, &args)[0])
    }
}

fn emit_locate(b: &mut FunctionBuilder<'_>, own: bool) {
    let field = |offset: usize| offset as i32;
    let entry = b.create_entry_block();
    let p = b.block_params(entry).to_vec();
    let (ctx, object, shape, slots, name) = (p[0], p[1], p[2], p[3], p[4]);
    let shared = b.create_block();
    let at = borrowed::field_at_site(b, ctx, borrowed::Fields { shape, slots }, p[5], shared);
    b.ret(&[at]);
    b.switch_to_block(shared);
    let miss = b.create_block();
    let shape = found::identity(b, object, shape);
    let (stack, record) = found::probe(b, ctx, shape, name, 0, miss);
    let (slot, other) = (b.create_block(), b.create_block());
    let kind = b.load(MemKind::I32, record, field(offset_of!(abi::Lookup, kind)));
    let wanted = b.iconst(Type::I32, i64::from(abi::LOOKUP_SLOT));
    let in_slot = b.icmp(IntCC::Eq, kind, wanted);
    b.brif(in_slot, slot, &[], other, &[]);
    b.switch_to_block(slot);
    let place = b.load(MemKind::I64, record, field(offset_of!(abi::Lookup, value)) + abi::BITS_OFFSET as i32);
    let word = b.scaled_addr(slots, place, i64::from(abi::WORD_BYTES));
    b.ret(&[word]);

    b.switch_to_block(other);
    let proto = borrowed::inherits_from(b, object);
    found::holds(b, stack, record, proto, miss);
    let (apart, last) = (b.create_block(), b.create_block());
    let wanted = b.iconst(Type::I32, i64::from(abi::LOOKUP_PLACE));
    let is_place = b.icmp(IntCC::Eq, kind, wanted);
    b.brif(is_place, apart, &[], last, &[]);
    b.switch_to_block(apart);
    let value = field(offset_of!(abi::Lookup, value));
    if own {
        let stores = b.load(MemKind::I32, record, value + abi::AUX_OFFSET as i32);
        b.guard(stores, miss);
    }
    let word = b.load(MemKind::I64, record, value + abi::BITS_OFFSET as i32);
    b.ret(&[word]);

    b.switch_to_block(last);
    if own {
        b.jump(miss, &[]);
    } else {
        let wanted = b.iconst(Type::I32, i64::from(abi::LOOKUP_VALUE));
        let is_value = b.icmp(IntCC::Eq, kind, wanted);
        b.guard(is_value, miss);
        let offset = b.iconst(Type::I64, offset_of!(abi::Lookup, value) as i64);
        let word = b.binary(Bin::Iadd, record, offset);
        b.ret(&[word]);
    }
    b.switch_to_block(miss);
    let none = b.iconst(Type::I64, 0);
    b.ret(&[none]);
}

#[cfg(all(test, target_pointer_width = "64", target_endian = "little"))]
mod tests {
    use super::*;
    use lumen_codegen::interp::{run, BufferEnv};

    const STACK: usize = 64;
    const COUNTER: usize = 512;
    const OBJECT: usize = 576;
    const VIEW: usize = 640;
    const SLOTS: u64 = 0x5000;
    const RECORDS: usize = 960;
    const COUNT: u64 = 4;
    const SHAPE: u64 = 0x1230;
    const NAME: u32 = 9;

    fn put(m: &mut [u8], at: usize, value: u64) { m[at..at + 8].copy_from_slice(&value.to_le_bytes()); }
    fn put32(m: &mut [u8], at: usize, value: u32) { m[at..at + 4].copy_from_slice(&value.to_le_bytes()); }
    fn record() -> usize {
        RECORDS + std::mem::size_of::<abi::Lookup>() * abi::Lookup::index(SHAPE, abi::Lookup::key(NAME, 0), COUNT - 1) as usize
    }

    /// A record of `kind` for slot 3 of the shape, or for a value a prototype has.
    fn memory(kind: u32) -> Vec<u8> {
        let mut m = vec![0; RECORDS + std::mem::size_of::<abi::Lookup>() * COUNT as usize];
        put(&mut m, 0, STACK as u64);
        put(&mut m, STACK + offset_of!(abi::CallStack, lookups), RECORDS as u64);
        put(&mut m, STACK + offset_of!(abi::CallStack, lookup_mask), COUNT - 1);
        put(&mut m, STACK + offset_of!(abi::CallStack, changes), COUNTER as u64);
        put32(&mut m, COUNTER, 5);
        put(&mut m, OBJECT + abi::VIEW_OFFSET as usize, VIEW as u64);
        put(&mut m, VIEW + offset_of!(abi::Direct, proto), 1);
        let r = record();
        put(&mut m, r + offset_of!(abi::Lookup, shape), SHAPE);
        put(&mut m, r + offset_of!(abi::Lookup, key), abi::Lookup::key(NAME, 0));
        put(&mut m, r + offset_of!(abi::Lookup, proto), 1);
        put32(&mut m, r + offset_of!(abi::Lookup, changes), 5);
        put32(&mut m, r + offset_of!(abi::Lookup, kind), kind);
        put(&mut m, r + offset_of!(abi::Lookup, value) + abi::BITS_OFFSET as usize, 3);
        m
    }

    /// The address that is found, with nothing changed.
    fn locate(mem: Vec<u8>, own: bool) -> u64 {
        let mut f = Function::new("locate", signature());
        let mut b = FunctionBuilder::new(&mut f);
        emit_locate(&mut b, own);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let mut env = BufferEnv { mem: mem.clone() };
        let at = run(&f, &mut env, &[0, OBJECT as u64, SHAPE, SLOTS, u64::from(NAME), 1]).unwrap()[0];
        assert_eq!(env.mem, mem);
        at
    }

    #[test]
    fn a_slot_is_one_of_the_object_and_everything_else_is_in_the_record() {
        for own in [false, true] { assert_eq!(locate(memory(abi::LOOKUP_SLOT), own), SLOTS + 3 * u64::from(abi::WORD_BYTES)); }
        assert_eq!(locate(memory(abi::LOOKUP_VALUE), false), (record() + offset_of!(abi::Lookup, value)) as u64);
        // A store has no business there.
        assert_eq!(locate(memory(abi::LOOKUP_VALUE), true), 0);
        for kind in [abi::LOOKUP_GETTER, abi::LOOKUP_SETTER] { assert_eq!(locate(memory(kind), false), 0); }
    }

    #[test]
    fn a_place_is_read_and_a_store_goes_there_when_the_record_says_so() {
        for stores in [0, 1] {
            let mut m = memory(abi::LOOKUP_PLACE);
            let value = record() + offset_of!(abi::Lookup, value);
            put32(&mut m, value + abi::AUX_OFFSET as usize, stores);
            put(&mut m, value + abi::BITS_OFFSET as usize, 0x7770);
            assert_eq!(locate(m.clone(), false), 0x7770);
            assert_eq!(locate(m.clone(), true), 0x7770 * u64::from(stores));
            put32(&mut m, COUNTER, 6);
            for own in [false, true] { assert_eq!(locate(m.clone(), own), 0); }
        }
    }

    #[test]
    fn what_does_not_hold_any_more_is_not_found() {
        for (at, value) in [
            (COUNTER, 6), (VIEW + offset_of!(abi::Direct, proto), 2), (STACK + offset_of!(abi::CallStack, lookups), 0),
            (record() + offset_of!(abi::Lookup, shape), 7), (record() + offset_of!(abi::Lookup, key), 8),
        ] {
            let mut m = memory(abi::LOOKUP_VALUE);
            put32(&mut m, at, value);
            assert_eq!(locate(m, false), 0, "{at}");
        }
    }
}
