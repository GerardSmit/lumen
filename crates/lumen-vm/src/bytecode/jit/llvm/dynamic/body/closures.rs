//! Making a closure without the runtime: a free slot of the heap gets the image that the runtime keeps of a closure
//! with as many captures (see [`abi::CallStack::closures`]), and then its own function. The captures hold NIL until
//! the code behind this stores them.
use super::{abi, direct, Bin, ConvOp, Function, FunctionBuilder, IntCC, Lower, MemKind, Refs, Service, Type, Value};
use super::super::births;
use lumen_codegen::{FuncRef, Signature};
use std::mem::{offset_of, size_of};

/// One for every number of captures.
const CLOSURE: u32 = (1 << 27) + 0x50_0020;

/// `(context, registers, destination, function)`. Answers 1, or 0 with nothing changed.
fn signature() -> Signature {
    use Type::{I32, I64};
    Signature::new(vec![I64, I64, I32, I32], vec![I32])
}

impl Lower<'_, '_, '_> {
    /// Put a closure of `function` in register `at` whose captures are NIL.
    pub(super) fn new_closure(&mut self, at: u32, function: u32) -> Result<(), String> {
        let ask = move |l: &mut Self| l.call(Service::Closure, at, 0, 0, function);
        let count = self.build.ir.functions[function as usize].captures as u32;
        if self.cold() || count > abi::CLOSURE_CAPTURES { return ask(self); }
        let id = CLOSURE + count;
        let helper = self.build.reference(&mut self.b, &mut self.refs, id, signature(), |build, sig| {
            let mut f = Function::new("closure", sig.clone());
            let mut b = FunctionBuilder::new(&mut f);
            let clear = build.service(&mut b, &mut Refs::new(), Service::Clear)?;
            emit_closure(&mut b, clear, count as u16);
            b.finish();
            build.module.define_local(id, &f, &[0, 1], &[], 0, true)
        })?;
        let args = [self.ctx, self.base, self.int(at), self.int(function)];
        let made = self.b.call_fn(helper, &args)[0];
        self.known.clear();
        let other = self.b.create_block();
        self.check(made, other);
        self.or(other, ask)
    }
}

fn emit_closure(b: &mut FunctionBuilder<'_>, clear: FuncRef, count: u16) {
    let field = |offset: usize| offset as i32;
    let entry = b.create_entry_block();
    let p = b.block_params(entry).to_vec();
    let (ctx, regs, to, function) = (p[0], p[1], p[2], p[3]);
    let miss = b.create_block();
    let stack = b.load(MemKind::I64, ctx, 0);
    let first = b.load(MemKind::I64, stack, field(offset_of!(abi::CallStack, closures)));
    let zero = b.iconst(Type::I64, 0);
    let any = b.icmp(IntCC::Ne, first, zero);
    b.guard(any, miss);
    let offset = b.iconst(Type::I64, i64::from(count) * size_of::<abi::Birth>() as i64);
    let record = b.binary(Bin::Iadd, first, offset);
    let image = b.load(MemKind::I64, record, field(offset_of!(abi::Birth, image)));
    let kept = b.icmp(IntCC::Ne, image, zero);
    b.guard(kept, miss);
    let slot = births::take(b, record, miss);

    // From here on nothing fails. The closure is complete before what the register held goes.
    births::fill(b, record, slot);
    b.store(MemKind::I32, slot, function, abi::CLOSURE_INDEX as i32);
    let (index, half) = (b.convert(ConvOp::Uext, Type::I64, function), b.iconst(Type::I64, 32));
    let index = b.binary(Bin::Ishl, index, half);
    let low = b.iconst(Type::I64, abi::closure_marker(0, count) as i64);
    let marker = b.binary(Bin::Bor, index, low);
    b.store(MemKind::I64, slot, marker, abi::RECORD_FIELDS as i32 + field(offset_of!(abi::Direct, length)));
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
    const HEAP: usize = 448;
    const OLD: usize = 512;
    const IMAGE: usize = 576;
    const RECORDS: usize = 1536;
    const SLOT: usize = 3072;
    const END: usize = 3584;
    /// Words of the image, two captures included.
    const WORDS: usize = abi::CLOSURE_INDEX as usize / 8 + 8;
    const COUNT: u16 = 2;
    const FUNCTION: u32 = 77;

    fn put(m: &mut [u8], at: usize, value: u64) { m[at..at + 8].copy_from_slice(&value.to_le_bytes()); }
    fn put32(m: &mut [u8], at: usize, value: u32) { m[at..at + 4].copy_from_slice(&value.to_le_bytes()); }
    fn get(m: &[u8], at: usize) -> u64 { u64::from_le_bytes(m[at..at + 8].try_into().unwrap()) }
    fn get32(m: &[u8], at: usize) -> u32 { u32::from_le_bytes(m[at..at + 4].try_into().unwrap()) }
    fn record() -> usize { RECORDS + usize::from(COUNT) * size_of::<abi::Birth>() }

    /// One free slot, the record of closures with [`COUNT`] captures, and an object with two owners in register 1.
    fn memory() -> Vec<u8> {
        let first = IMAGE + abi::Birth::WORDS as usize;
        assert!(first + WORDS * 8 <= RECORDS && record() + size_of::<abi::Birth>() <= SLOT && SLOT + WORDS * 8 <= END);
        let mut m = vec![0; END];
        put(&mut m, 0, STACK as u64);
        put(&mut m, STACK + offset_of!(abi::CallStack, closures), RECORDS as u64);
        put32(&mut m, REGS + 16, abi::REF);
        put(&mut m, REGS + 24, OLD as u64);
        put32(&mut m, OLD, 2);
        for (n, value) in [7, 9, SLOT as u64].into_iter().enumerate() { put(&mut m, HEAP + n * 8, value); }
        put(&mut m, SLOT + abi::VIEW_OFFSET as usize, 0x77);
        for n in 0..WORDS { put(&mut m, first + n * 8, n as u64 + 100); }
        // The view is an address in the slot.
        for n in 0..abi::Birth::MOVED as usize { put(&mut m, IMAGE + n * 8, u64::from(abi::VIEW_OFFSET) | u64::from(abi::RECORD_FIELDS) << 32); }
        put(&mut m, first, 1 | 1 << 32);
        for (offset, value) in [
            (offset_of!(abi::Birth, image), IMAGE), (offset_of!(abi::Birth, left), HEAP), (offset_of!(abi::Birth, due), HEAP + 8),
            (offset_of!(abi::Birth, free), HEAP + 16), (offset_of!(abi::Birth, most), 3),
        ] { put(&mut m, record() + offset, value as u64); }
        put32(&mut m, record() + offset_of!(abi::Birth, at), abi::RECORD_FIELDS);
        put32(&mut m, record() + offset_of!(abi::Birth, rest), WORDS as u32 - abi::Birth::HEAD);
        m
    }

    /// Make a closure of [`FUNCTION`] in register `to`, which has no last owner of anything.
    fn make(mem: Vec<u8>, to: u64) -> (u64, Vec<u8>) {
        let mut f = Function::new("closure", signature());
        let mut b = FunctionBuilder::new(&mut f);
        let clear = b.func.import_function(Signature::new(vec![Type::I64, Type::I64, Type::I32, Type::I32, Type::I32, Type::I32], vec![Type::I32]), 1);
        emit_closure(&mut b, clear, COUNT);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let mut env = BufferEnv { mem };
        let made = run(&f, &mut env, &[0, REGS as u64, to, u64::from(FUNCTION)]).unwrap()[0];
        (made, env.mem)
    }

    #[test]
    fn a_closure_is_the_image_with_its_own_function() {
        for to in [0, 1] {
            let (made, m) = make(memory(), to);
            assert_eq!(made, 1);
            assert_eq!((get(&m, HEAP), get(&m, HEAP + 16)), (6, 0x77));
            assert_eq!((get(&m, SLOT), get(&m, SLOT + 8)), (1 | 1 << 32, (SLOT + abi::RECORD_FIELDS as usize) as u64));
            assert_eq!(get32(&m, SLOT + abi::CLOSURE_INDEX as usize), FUNCTION);
            let marker = abi::RECORD_FIELDS as usize + offset_of!(abi::Direct, length);
            assert_eq!(get(&m, SLOT + marker), abi::closure_marker(FUNCTION, COUNT));
            for n in (2..WORDS).filter(|n| ![marker / 8, abi::CLOSURE_INDEX as usize / 8].contains(n)) {
                assert_eq!(get(&m, SLOT + n * 8), n as u64 + 100, "{n}");
            }
            let at = REGS + to as usize * 16;
            assert_eq!((get32(&m, at), get(&m, at + 8)), (abi::REF, SLOT as u64));
            // What the register held lost an owner.
            assert_eq!(get32(&m, OLD), if to == 1 { 1 } else { 2 });
        }
    }

    #[test]
    fn without_a_record_or_a_slot_nothing_changes() {
        for (at, value) in [
            (STACK + offset_of!(abi::CallStack, closures), 0), (record() + offset_of!(abi::Birth, image), 0),
            (HEAP + 16, 0), (HEAP, 1), (record() + offset_of!(abi::Birth, most), 2),
        ] {
            let mut m = memory();
            put(&mut m, at, value);
            assert_eq!(make(m.clone(), 1), (0, m), "{at}");
        }
    }
}
