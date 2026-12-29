//! Elements of texts. No element of a text lies anywhere as a word, so a read makes one: a text of one unit, which fits
//! in its word. Texts whose units are not their bytes, and positions a text does not have, stay with the service.
use super::super::{births, native};
use super::{abi, borrowed, direct, found, named, words, Bin, Block, Build, FuncRef, Function, FunctionBuilder, Lower, MemKind, Refs, Rules, Service, Type, Value};
use lumen_codegen::Signature;

const READ: u32 = super::super::helpers::READ_UNIT;

/// The payload of the text that `unit` is alone.
fn alone(b: &mut FunctionBuilder<'_>, unit: Value, rules: Rules) -> Value {
    let empty = abi::Word::short(rules.units(), &[0]).map_or(0, |w| w.bits);
    let size = b.iconst(Type::I64, empty as i64);
    b.binary(Bin::Bor, unit, size)
}

/// [`Service::GetIndex`] for a module with these rules, which tries whether a text is read first, and where texts are
/// `named`, whether a field is.
pub(in super::super) fn read(build: &mut Build<'_>, b: &mut FunctionBuilder<'_>, refs: &mut Refs, rules: Rules, named: bool) -> Result<FuncRef, String> {
    use Type::{I32, I64};
    let sig = Signature::new(vec![I64, I64, I32, I32, I32, I32], vec![I32]);
    build.reference(b, refs, READ, sig, |build, sig| {
        let mut f = Function::new("get_index", sig.clone());
        let mut b = FunctionBuilder::new(&mut f);
        let mut refs = Refs::new();
        let clear = build.service(&mut b, &mut refs, Service::Clear)?;
        let service = build.runtime(&mut b, &mut refs, Service::GetIndex)?;
        let fields = named && named::fields(&build.ir.library, &build.sets, false);
        emit_read(&mut b, clear, service, rules, (named, fields));
        b.finish();
        build.module.define_local(READ, &f, &[0, 1], &[], 0, true)
    })
}

fn emit_read(b: &mut FunctionBuilder<'_>, clear: FuncRef, service: FuncRef, rules: Rules, (named, fields): (bool, bool)) {
    let entry = b.create_entry_block();
    let p = b.block_params(entry).to_vec();
    let (ctx, regs, dst) = (p[0], p[1], p[2]);
    let [on, key, to] = [p[3], p[4], dst].map(|r| births::word_at(b, regs, r));
    let other = b.create_block();
    let (tag, bits) = (b.load(MemKind::I32, key, abi::TAG_OFFSET as i32), b.load(MemKind::I64, key, abi::BITS_OFFSET as i32));
    let name = if named { b.create_block() } else { other };
    let at = words::index(b, tag, bits, name);
    let unit = native::checked_unit(b, on, at, rules, other);
    let text = alone(b, unit, rules);
    direct::release(b, clear, ctx, regs, dst, to);
    let (tag, mode) = (b.iconst(Type::I32, i64::from(abi::SHORT)), b.iconst(Type::I32, i64::from(rules.units() & abi::TEXT_MODE)));
    b.store(MemKind::I32, to, tag, abi::TAG_OFFSET as i32);
    b.store(MemKind::I32, to, mode, abi::AUX_OFFSET as i32);
    b.store(MemKind::I64, to, text, abi::BITS_OFFSET as i32);
    let ok = b.iconst(Type::I32, i64::from(crate::aot_abi::OK));
    b.ret(&[ok]);
    if named {
        b.switch_to_block(name);
        let field = if fields { b.create_block() } else { other };
        let (at, _) = named::value_at(b, ctx, on, (key, tag), field);
        named::deliver(b, clear, (ctx, regs), at, (dst, to));
        if fields {
            b.switch_to_block(field);
            let head = b.load(MemKind::I64, key, 0);
            let name = named::name_of(b, head, other);
            let at = found::locate(b, ctx, on, name, other, |b, _, _| b.jump(other, &[]));
            borrowed::present(b, at, other);
            named::deliver(b, clear, (ctx, regs), at, (dst, to));
        }
    }
    b.switch_to_block(other);
    let status = b.call_fn(service, &p)[0];
    b.ret(&[status]);
}

impl Lower<'_, '_, '_> {
    /// The unit at `at` of the text in the register `on`. Control goes to `miss` for one that is not at hand.
    pub(super) fn unit_at(&mut self, on: u32, at: Value, miss: Block) -> Result<Value, String> {
        let word = self.loan(on).unwrap_or_else(|| (self.head(on), self.bits(MemKind::I64, on)));
        let known = self.spanned_unit(at)?;
        let done = self.b.create_block();
        let unit = self.b.append_block_param(done, Type::I64);
        if let Some((found, slow)) = known {
            self.b.jump(done, &[found]);
            self.b.switch_to_block(slow);
            self.b.mark_cold();
        }
        let found = native::word_unit(&mut self.b, word, at, self.rules, miss);
        self.b.jump(done, &[found]);
        self.b.switch_to_block(done);
        Ok(unit)
    }

    /// Whether the current instruction reads elements of what is expected to be a text in the register `on`.
    pub(super) fn reads_units(&self, on: u32) -> bool {
        self.rules.index() == crate::aot_abi::ZERO_BASED
            && self.build.types.get(self.unit as usize).is_some_and(|t| t.expected(self.pc, on as usize) == crate::ir::Type::Text)
    }

    /// `dst` becomes the element at `at` of the text in the register `on`. Control goes to `miss`, with nothing changed,
    /// for one that is not at hand.
    pub(super) fn read_unit(&mut self, dst: u32, on: u32, at: Value, miss: Block) -> Result<(), String> {
        let unit = self.unit_at(on, at, miss)?;
        let text = alone(&mut self.b, unit, self.rules);
        self.give_way(dst, miss)?;
        let head = self.b.iconst(Type::I64, super::joined::text_head(abi::SHORT, self.rules.units()));
        self.put_word(dst, head, text);
        self.known.insert(dst, abi::SHORT);
        Ok(())
    }
}

#[cfg(all(test, target_pointer_width = "64", target_endian = "little"))]
mod tests {
    use super::*;
    use crate::aot_abi::{BYTES, UTF16};
    use crate::string::{ASCII_HINT, CAP_OFFSET, DATA_OFFSET, LEN_OFFSET, VIEW};
    use lumen_codegen::{interp::{run, BufferEnv, Env}, ir::ExtFunc};

    const TEXT: u64 = 64;
    const OBJECT: u64 = 112;
    const SERVICE: u32 = 2;
    const SERVED: u64 = 7;

    /// Memory whose second function is the service.
    struct Served(BufferEnv);

    impl Env for Served {
        fn load(&mut self, at: u64, size: u32) -> u64 { self.0.load(at, size) }
        fn store(&mut self, at: u64, size: u32, value: u64) { self.0.store(at, size, value) }
        fn call(&mut self, f: &ExtFunc, _: &Signature, args: &[u64]) -> Result<Vec<u64>, u32> {
            assert_eq!((f.id, args[3], args[4]), (SERVICE, 1, 2));
            Ok(vec![SERVED])
        }
        fn call_indirect(&mut self, _: &Signature, _: u64, _: &[u64]) -> Result<Vec<u64>, u32> { unreachable!() }
    }

    /// Reads element 1 or `key` of the text in register 1 to register `dst`. What came back, and the memory.
    fn read(mode: u32, tag: u32, cap: u32, key: abi::Word, dst: u64) -> (u64, Vec<u8>, Vec<u8>) {
        let rules = Rules(u128::from(mode) << 4).with(Rules::DOUBLE_NUMBERS);
        use Type::{I32, I64};
        let sig = Signature::new(vec![I64, I64, I32, I32, I32, I32], vec![I32]);
        let mut f = Function::new("get_index", sig.clone());
        let (clear, service) = (f.import_function(sig.clone(), 1), f.import_function(sig, SERVICE));
        let mut b = FunctionBuilder::new(&mut f);
        emit_read(&mut b, clear, service, rules, (false, false));
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let mut env = BufferEnv { mem: vec![0; 128] };
        env.store(0, 4, u64::from(abi::REF));
        env.store(8, 8, OBJECT);
        env.store(16, 4, u64::from(tag));
        env.store(20, 4, u64::from(mode));
        env.store(24, 8, if tag == abi::SHORT { abi::Word::short(mode, b"abc").unwrap().bits } else { TEXT });
        env.store(32, 4, u64::from(key.tag));
        env.store(40, 8, key.bits);
        env.store(OBJECT, 4, 2);
        env.store(TEXT + LEN_OFFSET as u64, 4, 3);
        env.store(TEXT + CAP_OFFSET as u64, 4, u64::from(cap));
        for (i, c) in b"abc".iter().enumerate() { env.store(TEXT + DATA_OFFSET as u64 + i as u64, 1, u64::from(*c)); }
        let before = env.mem.clone();
        let mut env = Served(env);
        let status = run(&f, &mut env, &[0, 0, dst, 1, 2, 0]).unwrap()[0];
        (status, before, env.0.mem)
    }

    #[test]
    fn an_element_is_a_text_of_its_own() {
        let one = abi::Word::short(UTF16, b"b").unwrap();
        for (tag, cap) in [(abi::TEXT, 3 | ASCII_HINT), (abi::SHORT, 0)] {
            for key in [abi::Word::int(1), abi::Word::num(1.0)] {
                for dst in [0, 2] {
                    let (status, _, after) = read(UTF16, tag, cap, key, dst);
                    let at = dst as usize * 16;
                    assert_eq!(status, u64::from(crate::aot_abi::OK));
                    assert_eq!(after[at..at + 4], abi::SHORT.to_le_bytes());
                    assert_eq!(after[at + 4..at + 8], UTF16.to_le_bytes());
                    assert_eq!(after[at + 8..at + 16], one.bits.to_le_bytes());
                    // The object that the register held has one owner less.
                    assert_eq!(after[OBJECT as usize], if dst == 0 { 1 } else { 2 });
                }
            }
        }
    }

    #[test]
    fn the_service_reads_what_is_not_at_hand() {
        let all = 3 | ASCII_HINT;
        for (mode, tag, cap, key) in [
            (UTF16, abi::TEXT, all, abi::Word::int(3)), (UTF16, abi::TEXT, all, abi::Word::int(-1)), (UTF16, abi::TEXT, all, abi::Word::num(0.5)),
            (UTF16, abi::TEXT, all, abi::Word::NIL), (UTF16, abi::TEXT, 3, abi::Word::int(1)), (UTF16, abi::TEXT, all | VIEW, abi::Word::int(1)),
            (UTF16, abi::REF, all, abi::Word::int(1)), (BYTES, abi::SHORT, 0, abi::Word::int(3)),
        ] {
            let (status, before, after) = read(mode, tag, cap, key, 0);
            assert_eq!((status, before), (SERVED, after), "{tag} {cap:x} {key:?}");
        }
        assert_eq!(read(BYTES, abi::TEXT, 3, abi::Word::int(1), 0).0, u64::from(crate::aot_abi::OK));
    }
}
