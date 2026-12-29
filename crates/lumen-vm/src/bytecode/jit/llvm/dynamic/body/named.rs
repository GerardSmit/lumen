//! The fields of objects that have them as entries, as those have that are used as dictionaries. A text names one that
//! was found lately, see [`entries::near`]. Everything else stays with the service.
use super::super::births;
use super::{abi, added, borrowed, direct, entries, words, Bin, Block, Build, FuncRef, Function, FunctionBuilder, IntCC, MemKind, Refs, Rules, Service, Type, Value};
use lumen_codegen::{ConvOp, Signature};
use std::mem::offset_of;

const WRITE: u32 = super::super::helpers::WRITE_NAMED;

/// Whether a text that is the key of an entry names a field to all of these rules, and stores leave the entry there.
pub(in super::super) fn named(sets: &[Rules]) -> bool {
    !sets.is_empty() && sets.iter().all(|r| r.has(Rules::FIELDS_ARE_KEYS) && !r.has(Rules::FIELD_ROLES) && !r.has(Rules::NIL_REMOVES))
}

/// Whether an operation with such a text as its index does what one with the constant field does, for a module with these
/// rules. A write does so when `writes`.
pub(in super::super) fn fields(library: &crate::ir::Library, sets: &[Rules], writes: bool) -> bool {
    let hook = if writes { abi::Hook::SetIndex } else { abi::Hook::GetIndex };
    named(sets) && sets.iter().all(|r| r.has(Rules::PROTOTYPE_FIELD) && !r.has(Rules::BINDS_METHODS) && !r.has(Rules::MISSING_THROWS))
        && !library.hooks.iter().any(|(role, _)| *role == hook)
}

/// The index of the constant that the text whose word starts with `head` is as a name. Control goes to `other` for
/// anything else.
pub(super) fn name_of(b: &mut FunctionBuilder<'_>, head: Value, other: Block) -> Value {
    let tag = b.convert(ConvOp::Wrap, Type::I32, head);
    let texts = [abi::SHORT, abi::TEXT].map(|t| {
        let expected = b.iconst(Type::I32, i64::from(t));
        b.icmp(IntCC::Eq, tag, expected)
    });
    let text = b.binary(Bin::Bor, texts[0], texts[1]);
    let shift = b.iconst(Type::I64, i64::from(32 + abi::TEXT_NAME_SHIFT));
    let number = b.binary(Bin::Ushr, head, shift);
    let number = b.convert(ConvOp::Wrap, Type::I32, number);
    let (none, one) = (b.iconst(Type::I32, 0), b.iconst(Type::I32, 1));
    let known = b.icmp(IntCC::Ne, number, none);
    let named = b.binary(Bin::Band, text, known);
    b.guard(named, other);
    b.binary(Bin::Isub, number, one)
}

/// The value that the object in the word at `on` has under the text in the word at `key`, whose tag is `tag`, and the
/// view of that object. Control goes to `other` for one that is not at hand.
pub(super) fn value_at(b: &mut FunctionBuilder<'_>, ctx: Value, on: Value, (key, tag): (Value, Value), other: Block) -> (Value, Value) {
    use Type::{I32, I64};
    let [short, long] = [abi::SHORT, abi::TEXT].map(|t| {
        let expected = b.iconst(I32, i64::from(t));
        b.icmp(IntCC::Eq, tag, expected)
    });
    let text = b.binary(Bin::Bor, short, long);
    let aux = b.load(MemKind::I32, key, abi::AUX_OFFSET as i32);
    let symbol = b.iconst(I32, i64::from(abi::TEXT_SYMBOL));
    let symbol = b.binary(Bin::Band, aux, symbol);
    let none = b.iconst(I32, 0);
    let plain = b.icmp(IntCC::Eq, symbol, none);
    borrowed::require(b, on, abi::REF, other);
    let names = b.binary(Bin::Band, text, plain);
    b.guard(names, other);
    let object = b.load(MemKind::I64, on, abi::BITS_OFFSET as i32);
    let view = b.load(MemKind::I64, object, abi::VIEW_OFFSET as i32);
    borrowed::even(b, view, true, other);
    let marker = b.load(MemKind::I64, view, offset_of!(abi::Direct, length) as i32);
    let keyed = b.iconst(I64, abi::KEYED_VIEW as i64);
    let keyed = b.icmp(IntCC::Eq, marker, keyed);
    b.guard(keyed, other);

    let bits = b.load(MemKind::I64, key, abi::BITS_OFFSET as i32);
    let stack = b.load(MemKind::I64, ctx, 0);
    let at = entries::near(b, stack, (object, view), (tag, bits), other);
    borrowed::present(b, at, other);
    (at, view)
}

/// [`Service::SetIndex`] for a module with rules that [`named`] accepts, which tries whether a field gets another value
/// first.
pub(in super::super) fn write(build: &mut Build<'_>, b: &mut FunctionBuilder<'_>, refs: &mut Refs) -> Result<FuncRef, String> {
    use Type::{I32, I64};
    let sig = Signature::new(vec![I64, I64, I32, I32, I32, I32], vec![I32]);
    build.reference(b, refs, WRITE, sig, |build, sig| {
        let mut f = Function::new("set_index", sig.clone());
        let mut b = FunctionBuilder::new(&mut f);
        let mut refs = Refs::new();
        let drop = words::drop_function(build, &mut b, &mut refs)?;
        let service = build.runtime(&mut b, &mut refs, Service::SetIndex)?;
        emit_write(&mut b, drop, service, fields(&build.ir.library, &build.sets, true));
        b.finish();
        build.module.define_local(WRITE, &f, &[0, 1], &[], 0, true)
    })
}

fn emit_write(b: &mut FunctionBuilder<'_>, drop: FuncRef, service: FuncRef, fields: bool) {
    let entry = b.create_entry_block();
    let p = b.block_params(entry).to_vec();
    let (ctx, regs, src) = (p[0], p[1], p[2]);
    let [from, on, key] = [src, p[3], p[4]].map(|r| births::word_at(b, regs, r));
    let other = b.create_block();
    let field = if fields { b.create_block() } else { other };
    let key_tag = b.load(MemKind::I32, key, abi::TAG_OFFSET as i32);
    let (at, view) = value_at(b, ctx, on, (key, key_tag), field);
    borrowed::present(b, from, other);
    let none = b.iconst(Type::I32, 0);
    b.store(MemKind::I32, view, none, offset_of!(abi::Direct, own_native) as i32);
    let tag = b.load(MemKind::I32, from, abi::TAG_OFFSET as i32);
    words::replace(b, drop, (ctx, regs, src), (from, tag), at, false);
    let ok = b.iconst(Type::I32, i64::from(crate::aot_abi::OK));
    b.ret(&[ok]);
    if fields {
        b.switch_to_block(field);
        let head = b.load(MemKind::I64, key, 0);
        let name = name_of(b, head, other);
        let done = b.create_block();
        added::store_named(b, [ctx, regs, src, p[3], name], done, other);
        b.switch_to_block(done);
        let ok = b.iconst(Type::I32, i64::from(crate::aot_abi::OK));
        b.ret(&[ok]);
    }
    b.switch_to_block(other);
    let status = b.call_fn(service, &p)[0];
    b.ret(&[status]);
}

/// Copy the value at `at` to the register `to`, which has the number `dst`, and return.
pub(super) fn deliver(b: &mut FunctionBuilder<'_>, clear: FuncRef, (ctx, regs): (Value, Value), at: Value, (dst, to): (Value, Value)) {
    let tag = b.load(MemKind::I32, at, abi::TAG_OFFSET as i32);
    let (head, bits) = words::retained(b, at, tag);
    direct::release(b, clear, ctx, regs, dst, to);
    b.store(MemKind::I64, to, head, abi::TAG_OFFSET as i32);
    b.store(MemKind::I64, to, bits, abi::BITS_OFFSET as i32);
    let ok = b.iconst(Type::I32, i64::from(crate::aot_abi::OK));
    b.ret(&[ok]);
}

#[cfg(all(test, target_pointer_width = "64", target_endian = "little"))]
mod tests {
    use super::*;
    use lumen_codegen::{interp::{run, BufferEnv, Env}, ir::ExtFunc};

    const OBJECT: u64 = 0x400;
    const VIEW: u64 = 0x480;
    const TABLE: u64 = 0x500;
    const ENTRY: u64 = 0x540;
    const NAME: u64 = 0x600;
    const VALUE: u64 = 0x640;
    const PLACES: u64 = 0x700;
    const VALUE_AT: u64 = ENTRY + abi::ENTRY_VALUE as u64;
    const DROP: u32 = 1;
    const SERVICE: u32 = 2;
    const SERVED: u64 = 7;

    struct Memory { mem: BufferEnv, dropped: Vec<u64> }

    impl Env for Memory {
        fn load(&mut self, at: u64, size: u32) -> u64 { self.mem.load(at, size) }
        fn store(&mut self, at: u64, size: u32, value: u64) { self.mem.store(at, size, value) }
        fn call(&mut self, f: &ExtFunc, _: &Signature, args: &[u64]) -> Result<Vec<u64>, u32> {
            if f.id == SERVICE { return Ok(vec![SERVED]); }
            self.dropped.push(self.mem.load(args[1] + 16 * args[2] + 8, 8));
            // A write only has a function that releases a word, and a read the service for that.
            Ok(if args.len() == 3 { vec![] } else { vec![0] })
        }
        fn call_indirect(&mut self, _: &Signature, _: u64, _: &[u64]) -> Result<Vec<u64>, u32> { unreachable!() }
    }

    /// An object with one entry, of the text at [`NAME`], in register 1, that text in register 2, and `new` in register 3.
    /// The entry has the object at [`VALUE`], which has this many `owners`.
    fn memory(owners: u64, new: abi::Word) -> Memory {
        assert!(std::mem::size_of::<abi::CallStack>() <= 0x380);
        let mut m = Memory { mem: BufferEnv { mem: vec![0; PLACES as usize + (4 << abi::PLACE_BITS)] }, dropped: vec![] };
        let walk = offset_of!(abi::CallStack, walk);
        let word = |m: &mut Memory, at: u64, tag: u32, bits: u64| { m.store(at, 4, u64::from(tag)); m.store(at + 8, 8, bits); };
        m.store(STACK + (walk + offset_of!(abi::Walk, table)) as u64, 4, 0x70);
        m.store(STACK + (walk + offset_of!(abi::Walk, count)) as u64, 4, 0x28);
        m.store(STACK + offset_of!(abi::CallStack, places) as u64, 8, PLACES);
        m.store(CONTEXT, 8, STACK);
        word(&mut m, 16, abi::REF, OBJECT);
        word(&mut m, 32, abi::TEXT, NAME);
        word(&mut m, 48, new.tag, new.bits);
        for (at, owners) in [(OBJECT, 5), (NAME, 5), (VALUE, owners)] { m.store(at, 4, owners); }
        m.store(OBJECT + abi::VIEW_OFFSET as u64, 8, VIEW);
        m.store(VIEW + offset_of!(abi::Direct, length) as u64, 8, abi::KEYED_VIEW);
        m.store(VIEW + offset_of!(abi::Direct, own_native) as u64, 4, 9);
        m.store(VIEW + 0x70, 8, TABLE);
        m.store(TABLE + 0x28, 8, 1);
        m.store(TABLE + offset_of!(abi::Index, entries) as u64, 8, ENTRY);
        word(&mut m, ENTRY + u64::from(abi::ENTRY_KEY), abi::TEXT, NAME);
        word(&mut m, VALUE_AT, abi::REF, VALUE);
        m
    }

    /// The context lies behind the registers, and what it leads to behind that.
    const CONTEXT: u64 = 0x50;
    const STACK: u64 = 0x60;

    /// Store register 3 under the name, or read it to register 0.
    fn access(m: &mut Memory, store: bool) -> u64 {
        use Type::{I32, I64};
        let sig = Signature::new(vec![I64, I64, I32, I32, I32, I32], vec![I32]);
        let mut f = Function::new("access", sig.clone());
        let release = if store { Signature::new(vec![I64, I64, I32], vec![]) } else { sig.clone() };
        let (drop, service) = (f.import_function(release, DROP), f.import_function(sig, SERVICE));
        let mut b = FunctionBuilder::new(&mut f);
        if store {
            emit_write(&mut b, drop, service, false);
        } else {
            let entry = b.create_entry_block();
            let p = b.block_params(entry).to_vec();
            let [to, on, key] = [p[2], p[3], p[4]].map(|r| births::word_at(&mut b, p[1], r));
            let other = b.create_block();
            let tag = b.load(MemKind::I32, key, abi::TAG_OFFSET as i32);
            let (at, _) = value_at(&mut b, p[0], on, (key, tag), other);
            deliver(&mut b, drop, (p[0], p[1]), at, (p[2], to));
            b.switch_to_block(other);
            let served = b.iconst(I32, SERVED as i64);
            b.ret(&[served]);
        }
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        run(&f, m, &[CONTEXT, 0, if store { 3 } else { 0 }, 1, 2, 0]).unwrap()[0]
    }

    const OK: u64 = crate::aot_abi::OK as u64;

    #[test]
    fn a_field_of_a_dictionary_is_read_and_replaced_in_place() {
        let mut m = memory(3, abi::Word::int(8));
        assert_eq!(access(&mut m, false), OK);
        assert_eq!((m.load(0, 4), m.load(8, 8), m.load(VALUE, 4)), (u64::from(abi::REF), VALUE, 4));
        assert_eq!(access(&mut m, true), OK);
        assert_eq!((m.load(VALUE_AT, 4), m.load(VALUE_AT + 8, 8), m.load(VALUE, 4)), (u64::from(abi::INT), 8, 3));
        assert_eq!(m.load(VIEW + offset_of!(abi::Direct, own_native) as u64, 4), 0);
        assert!(m.dropped.is_empty());
        // What only the dictionary has goes once the new value is in its place, and the register keeps its own.
        let mut m = memory(1, abi::Word::int(8));
        assert_eq!(access(&mut m, true), OK);
        assert_eq!((m.dropped, m.mem.load(56, 8), m.mem.load(VALUE_AT + 8, 8)), (vec![VALUE], 8, 8));
    }

    #[test]
    fn everything_else_stays_with_the_service() {
        let view = VIEW + offset_of!(abi::Direct, length) as u64;
        for (at, size, value) in [
            (16, 4, u64::from(abi::NIL)), (32, 4, u64::from(abi::INT)), (36, 4, u64::from(abi::TEXT_SYMBOL)), (40, 8, NAME + 16),
            (OBJECT + abi::VIEW_OFFSET as u64, 8, VIEW + 1), (view, 8, 0), (VIEW + 0x70, 8, 0), (ENTRY, 8, abi::ENTRY_GONE),
            (ENTRY + u64::from(abi::ENTRY_KIND), 4, 1), (VALUE_AT, 4, u64::from(abi::HOLE)),
        ] {
            for store in [false, true] {
                let mut m = memory(3, abi::Word::int(8));
                m.store(at, size, value);
                let before = m.mem.mem.clone();
                assert_eq!((access(&mut m, store), &m.mem.mem), (SERVED, &before), "{value:x} at {at:x}");
            }
        }
    }

    #[test]
    fn a_text_tells_which_name_of_the_program_it_is() {
        let mut f = Function::new("name", Signature::new(vec![Type::I64], vec![Type::I32]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let head = b.block_params(entry)[0];
        let other = b.create_block();
        let name = name_of(&mut b, head, other);
        b.ret(&[name]);
        b.switch_to_block(other);
        let none = b.iconst(Type::I32, -1);
        b.ret(&[none]);
        b.finish();
        let mut mem = BufferEnv { mem: vec![] };
        let mut name = |tag: u32, aux: u32| run(&f, &mut mem, &[u64::from(tag) | u64::from(aux) << 32]).unwrap()[0] as u32 as i32;
        for tag in [abi::SHORT, abi::TEXT] {
            assert_eq!([0, 1 << abi::TEXT_NAME_SHIFT, (8 << abi::TEXT_NAME_SHIFT) | 3, 3].map(|aux| name(tag, aux)), [-1, 0, 7, -1]);
        }
        assert_eq!([abi::NIL, abi::INT, abi::REF].map(|tag| name(tag, 8 << abi::TEXT_NAME_SHIFT)), [-1; 3]);
    }

    #[test]
    fn a_name_is_a_field_only_where_nothing_else_answers_an_index() {
        use crate::ir::Library;
        let rules = Rules::default().with(Rules::FIELDS_ARE_KEYS).with(Rules::PROTOTYPE_FIELD);
        let plain = Library::default();
        assert!(fields(&plain, &[rules], false) && fields(&plain, &[rules], true));
        for more in [Rules::BINDS_METHODS, Rules::MISSING_THROWS, Rules::FIELD_ROLES] { assert!(!fields(&plain, &[rules, rules.with(more)], false)); }
        assert!(!fields(&plain, &[Rules::default().with(Rules::FIELDS_ARE_KEYS)], false));
        let hooked = Library { hooks: vec![(abi::Hook::SetIndex, "set".into())], ..Library::default() };
        assert!(fields(&hooked, &[rules], false) && !fields(&hooked, &[rules], true));
    }

    #[test]
    fn only_rules_by_which_a_name_is_its_entry_are_taken() {
        let rules = Rules::default().with(Rules::FIELDS_ARE_KEYS);
        assert!(named(&[rules]) && !named(&[]) && !named(&[rules, Rules::default()]));
        assert!(!named(&[rules.with(Rules::FIELD_ROLES)]) && !named(&[rules, rules.with(Rules::NIL_REMOVES)]));
    }
}
