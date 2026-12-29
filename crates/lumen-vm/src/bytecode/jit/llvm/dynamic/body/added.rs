//! A store that adds its field to an object. The runtime tells the site which step along the shared
//! shapes the last such store took (see [`abi::Method`]). An object of the same shape and prototype
//! with room for one more field takes that step here, without a service. A site that meets several shapes finds
//! the step for each, or the slot where the object has the field already, by shape and name (see [`abi::Lookup`]).
//! Initializing stores try their own record inline. All sites share the full lookup.
use super::super::births::changes;
use super::{abi, borrowed, direct, emit, found, words, Bin, Block, FunctionBuilder, IntCC, Lower, MemKind, Rules, Type, Value};
use lumen_codegen::{ConvOp, Function, Signature};
use std::mem::offset_of;

const ADD: u32 = super::super::helpers::ADD_FIELD;

#[derive(Clone, Copy, Default)]
struct Way {
    /// Storing NIL adds no field.
    removes: bool,
    /// The register is NIL after.
    moves: bool,
    /// Only a site itself knows how it stores.
    alone: bool,
    /// Only objects without a table get fields.
    bare: bool,
    /// There is no site.
    apart: bool,
}

/// `(context, registers, source, object, site, name)`, the last four as I32. Answers whether it stored.
fn signature() -> Signature {
    use Type::{I32, I64};
    Signature::new(vec![I64, I64, I32, I32, I32, I32], vec![I32])
}

impl Lower<'_, '_, '_> {
    fn way(&self, src: u32, on: u32) -> Way {
        Way {
            removes: self.rules.has(Rules::NIL_REMOVES),
            moves: src != on && self.ends.ends(self.pc, src as usize),
            alone: self.rules.has(Rules::FIELD_ROLES),
            bare: false,
            apart: false,
        }
    }

    pub(super) fn initial_store(&mut self, src: u32, on: u32, site: u32, miss: Block) {
        let way = Way { alone: true, bare: true, ..self.way(src, on) };
        let args = [self.ctx, self.base, self.int(src), self.int(on), self.int(site), self.int(0)];
        let done = self.b.create_block();
        store(&mut self.b, way, args, done, miss);
        self.b.switch_to_block(done);
    }

    /// Add the field `name`, a constant, of the store `site` to the object in `on`, with the value in `src`, when
    /// a record says how, or replace it where the object has it. The I32 result is 1 then. Otherwise nothing changed.
    pub(super) fn add_field(&mut self, src: u32, on: u32, site: u32, name: u32) -> Result<Value, String> {
        self.add_or_replace(src, on, site, name, true)
    }

    /// [`Self::add_field`], which only `replaces` a field when told to.
    pub(super) fn add_or_replace(&mut self, src: u32, on: u32, site: u32, name: u32, replaces: bool) -> Result<Value, String> {
        self.record_rules()?;
        let mut way = self.way(src, on);
        way.alone |= !replaces;
        let id = ADD + u32::from(way.removes) + 2 * u32::from(way.moves) + 4 * u32::from(way.alone);
        let helper = self.build.reference(&mut self.b, &mut self.refs, id, signature(), |build, sig| {
            let mut f = Function::new(&format!("add_field_{}", id - ADD), sig.clone());
            let mut body = FunctionBuilder::new(&mut f);
            emit_add(&mut body, way);
            body.finish();
            build.module.define_local(id, &f, &[0, 1], &[], 0, true)
        })?;
        let args = [self.ctx, self.base, self.int(src), self.int(on), self.int(site), self.int(name)];
        Ok(self.b.call_fn(helper, &args)[0])
    }
}

/// Store what is in the register `src` in the field with the constant index `name` of the object in the register `on`, as
/// the shared records say. The order is `(context, registers, src, on, name)`, the last three as I32.
pub(super) fn store_named(b: &mut FunctionBuilder<'_>, [ctx, regs, src, on, name]: [Value; 5], done: Block, miss: Block) {
    store(b, Way { apart: true, ..Way::default() }, [ctx, regs, src, on, name, name], done, miss);
}

/// The step that the shared record for the shape and the name gives: the next shape and the count of fields with it.
/// Control goes to `miss` when there is none for this prototype.
fn shared_step(b: &mut FunctionBuilder<'_>, ctx: Value, (shape, proto): (Value, Value), name: Value, miss: Block) -> (Value, Value) {
    let field = |offset: usize| offset as i32;
    let (stack, record) = found::probe(b, ctx, shape, name, abi::Lookup::STORES, miss);
    let kind = b.load(MemKind::I32, record, field(offset_of!(abi::Lookup, kind)));
    let inherits = b.load(MemKind::I64, record, field(offset_of!(abi::Lookup, proto)));
    let then = b.load(MemKind::I32, record, field(offset_of!(abi::Lookup, changes)));
    let now = changes(b, stack);
    let (wanted, zero) = (b.iconst(Type::I32, i64::from(abi::LOOKUP_ADD)), b.iconst(Type::I64, 0));
    let tests = [
        b.icmp(IntCC::Eq, kind, wanted),
        b.icmp(IntCC::Eq, proto, inherits),
        b.icmp(IntCC::Ne, proto, zero),
        b.icmp(IntCC::Eq, now, then),
    ];
    let hit = emit::all(b, &tests);
    b.guard(hit, miss);
    let value = offset_of!(abi::Lookup, value);
    (b.load(MemKind::I64, record, field(value + abi::BITS_OFFSET as usize)), b.load(MemKind::I64U32, record, field(value + abi::AUX_OFFSET as usize)))
}

/// Replace what `object` has in the slot that the shared record for the shape and the name gives.
/// Control goes to `miss` with nothing changed when there is none, or the word there is the last owner of an object.
fn replace(b: &mut FunctionBuilder<'_>, ctx: Value, (object, shape): (Value, Value), name: Value, (value, tag): (Value, Value), moves: bool, miss: Block) {
    let field = |offset: usize| offset as i32;
    let (_, record) = found::probe(b, ctx, shape, name, 0, miss);
    let kind = b.load(MemKind::I32, record, field(offset_of!(abi::Lookup, kind)));
    let wanted = b.iconst(Type::I32, i64::from(abi::LOOKUP_SLOT));
    let hit = b.icmp(IntCC::Eq, kind, wanted);
    b.guard(hit, miss);
    let open = borrowed::open(b, object);
    open.check(b, miss);
    let place = b.load(MemKind::I64, record, field(offset_of!(abi::Lookup, value)) + abi::BITS_OFFSET as i32);
    let at = b.scaled_addr(open.slots, place, i64::from(abi::WORD_BYTES));
    borrowed::present(b, at, miss);
    let ready = b.create_block();
    direct::vacate(b, at, ready, miss);
    b.switch_to_block(ready);
    give(b, value, tag, at, moves);
    open.forget_natives(b);
}

/// Put the word at `value` in the empty place `at`, with another owner unless it `moves`.
pub(super) fn give(b: &mut FunctionBuilder<'_>, value: Value, tag: Value, at: Value, moves: bool) {
    if !moves { return words::copy_into(b, value, tag, at); }
    let zero = b.iconst(Type::I64, 0);
    for offset in [0, abi::BITS_OFFSET as i32] {
        let half = b.load(MemKind::I64, value, offset);
        b.store(MemKind::I64, at, half, offset);
    }
    b.store(MemKind::I64, value, zero, 0);
    b.store(MemKind::I64, value, zero, abi::BITS_OFFSET as i32);
}

/// Go to `bare` where `object` has no table and room for `count` fields, which is not zero.
pub(super) fn room(b: &mut FunctionBuilder<'_>, object: Value, count: Value, bare: Block, other: Block) {
    let room = b.load(MemKind::I64U32, object, abi::RECORD_ROOM as i32);
    // With no fields and no room neither holds: one less than zero is the largest number.
    let one = b.iconst(Type::I64, 1);
    let last = b.binary(Bin::Isub, count, one);
    let fits = b.icmp(IntCC::Ult, last, room);
    b.brif(fits, bare, &[], other, &[]);
}

/// Have an object without a table say that it has the shape `to` with `count` fields, which are there.
pub(super) fn publish(b: &mut FunctionBuilder<'_>, object: Value, to: Value, count: Value) {
    let count = b.convert(ConvOp::Wrap, Type::I32, count);
    b.store(MemKind::I64, object, to, abi::RECORD_SHAPE as i32);
    b.store(MemKind::I32, object, count, abi::RECORD_COUNT as i32);
}

/// The same for one with a table, which has this view.
fn publish_table(b: &mut FunctionBuilder<'_>, object: Value, view: Value, to: Value, count: Value) {
    let zero = b.iconst(Type::I64, 0);
    let grown = b.load(MemKind::I64, view, offset_of!(abi::Direct, grown) as i32);
    let lasting = b.iconst(Type::I64, abi::GROWN_LASTING as i64);
    let held = b.binary(Bin::Bor, to, lasting);
    b.store(MemKind::I64, grown, held, abi::GROWN_SHAPE_OFFSET);
    b.store(MemKind::I64, grown, count, abi::GROWN_COUNT_OFFSET);
    b.store(MemKind::I64, view, to, offset_of!(abi::Direct, shape) as i32);
    // An object that has its fields in its slot tells their shape there, too.
    let own = b.load(MemKind::I64, object, abi::RECORD_SHAPE as i32);
    let here = b.icmp(IntCC::Ne, own, zero);
    let own = b.select(here, to, zero);
    b.store(MemKind::I64, object, own, abi::RECORD_SHAPE as i32);
    // The object's own functions may be others now.
    #[cfg(target_pointer_width = "64")]
    {
        let none = b.iconst(Type::I32, 0);
        b.store(MemKind::I32, view, none, offset_of!(abi::Direct, own_native) as i32);
    }
}

fn emit_add(b: &mut FunctionBuilder<'_>, way: Way) {
    let entry = b.create_entry_block();
    let args = b.block_params(entry).try_into().unwrap();
    let (done, miss) = (b.create_block(), b.create_block());
    store(b, way, args, done, miss);
    for (block, answer) in [(done, 1), (miss, 0)] {
        b.switch_to_block(block);
        let result = b.iconst(Type::I32, answer);
        b.ret(&[result]);
    }
}

fn store(b: &mut FunctionBuilder<'_>, Way { removes, moves, alone, bare, apart }: Way, [ctx, regs, src, on, site, name]: [Value; 6], done: Block, miss: Block) {
    let field = |offset: usize| offset as i32;
    let (other, takes) = (b.create_block(), b.create_block());
    let (to, count) = (b.append_block_param(takes, Type::I64), b.append_block_param(takes, Type::I64));
    let word_at = |b: &mut FunctionBuilder<'_>, r: Value| {
        let wide = b.convert(ConvOp::Uext, Type::I64, r);
        b.scaled_addr(regs, wide, i64::from(abi::WORD_BYTES))
    };
    let object = word_at(b, on);
    let object = borrowed::object(b, object, miss);
    let borrowed::Told { shape, proto, view, .. } = borrowed::told(b, object, miss);
    let value = word_at(b, src);
    let tag = borrowed::tag(b, value);
    borrowed::present(b, value, miss);
    if removes {
        let nil = b.iconst(Type::I32, i64::from(abi::NIL));
        let some = b.icmp(IntCC::Ne, tag, nil);
        b.guard(some, miss);
    }
    let absent = b.create_block();
    let learned = b.append_block_param(other, Type::I32);
    if apart { b.jump(absent, &[]); } else {
        let (stack, record) = borrowed::record_of(b, ctx, site, absent);
        let now = changes(b, stack);
        let (hit, next, own_count) = step(b, record, shape, proto, now);
        let differs = b.create_block();
        b.brif(hit, takes, &[next, own_count], differs, &[]);
        b.switch_to_block(differs);
        let keeps = if alone { b.iconst(Type::I32, 0) } else { holds(b, record, now) };
        b.jump(other, &[keeps]);
    }
    b.switch_to_block(absent);
    let nothing = b.iconst(Type::I32, i64::from(apart));
    b.jump(other, &[nothing]);

    b.switch_to_block(other);
    if alone {
        b.jump(miss, &[]);
    } else {
        let has = b.create_block();
        let (next, count) = shared_step(b, ctx, (shape, proto), name, has);
        // The service teaches a site its first step. What constructs an object at once reads the sites only.
        b.guard(learned, miss);
        b.jump(takes, &[next, count]);
        b.switch_to_block(has);
        replace(b, ctx, (object, shape), name, (value, tag), moves, miss);
        b.jump(done, &[]);
    }

    // Fill the slot, then have the object say that it is there.
    b.switch_to_block(takes);
    let one = b.iconst(Type::I64, 1);
    let last = b.binary(Bin::Isub, count, one);
    let (own, table) = (b.create_block(), if bare { miss } else { b.create_block() });
    room(b, object, count, own, table);
    b.switch_to_block(own);
    let fields = borrowed::own_fields(b, object);
    let slot = b.scaled_addr(fields.slots, last, i64::from(abi::WORD_BYTES));
    give(b, value, tag, slot, moves);
    publish(b, object, to, count);
    b.jump(done, &[]);
    if bare { return; }

    b.switch_to_block(table);
    b.mark_cold();
    borrowed::even(b, view, true, miss);
    let room = b.load(MemKind::I64, view, field(offset_of!(abi::Direct, field_room)));
    let zero = b.iconst(Type::I64, 0);
    let tests = [b.icmp(IntCC::Ne, count, zero), b.icmp(IntCC::Ule, count, room)];
    let fits = emit::all(b, &tests);
    b.guard(fits, miss);
    let slots = b.load(MemKind::I64, view, field(offset_of!(abi::Direct, slots)));
    let slot = b.scaled_addr(slots, last, i64::from(abi::WORD_BYTES));
    give(b, value, tag, slot, moves);
    publish_table(b, object, view, to, count);
    b.jump(done, &[]);
}

/// Whether the site knows a step or a slot of some shape that is still right.
fn holds(b: &mut FunctionBuilder<'_>, record: Value, now: Value) -> Value {
    let field = |offset: usize| offset as i32;
    let shape = b.load(MemKind::I64, record, field(offset_of!(abi::Method, shape)));
    let then = b.load(MemKind::I32, record, field(offset_of!(abi::Method, changes)));
    let slot = b.load(MemKind::I32, record, field(offset_of!(abi::Method, slot)));
    let (none, zero) = (b.iconst(Type::I32, 0), b.iconst(Type::I64, 0));
    let some = b.icmp(IntCC::Ne, shape, zero);
    let replaces = b.icmp(IntCC::Ne, slot, none);
    let current = b.icmp(IntCC::Eq, now, then);
    let right = b.binary(Bin::Bor, replaces, current);
    b.binary(Bin::Band, some, right)
}

/// Whether this site's addition still applies, the resulting shape and the count
/// with the new field. A zero count is not an addition. Check it against room or
/// the expected slot before using the shape.
fn step(b: &mut FunctionBuilder<'_>, record: Value, shape: Value, proto: Value, now: Value) -> (Value, Value, Value) {
    let field = |offset: usize| offset as i32;
    let from = b.load(MemKind::I64, record, field(offset_of!(abi::Method, shape)));
    let inherits = b.load(MemKind::I64, record, field(offset_of!(abi::Method, proto)));
    let then = b.load(MemKind::I32, record, field(offset_of!(abi::Method, changes)));
    let replaces = b.load(MemKind::I32, record, field(offset_of!(abi::Method, slot)));
    let value = offset_of!(abi::Method, function);
    let count = b.load(MemKind::I64U32, record, field(value + abi::AUX_OFFSET as usize));
    let next = b.load(MemKind::I64, record, field(value + abi::BITS_OFFSET as usize));
    let (none, zero) = (b.iconst(Type::I32, 0), b.iconst(Type::I64, 0));
    let tests = [
        b.icmp(IntCC::Eq, shape, from),
        b.icmp(IntCC::Ne, shape, zero),
        b.icmp(IntCC::Eq, proto, inherits),
        b.icmp(IntCC::Ne, proto, zero),
        b.icmp(IntCC::Eq, now, then),
        b.icmp(IntCC::Eq, replaces, none),
    ];
    (emit::all(b, &tests), next, count)
}

/// Prove the whole path from an empty shape before making any change. Each
/// record is for a particular store instruction. Its predecessor must be the
/// previous record's successor, including when two classes use the same names.
pub(super) fn chain(
    b: &mut FunctionBuilder<'_>, stack: Value, sites: &[u32], mut shape: Value, proto: Value, now: Value, miss: Block,
) -> Value {
    let count = b.load(MemKind::I64, stack, offset_of!(abi::CallStack, method_count) as i32);
    let last = b.iconst(Type::I64, i64::from(*sites.iter().max().unwrap()));
    let fits = b.icmp(IntCC::Ule, last, count);
    b.guard(fits, miss);
    let first = b.load(MemKind::I64, stack, offset_of!(abi::CallStack, methods) as i32);
    let mut tests = Vec::with_capacity(2 * sites.len());
    for (i, &site) in sites.iter().enumerate() {
        let index = b.iconst(Type::I64, i64::from(site - 1));
        let record = b.scaled_addr(first, index, std::mem::size_of::<abi::Method>() as i64);
        let (hit, next, fields) = step(b, record, shape, proto, now);
        let wanted = b.iconst(Type::I64, i as i64 + 1);
        tests.extend([hit, b.icmp(IntCC::Eq, fields, wanted)]);
        shape = next;
    }
    let hit = emit::all(b, &tests);
    b.guard(hit, miss);
    shape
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
    const RECORDS: usize = 1216;
    /// An object without a table, and its first field.
    const BARE: usize = 1536;
    const FIELDS: usize = BARE + abi::RECORD_FIELDS as usize;
    const NAME: u32 = 9;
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

    /// The same with an object that has no table, whose view is not to be looked at.
    fn bare(mut m: Vec<u8>) -> Vec<u8> {
        m.resize(FIELDS + 32, 0);
        put(&mut m, REGS + 24, BARE as u64);
        put(&mut m, BARE + abi::VIEW_OFFSET as usize, 1);
        put(&mut m, BARE + abi::RECORD_SHAPE as usize, BEFORE);
        put(&mut m, BARE + abi::RECORD_PROTO as usize, 0x40);
        put32(&mut m, BARE + abi::RECORD_COUNT as usize, 1);
        put32(&mut m, BARE + abi::RECORD_ROOM as usize, 2);
        put32(&mut m, FIELDS, abi::INT);
        put(&mut m, FIELDS + 8, 1);
        m
    }

    /// The shape and the count that it says.
    fn says(m: &[u8]) -> (u64, u32) { (get(m, BARE + abi::RECORD_SHAPE as usize), get(m, BARE + abi::RECORD_COUNT as usize) as u32) }

    fn add(removes: bool, mem: Vec<u8>) -> (u64, Vec<u8>) { run_add(removes, false, mem) }

    fn run_add(removes: bool, moves: bool, mem: Vec<u8>) -> (u64, Vec<u8>) { run_way(Way { removes, moves, ..Way::default() }, mem) }

    fn run_way(way: Way, mem: Vec<u8>) -> (u64, Vec<u8>) {
        let mut f = Function::new("add", signature());
        let mut b = FunctionBuilder::new(&mut f);
        emit_add(&mut b, way);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let mut env = BufferEnv { mem };
        let result = run(&f, &mut env, &[0, REGS as u64, 0, 1, 1, u64::from(NAME)]).unwrap()[0];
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
    fn an_object_without_a_table_gets_a_field_and_says_so_itself() {
        let step = shared(abi::LOOKUP_ADD, abi::Lookup::STORES, abi::Word { tag: abi::NIL, aux: 2, bits: AFTER });
        for (m, way) in [(memory(), Way::default()), (memory(), Way { alone: true, bare: true, ..Way::default() }), (step, Way::default())] {
            let (stored, m) = run_way(way, bare(m));
            assert_eq!((stored, says(&m), get(&m, BARE + abi::RECORD_COUNT as usize) >> 32), (1, (AFTER, 2), 2));
            assert_eq!((get(&m, FIELDS + 16) as u32, get(&m, FIELDS + 24), get(&m, FIELDS + 8)), (abi::INT, 7, 1));
        }
        for (at, value) in [
            (BARE + abi::RECORD_ROOM as usize, 1), (BARE + abi::RECORD_PROTO as usize, 1), (BARE + abi::RECORD_SHAPE as usize, 0x3000),
            (BARE + abi::RECORD_SHAPE as usize, 0), (COUNTER, 6),
        ] {
            let mut m = bare(memory());
            put32(&mut m, at, value);
            assert_eq!(add(false, m.clone()), (0, m), "a change at {at}");
        }
        // Where only such an object is expected, a table is for the others.
        let table = memory();
        assert_eq!(run_way(Way { alone: true, bare: true, ..Way::default() }, table.clone()), (0, table));
    }

    #[test]
    fn all_additions_must_link_at_one_count_before_the_first_store() {
        let mut f = Function::new("chain", Signature::new(vec![Type::I64], vec![Type::I64]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let stack = b.block_params(entry)[0];
        let miss = b.create_block();
        let shape = b.iconst(Type::I64, BEFORE as i64);
        let proto = b.iconst(Type::I64, 0x40);
        let now = changes(&mut b, stack);
        let next = chain(&mut b, stack, &[1, 2], shape, proto, now, miss);
        b.ret(&[next]);
        b.switch_to_block(miss);
        b.ret(&[shape]);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let result = |m: Vec<u8>| {
            let mut env = BufferEnv { mem: m.clone() };
            let shape = run(&f, &mut env, &[STACK as u64]).unwrap()[0];
            assert_eq!(env.mem, m);
            shape
        };
        let mut m = memory();
        let width = std::mem::size_of::<abi::Method>();
        let second = RECORD + width;
        m.copy_within(RECORD..second, second);
        let count = offset_of!(abi::Method, function) + abi::AUX_OFFSET as usize;
        put(&mut m, STACK + offset_of!(abi::CallStack, method_count), 2);
        put32(&mut m, RECORD + count, 1);
        put(&mut m, second + offset_of!(abi::Method, shape), AFTER);
        put(&mut m, second + offset_of!(abi::Method, function) + abi::BITS_OFFSET as usize, 0x3000);
        assert_eq!(result(m.clone()), 0x3000);
        for (at, value) in [
            (STACK + offset_of!(abi::CallStack, method_count), 1),
            (COUNTER, 6), (RECORD + count, 0), (second + count, 3),
            (second + offset_of!(abi::Method, shape), BEFORE as u32),
            (second + offset_of!(abi::Method, slot), 1),
            (second + offset_of!(abi::Method, changes), 4),
            (second + offset_of!(abi::Method, proto), 0x50),
        ] {
            let mut changed = m.clone();
            put32(&mut changed, at, value);
            assert_eq!(result(changed), BEFORE, "change at {at}");
        }
    }

    /// [`memory`] where the site knows another shape, and a shared record for this one of `kind` under the key bit.
    fn shared(kind: u32, bit: u64, value: abi::Word) -> Vec<u8> {
        let mut m = memory();
        put(&mut m, RECORD + offset_of!(abi::Method, shape), 0x9000);
        m.resize(RECORDS + std::mem::size_of::<abi::Lookup>() * 4, 0);
        put(&mut m, STACK + offset_of!(abi::CallStack, lookups), RECORDS as u64);
        put(&mut m, STACK + offset_of!(abi::CallStack, lookup_mask), 3);
        put(&mut m, VIEW + offset_of!(abi::Direct, writes), SLOTS as u64);
        put32(&mut m, SLOTS, abi::INT);
        put(&mut m, SLOTS + 8, 1);
        let key = abi::Lookup::key(NAME, 0) | bit;
        let r = RECORDS + std::mem::size_of::<abi::Lookup>() * abi::Lookup::index(BEFORE, key, 3) as usize;
        put(&mut m, r + offset_of!(abi::Lookup, shape), BEFORE);
        put(&mut m, r + offset_of!(abi::Lookup, key), key);
        put(&mut m, r + offset_of!(abi::Lookup, proto), 0x40);
        put32(&mut m, r + offset_of!(abi::Lookup, changes), 5);
        put32(&mut m, r + offset_of!(abi::Lookup, kind), kind);
        put32(&mut m, r + offset_of!(abi::Lookup, value) + abi::AUX_OFFSET as usize, value.aux);
        put(&mut m, r + offset_of!(abi::Lookup, value) + abi::BITS_OFFSET as usize, value.bits);
        m
    }

    #[test]
    fn a_site_without_a_step_of_its_own_asks_for_one() {
        let step = shared(abi::LOOKUP_ADD, abi::Lookup::STORES, abi::Word { tag: abi::NIL, aux: 2, bits: AFTER });
        for (at, value) in [
            (RECORD + offset_of!(abi::Method, shape), 0), (RECORD + offset_of!(abi::Method, changes), 4),
            (STACK + offset_of!(abi::CallStack, method_count), 0),
        ] {
            let mut m = step.clone();
            put32(&mut m, at, value);
            assert_eq!(add(false, m.clone()), (0, m), "without {at}");
        }
        // One that replaces the field in other objects keeps that.
        let mut m = step;
        put32(&mut m, RECORD + offset_of!(abi::Method, changes), 4);
        put32(&mut m, RECORD + offset_of!(abi::Method, slot), 1);
        assert_eq!(add(false, m).0, 1);
    }

    #[test]
    fn a_site_of_several_shapes_takes_the_step_that_the_program_knows() {
        let step = shared(abi::LOOKUP_ADD, abi::Lookup::STORES, abi::Word { tag: abi::NIL, aux: 2, bits: AFTER });
        let (stored, m) = add(false, step.clone());
        assert_eq!((stored, get(&m, SLOTS + 16) as u32, get(&m, SLOTS + 24)), (1, abi::INT, 7));
        assert_eq!((get(&m, GROWN), get(&m, VIEW + offset_of!(abi::Direct, shape))), (AFTER | abi::GROWN_LASTING, AFTER));
        // Another count or prototype, no room, a setter there, or a site that alone knows how it stores.
        for (at, value) in [(COUNTER, 6), (VIEW + offset_of!(abi::Direct, proto), 0x50), (VIEW + offset_of!(abi::Direct, field_room), 1)] {
            let mut m = step.clone();
            put32(&mut m, at, value);
            assert_eq!(add(false, m.clone()), (0, m), "a change at {at}");
        }
        let setter = shared(abi::LOOKUP_SETTER, abi::Lookup::STORES, abi::Word { tag: abi::NIL, aux: 2, bits: AFTER });
        assert_eq!(add(false, setter.clone()), (0, setter));
        assert_eq!(run_way(Way { alone: true, ..Way::default() }, step.clone()), (0, step));
    }

    #[test]
    fn a_field_that_the_object_has_is_replaced_where_the_program_knows_its_slot() {
        let slot = abi::Word { tag: abi::NIL, aux: 0, bits: 0 };
        let known = shared(abi::LOOKUP_SLOT, 0, slot);
        for moves in [false, true] {
            let (stored, m) = run_add(false, moves, known.clone());
            assert_eq!((stored, get(&m, SLOTS) as u32, get(&m, SLOTS + 8)), (1, abi::INT, 7));
            assert_eq!((get(&m, GROWN), get(&m, VIEW + offset_of!(abi::Direct, shape))), (BEFORE | abi::GROWN_LASTING, BEFORE));
            assert_eq!(get(&m, REGS + 8), if moves { 0 } else { 7 });
        }
        // Not where the object takes no stores, over a hole, or as the last owner of another object.
        for (at, value) in [(VIEW + offset_of!(abi::Direct, writes), 0), (SLOTS, abi::HOLE)] {
            let mut m = known.clone();
            put32(&mut m, at, value);
            assert_eq!(add(false, m.clone()), (0, m), "a change at {at}");
        }
        let (stored, m) = add(false, bare(known.clone()));
        assert_eq!((stored, says(&m), get(&m, FIELDS) as u32, get(&m, FIELDS + 8)), (1, (BEFORE, 1), abi::INT, 7));
        const CHILD: usize = 1160;
        for (owners, stored) in [(1, 0), (2, 1)] {
            let mut m = known.clone();
            put32(&mut m, SLOTS, abi::REF);
            put(&mut m, SLOTS + 8, CHILD as u64);
            put32(&mut m, CHILD, owners);
            let (done, after) = add(false, m);
            assert_eq!((done, get(&after, CHILD) as u32), (stored, 1));
        }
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
            put(&mut m, BOX + abi::RECORD_PROTO as usize, 0x40);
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
