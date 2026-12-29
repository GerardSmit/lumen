//! The long way to an element: a function that all reads of a module share, which looks at the container itself. A read
//! in a loop tries what is usual there and leaves the rest to it. So the loop has no code for the other kinds of
//! containers, and no machine register goes to them.
use super::*;
use super::super::borrowed;
use super::packed::{packed_access, Span};
use lumen_codegen::{FuncRef, Function, Signature};
use std::mem::offset_of;

const READ: u32 = super::super::super::helpers::READ_ELEMENT;

impl Lower<'_, '_, '_> {
    /// The element at `index` of the container in `on`, as [`Self::present_word`] gives it, or a number of a container
    /// that keeps those without a tag. With `answers`, what a container of elements does not have is what the runtime
    /// says, mostly NIL.
    pub(super) fn element_apart(&mut self, on: u32, index: Value, number: bool, answers: bool, bail: Block) -> Result<(Value, Value), String> {
        let id = READ + u32::from(answers);
        let sig = Signature::new(vec![Type::I64; 3], vec![Type::I64; 2]);
        if answers { self.record_rules()?; }
        let object = self.object(on, bail);
        let read = self.build.reference(&mut self.b, &mut self.refs, id, sig, |build, sig| {
            let mut f = Function::new("read_element", sig.clone());
            let mut b = FunctionBuilder::new(&mut f);
            let ask = if answers { Some(build.host(&mut b, &mut super::super::Refs::new(), super::super::Host::ItemGet)?) } else { None };
            emit_read(&mut b, ask);
            b.finish();
            build.module.define_local(id, &f, &[0, 1], &[], 0, true)
        })?;
        let word = self.b.call_fn(read, &[self.ctx, object, index]);
        let (head, bits) = (word[0], word[1]);
        let object = !number && self.leaves_object();
        let (tag, want) = (self.b.convert(ConvOp::Wrap, Type::I32, head), self.int(if number { abi::NUM } else if object { abi::REF } else { abi::HOLE }));
        let fits = self.b.icmp(if number || object { IntCC::Eq } else { IntCC::Ne }, tag, want);
        self.b.guard(fits, bail);
        if object { return Ok((self.b.iconst(Type::I64, i64::from(abi::REF)), bits)); }
        if !number { return Ok((head, bits)); }
        let v = self.b.convert(ConvOp::Bitcast, Type::F64, bits);
        Ok((v, v))
    }
}

/// `(context, object, index)`. Answers with the two halves of the word, or with a hole for what is read in no way here.
fn emit_read(b: &mut FunctionBuilder<'_>, ask: Option<FuncRef>) {
    let entry = b.create_entry_block();
    let p = b.block_params(entry).to_vec();
    let (ctx, object, index) = (p[0], p[1], p[2]);
    let [packed, other, miss] = std::array::from_fn(|_| b.create_block());
    let absent = if ask.is_some() { b.create_block() } else { miss };
    let give = |b: &mut FunctionBuilder<'_>, tag: u32, bits: Value| {
        let head = b.iconst(Type::I64, i64::from(tag));
        b.ret(&[head, bits]);
    };
    let present = |b: &mut FunctionBuilder<'_>, at: Value, absent: Block| {
        let head = b.load(MemKind::I64, at, abi::TAG_OFFSET as i32);
        let (tag, hole) = (b.convert(ConvOp::Wrap, Type::I32, head), b.iconst(Type::I32, i64::from(abi::HOLE)));
        let there = b.icmp(IntCC::Ne, tag, hole);
        b.guard(there, absent);
        let bits = b.load(MemKind::I64, at, abi::BITS_OFFSET as i32);
        b.ret(&[head, bits]);
    };
    let table = b.create_block();
    borrowed::listed(b, object, table);
    let at = borrowed::own_items(b, object).at(b, index, absent);
    present(b, at, absent);
    b.switch_to_block(table);
    let view = borrowed::even_view(b, object, miss);
    let at = borrowed::shown_items(b, view, false).at(b, index, packed);
    present(b, at, absent);

    b.switch_to_block(packed);
    borrowed::check_packed(b, view, absent);
    let done = packed_access(b, view, index, None, false, None, other);
    b.switch_to_block(done);
    let v = b.block_params(done)[0];
    let bits = b.convert(ConvOp::Bitcast, Type::I64, v);
    give(b, abi::NUM, bits);

    b.switch_to_block(other);
    if let Some(ask) = ask {
        // A view of a kind that reads as numbers has nothing else at any whole number.
        let count = Span::checked(b, view, miss).count;
        let outside = b.create_block();
        b.guard_in_bounds(index, count, outside);
        b.jump(miss, &[]);
        b.switch_to_block(outside);
        let flags = b.load(MemKind::I32, view, offset_of!(abi::PackedView, flags) as i32);
        let (mask, zero) = (b.iconst(Type::I32, i64::from(abi::TYPED_LENIENT)), b.iconst(Type::I32, 0));
        let lenient = b.binary(Bin::Band, flags, mask);
        let lenient = b.icmp(IntCC::Ne, lenient, zero);
        b.guard(lenient, miss);
        let nothing = b.iconst(Type::I64, 0);
        give(b, abi::NIL, nothing);
        // The runtime tells for a list, and finds the field of an object that the number spells.
        b.switch_to_block(absent);
        let at = b.call_fn(ask, &[ctx, object, index])[0];
        let zero = b.iconst(Type::I64, 0);
        let found = b.icmp(IntCC::Ne, at, zero);
        b.guard(found, miss);
        present(b, at, miss);
    } else {
        b.jump(miss, &[]);
    }
    b.switch_to_block(miss);
    let nothing = b.iconst(Type::I64, 0);
    give(b, abi::HOLE, nothing);
}

#[cfg(all(test, target_pointer_width = "64", target_endian = "little"))]
mod tests {
    use super::*;
    use lumen_codegen::interp::{run, BufferEnv, Env};
    use lumen_codegen::ExtFunc;

    const OBJECT: u64 = 64;
    const VIEW: u64 = 128;
    const DATA: u64 = 320;
    const ANSWER: u64 = 448;

    /// The runtime answers with the word there, unless that is a hole.
    struct Runtime(BufferEnv);

    impl Env for Runtime {
        fn load(&mut self, a: u64, n: u32) -> u64 { self.0.load(a, n) }
        fn store(&mut self, a: u64, n: u32, v: u64) { self.0.store(a, n, v); }
        fn call(&mut self, _: &ExtFunc, _: &Signature, _: &[u64]) -> Result<Vec<u64>, u32> {
            Ok(vec![if self.0.load(ANSWER, 4) == u64::from(abi::HOLE) { 0 } else { ANSWER }])
        }
        fn call_indirect(&mut self, _: &Signature, _: u64, _: &[u64]) -> Result<Vec<u64>, u32> { unreachable!() }
    }

    /// What a read at `index` gives without and with an answer of the runtime.
    fn read(env: &BufferEnv, index: u64) -> [(u32, u64); 2] {
        [false, true].map(|answers| {
            let mut f = Function::new("read", Signature::new(vec![Type::I64; 3], vec![Type::I64; 2]));
            let mut b = FunctionBuilder::new(&mut f);
            let ask = answers.then(|| b.func.import_function(Signature::new(vec![Type::I64; 3], vec![Type::I64]), 1));
            emit_read(&mut b, ask);
            b.finish();
            lumen_codegen::verify::verify(&f).unwrap();
            let out = run(&f, &mut Runtime(BufferEnv { mem: env.mem.clone() }), &[0, OBJECT, index]).unwrap();
            (out[0] as u32, out[1])
        })
    }

    fn word(env: &mut BufferEnv, at: u64, tag: u32, bits: u64) {
        env.store(at + abi::TAG_OFFSET as u64, 4, u64::from(tag));
        env.store(at + abi::BITS_OFFSET as u64, 8, bits);
    }

    fn object() -> BufferEnv {
        let mut env = BufferEnv { mem: vec![0; 512] };
        env.store(OBJECT + abi::VIEW_OFFSET as u64, 8, VIEW);
        word(&mut env, ANSWER, abi::HOLE, 0);
        env
    }

    const NOTHING: (u32, u64) = (abi::HOLE, 0);

    #[test]
    fn a_list_gives_its_words_and_the_runtime_what_it_does_not_have() {
        let mut env = object();
        env.store(VIEW + offset_of!(abi::Direct, readable) as u64, 4, 2);
        env.store(VIEW + offset_of!(abi::Direct, data) as u64, 8, DATA);
        word(&mut env, DATA, abi::REF, 77);
        word(&mut env, DATA + 16, abi::HOLE, 0);
        assert_eq!(read(&env, 0), [(abi::REF, 77); 2]);
        assert_eq!((read(&env, 1), read(&env, 2)), ([NOTHING; 2], [NOTHING; 2]));
        word(&mut env, ANSWER, abi::BOOL, 1);
        assert_eq!((read(&env, 1), read(&env, 2)), ([NOTHING, (abi::BOOL, 1)], [NOTHING, (abi::BOOL, 1)]));
        env.store(OBJECT + abi::VIEW_OFFSET as u64, 8, VIEW + 1);
        assert_eq!(read(&env, 0), [NOTHING; 2]);
    }

    #[test]
    fn an_array_of_numbers_gives_a_number_and_nil_past_its_end() {
        let mut env = object();
        let field = |offset: usize| VIEW + offset as u64;
        env.store(field(offset_of!(abi::Direct, length)), 8, abi::PACKED_VIEW);
        env.store(field(offset_of!(abi::PackedView, pointer)), 8, DATA);
        env.store(field(offset_of!(abi::PackedView, bytes)), 8, DATA + 8);
        env.store(field(offset_of!(abi::PackedView, limit)), 4, 3);
        env.store(field(offset_of!(abi::PackedView, kind)), 4, u64::from(abi::ELEM_I16));
        env.store(DATA, 8, DATA + 32);
        env.store(DATA + 8, 8, 6);
        env.store(DATA + 36, 2, -5_i16 as u16 as u64);
        assert_eq!(read(&env, 2), [(abi::NUM, (-5_f64).to_bits()); 2]);
        assert_eq!(read(&env, 3), [NOTHING; 2]);
        env.store(field(offset_of!(abi::PackedView, flags)), 4, u64::from(abi::TYPED_LENIENT));
        assert_eq!(read(&env, 3), [NOTHING, (abi::NIL, 0)]);
        env.store(DATA + 8, 8, 4);
        assert_eq!(read(&env, 0), [NOTHING; 2]);
    }
}
