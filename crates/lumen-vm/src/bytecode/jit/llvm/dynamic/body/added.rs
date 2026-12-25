//! A store that adds its field to an object. The runtime tells the site which step along the shared
//! shapes the last such store took (see [`abi::Method`]). An object of the same shape and prototype
//! with room for one more field takes that step here, without a service. One helper does it for every
//! site of a module.
use super::{abi, borrowed, emit, words, Bin, FunctionBuilder, IntCC, Lower, MemKind, Rules, Type, Value};
use lumen_codegen::{ConvOp, Function, Signature};
use std::mem::offset_of;

const ADD: u32 = (1 << 27) + 0x50_0010;
const MOVE: u32 = (1 << 27) + 0x50_0014;

/// `(context, registers, source, object, site)`, the last three as I32. Answers whether it stored.
fn signature() -> Signature {
    use Type::{I32, I64};
    Signature::new(vec![I64, I64, I32, I32, I32], vec![I32])
}

impl Lower<'_, '_, '_> {
    /// Add the field of the store `site` to the object in `on`, with the value in `src`, when the
    /// site's record says how. The I32 result is 1 then. Otherwise nothing changed.
    pub(super) fn add_field(&mut self, src: u32, on: u32, site: u32) -> Result<Value, String> {
        let removes = self.rules.has(Rules::NIL_REMOVES);
        // A value that nothing reads any more goes to the field.
        let moves = src != on && self.ends.ends(self.pc, src as usize);
        let id = if moves { MOVE } else { ADD } + u32::from(removes);
        let helper = self.build.reference(&mut self.b, &mut self.refs, id, signature(), |build, sig| {
            let name = format!("{}_{}field", if moves { "move" } else { "add" }, if removes { "present_" } else { "" });
            let mut f = Function::new(&name, sig.clone());
            let mut body = FunctionBuilder::new(&mut f);
            emit_add(&mut body, removes, moves);
            body.finish();
            build.module.define_local(id, &f, &[0, 1], &[], 0, true)
        })?;
        let args = [self.ctx, self.base, self.int(src), self.int(on), self.int(site)];
        Ok(self.b.call_fn(helper, &args)[0])
    }
}

/// With `removes`, storing NIL adds no field. With `moves` the register is NIL after.
fn emit_add(b: &mut FunctionBuilder<'_>, removes: bool, moves: bool) {
    let field = |offset: usize| offset as i32;
    let entry = b.create_entry_block();
    let p = b.block_params(entry).to_vec();
    let (ctx, regs, src, on, site) = (p[0], p[1], p[2], p[3], p[4]);
    let miss = b.create_block();
    let word_at = |b: &mut FunctionBuilder<'_>, r: Value| {
        let wide = b.convert(ConvOp::Uext, Type::I64, r);
        b.scaled_addr(regs, wide, i64::from(abi::WORD_BYTES))
    };
    let object = word_at(b, on);
    let view = borrowed::view(b, object, miss);
    let (stack, record) = borrowed::record_of(b, ctx, site, miss);

    // The record is one of an added field, for this shape and prototype, and nothing it relies on
    // changed. A table that may not take a field in place has no room.
    let step = offset_of!(abi::Method, function);
    let (shape, proto) = (
        b.load(MemKind::I64, view, field(offset_of!(abi::Direct, shape))),
        b.load(MemKind::I64, view, field(offset_of!(abi::Direct, proto))),
    );
    let (from, inherits) = (
        b.load(MemKind::I64, record, field(offset_of!(abi::Method, shape))),
        b.load(MemKind::I64, record, field(offset_of!(abi::Method, proto))),
    );
    let counter = b.load(MemKind::I64, stack, field(offset_of!(abi::CallStack, changes)));
    let now = b.load(MemKind::I32, counter, 0);
    let then = b.load(MemKind::I32, record, field(offset_of!(abi::Method, changes)));
    let replaces = b.load(MemKind::I32, record, field(offset_of!(abi::Method, slot)));
    let count = b.load(MemKind::I64U32, record, field(step + abi::AUX_OFFSET as usize));
    let room = b.load(MemKind::I64, view, field(offset_of!(abi::Direct, field_room)));
    let value = word_at(b, src);
    let tag = borrowed::tag(b, value);
    let (none, zero) = (b.iconst(Type::I32, 0), b.iconst(Type::I64, 0));
    let hole = b.iconst(Type::I32, i64::from(abi::HOLE));
    let mut tests = vec![
        b.icmp(IntCC::Eq, shape, from),
        b.icmp(IntCC::Ne, shape, zero),
        b.icmp(IntCC::Eq, proto, inherits),
        b.icmp(IntCC::Ne, proto, zero),
        b.icmp(IntCC::Eq, now, then),
        b.icmp(IntCC::Eq, replaces, none),
        b.icmp(IntCC::Ne, count, zero),
        b.icmp(IntCC::Ule, count, room),
        b.icmp(IntCC::Ne, tag, hole),
    ];
    if removes {
        let nil = b.iconst(Type::I32, i64::from(abi::NIL));
        tests.push(b.icmp(IntCC::Ne, tag, nil));
    }
    let hit = emit::all(b, &tests);
    b.guard(hit, miss);

    // Fill the slot, then have the table and its view say that it is there.
    let slots = b.load(MemKind::I64, view, field(offset_of!(abi::Direct, slots)));
    let one = b.iconst(Type::I64, 1);
    let last = b.binary(Bin::Isub, count, one);
    let slot = b.scaled_addr(slots, last, i64::from(abi::WORD_BYTES));
    if moves {
        for offset in [0, abi::BITS_OFFSET as i32] {
            let half = b.load(MemKind::I64, value, offset);
            b.store(MemKind::I64, slot, half, offset);
        }
        b.store(MemKind::I64, value, zero, 0);
        b.store(MemKind::I64, value, zero, abi::BITS_OFFSET as i32);
    } else {
        words::copy_into(b, value, tag, slot);
    }
    let to = b.load(MemKind::I64, record, field(step + abi::BITS_OFFSET as usize));
    let grown = b.load(MemKind::I64, view, field(offset_of!(abi::Direct, grown)));
    let lasting = b.iconst(Type::I64, abi::GROWN_LASTING as i64);
    let held = b.binary(Bin::Bor, to, lasting);
    b.store(MemKind::I64, grown, held, abi::GROWN_SHAPE_OFFSET);
    b.store(MemKind::I64, grown, count, abi::GROWN_COUNT_OFFSET);
    b.store(MemKind::I64, view, to, field(offset_of!(abi::Direct, shape)));
    // An object that has its fields in its slot tells their shape there, too.
    let object = b.load(MemKind::I64, object, abi::BITS_OFFSET as i32);
    let own = b.load(MemKind::I64, object, abi::RECORD_SHAPE as i32);
    let here = b.icmp(IntCC::Ne, own, zero);
    let own = b.select(here, to, zero);
    b.store(MemKind::I64, object, own, abi::RECORD_SHAPE as i32);
    // The object's own functions may be others now.
    #[cfg(target_pointer_width = "64")]
    b.store(MemKind::I32, view, none, field(offset_of!(abi::Direct, own_native)));
    let stored = b.iconst(Type::I32, 1);
    b.ret(&[stored]);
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
    const RECORD: usize = 576;
    const REGS: usize = 704;
    const BOX: usize = 800;
    const VIEW: usize = 896;
    const GROWN: usize = 1024;
    const SLOTS: usize = 1088;
    const BEFORE: u64 = 0x1000;
    const AFTER: u64 = 0x2000;

    fn put(mem: &mut [u8], at: usize, value: u64) { mem[at..at + 8].copy_from_slice(&value.to_le_bytes()); }
    fn put32(mem: &mut [u8], at: usize, value: u32) { mem[at..at + 4].copy_from_slice(&value.to_le_bytes()); }
    fn get(mem: &[u8], at: usize) -> u64 { u64::from_le_bytes(mem[at..at + 8].try_into().unwrap()) }

    /// An object with one field of the shape `BEFORE` in register 1, room for two, and the number 7
    /// in register 0. The site's record leads to `AFTER`.
    fn memory() -> Vec<u8> {
        let mut m = vec![0; 1200];
        put(&mut m, 0, STACK as u64);
        put(&mut m, STACK + offset_of!(abi::CallStack, methods), RECORD as u64);
        put(&mut m, STACK + offset_of!(abi::CallStack, method_count), 1);
        put(&mut m, STACK + offset_of!(abi::CallStack, changes), COUNTER as u64);
        put32(&mut m, COUNTER, 5);
        put(&mut m, RECORD + offset_of!(abi::Method, shape), BEFORE);
        put(&mut m, RECORD + offset_of!(abi::Method, proto), 0x40);
        put32(&mut m, RECORD + offset_of!(abi::Method, function) + abi::AUX_OFFSET as usize, 2);
        put(&mut m, RECORD + offset_of!(abi::Method, function) + abi::BITS_OFFSET as usize, AFTER);
        put32(&mut m, RECORD + offset_of!(abi::Method, changes), 5);
        put32(&mut m, REGS, abi::INT);
        put(&mut m, REGS + 8, 7);
        put32(&mut m, REGS + 16, abi::REF);
        put(&mut m, REGS + 24, BOX as u64);
        put(&mut m, BOX + abi::VIEW_OFFSET as usize, VIEW as u64);
        put(&mut m, VIEW + offset_of!(abi::Direct, shape), BEFORE);
        put(&mut m, VIEW + offset_of!(abi::Direct, proto), 0x40);
        put(&mut m, VIEW + offset_of!(abi::Direct, slots), SLOTS as u64);
        put(&mut m, VIEW + offset_of!(abi::Direct, grown), GROWN as u64);
        put(&mut m, VIEW + offset_of!(abi::Direct, field_room), 2);
        put32(&mut m, VIEW + offset_of!(abi::Direct, own_native), 9);
        put(&mut m, GROWN, BEFORE | abi::GROWN_LASTING);
        put(&mut m, GROWN + abi::GROWN_COUNT_OFFSET as usize, 1);
        m
    }

    fn add(removes: bool, mem: Vec<u8>) -> (u64, Vec<u8>) { run_add(removes, false, mem) }

    fn run_add(removes: bool, moves: bool, mem: Vec<u8>) -> (u64, Vec<u8>) {
        let mut f = Function::new("add", signature());
        let mut b = FunctionBuilder::new(&mut f);
        emit_add(&mut b, removes, moves);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let mut env = BufferEnv { mem };
        let result = run(&f, &mut env, &[0, REGS as u64, 0, 1, 1]).unwrap()[0];
        (result, env.mem)
    }

    #[test]
    fn a_learned_step_fills_the_slot_and_publishes_the_next_shape() {
        let (stored, m) = add(false, memory());
        assert_eq!(stored, 1);
        assert_eq!((get(&m, SLOTS + 16) as u32, get(&m, SLOTS + 24)), (abi::INT, 7));
        assert_eq!((get(&m, GROWN), get(&m, GROWN + abi::GROWN_COUNT_OFFSET as usize)), (AFTER | abi::GROWN_LASTING, 2));
        assert_eq!(get(&m, VIEW + offset_of!(abi::Direct, shape)), AFTER);
        assert_eq!(get(&m, VIEW + offset_of!(abi::Direct, own_native)) as u32, 0);
    }

    #[test]
    fn a_reference_is_counted_once_more_or_moves() {
        const CHILD: usize = 1160;
        for moves in [false, true] {
            let mut m = memory();
            put32(&mut m, REGS, abi::REF);
            put(&mut m, REGS + 8, CHILD as u64);
            put32(&mut m, CHILD, 5);
            let missed = { let mut m = m.clone(); put32(&mut m, COUNTER, 6); m };
            assert_eq!(run_add(false, moves, missed.clone()), (0, missed));
            let (stored, m) = run_add(false, moves, m);
            assert_eq!((stored, get(&m, SLOTS + 16) as u32, get(&m, SLOTS + 24)), (1, abi::REF, CHILD as u64));
            assert_eq!(get(&m, CHILD) as u32, if moves { 5 } else { 6 });
            assert_eq!((get(&m, REGS), get(&m, REGS + 8)), if moves { (0, 0) } else { (u64::from(abi::REF), CHILD as u64) });
        }
    }

    #[test]
    fn an_object_tells_the_next_shape_only_where_it_told_one() {
        let own = BOX + abi::RECORD_SHAPE as usize;
        for (before, after) in [(BEFORE, AFTER), (0, 0)] {
            let mut m = memory();
            put(&mut m, own, before);
            let (stored, m) = add(false, m);
            assert_eq!((stored, get(&m, own)), (1, after));
        }
    }

    #[test]
    fn anything_the_record_does_not_describe_changes_nothing() {
        let method = |f: usize| RECORD + f;
        let direct = |f: usize| VIEW + f;
        for (at, value) in [
            (COUNTER, 6), (REGS, abi::HOLE), (REGS + 16, abi::INT),
            (method(offset_of!(abi::Method, slot)), 1),
            (method(offset_of!(abi::Method, function)) + abi::AUX_OFFSET as usize, 0),
            (direct(offset_of!(abi::Direct, field_room)), 1),
            (direct(offset_of!(abi::Direct, shape)), 0x3000),
            (direct(offset_of!(abi::Direct, proto)), 1),
            (STACK + offset_of!(abi::CallStack, method_count), 0),
        ] {
            let mut m = memory();
            put32(&mut m, at, value);
            assert_eq!(add(false, m.clone()), (0, m), "a change at {at}");
        }
        let mut m = memory();
        put32(&mut m, REGS, abi::NIL);
        assert_eq!(add(true, m.clone()), (0, m.clone()));
        assert_eq!(add(false, m).0, 1);
    }
}
