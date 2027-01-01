//! Borrow frame words and the current data behind an object. None of
//! these addresses can cross a service call or outlive the owning frame.
//! Ordinary code copies a value before releasing any owner. A scalar
//! implementation reads it only until the first failed guard or return.
use super::{abi, emit, ir, words, Bin, Block, Build, ConvOp, Function, FunctionBuilder, IntCC, MemKind, Refs, Rules, Type, Value};
use lumen_codegen::Signature;
use std::mem::offset_of;

pub(in super::super) fn word(b: &mut FunctionBuilder<'_>, base: Value, r: u32) -> Value {
    let delta = b.iconst(Type::I64, i64::from(r) * i64::from(abi::WORD_BYTES));
    b.binary(Bin::Iadd, base, delta)
}

pub(in super::super) fn tag(b: &mut FunctionBuilder<'_>, word: Value) -> Value {
    b.load(MemKind::I32, word, abi::TAG_OFFSET as i32)
}

pub(in super::super) fn require(b: &mut FunctionBuilder<'_>, word: Value, expected: u32, slow: Block) {
    let actual = tag(b, word);
    let code = b.iconst(Type::I32, i64::from(expected));
    let same = b.icmp(IntCC::Eq, actual, code);
    b.guard(same, slow);
}

pub(in super::super) fn present(b: &mut FunctionBuilder<'_>, word: Value, slow: Block) {
    let actual = tag(b, word);
    let hole = b.iconst(Type::I32, i64::from(abi::HOLE));
    let set = b.icmp(IntCC::Ne, actual, hole);
    b.guard(set, slow);
}

pub(in super::super) fn number(b: &mut FunctionBuilder<'_>, word: Value, slow: Block) -> Value {
    require(b, word, abi::NUM, slow);
    b.load(MemKind::F64, word, abi::BITS_OFFSET as i32)
}

pub(super) fn even(b: &mut FunctionBuilder<'_>, view: Value, even: bool, slow: Block) {
    let one = b.iconst(Type::I64, 1);
    let low = b.binary(Bin::Band, view, one);
    let zero = b.iconst(Type::I64, 0);
    let test = b.icmp(if even { IntCC::Eq } else { IntCC::Ne }, low, zero);
    b.guard(test, slow);
}

pub(in super::super) fn view(b: &mut FunctionBuilder<'_>, word: Value, slow: Block) -> Value {
    require(b, word, abi::REF, slow);
    let object = b.load(MemKind::I64, word, abi::BITS_OFFSET as i32);
    let view = b.load(MemKind::I64, object, abi::VIEW_OFFSET as i32);
    even(b, view, true, slow);
    view
}

/// The address of the word with the prototype of the object with fields that has this view.
pub(in super::super) fn prototype(b: &mut FunctionBuilder<'_>, stack: Value, view: Value) -> Value {
    let at = b.load(MemKind::I64, stack, offset_of!(abi::CallStack, prototype) as i32);
    b.binary(Bin::Iadd, view, at)
}

/// The address of the object that the word at `word` refers to.
pub(in super::super) fn object(b: &mut FunctionBuilder<'_>, word: Value, slow: Block) -> Value {
    require(b, word, abi::REF, slow);
    b.load(MemKind::I64, word, abi::BITS_OFFSET as i32)
}

/// The shape of the fields of an object and the address of slot 0. Either can be zero.
#[derive(Clone, Copy)]
pub(in super::super) struct Fields {
    pub shape: Value,
    pub slots: Value,
}

/// The fields that lie in the slot of `object`. The shape is zero when they lie elsewhere.
pub(super) fn own_fields(b: &mut FunctionBuilder<'_>, object: Value) -> Fields {
    let shape = b.load(MemKind::I64, object, abi::RECORD_SHAPE as i32);
    let offset = b.iconst(Type::I64, i64::from(abi::RECORD_FIELDS));
    Fields { shape, slots: b.binary(Bin::Iadd, object, offset) }
}

/// The field of `object` in the layout that [`first_layout`] gave. Goes to `other` where the object has another one.
pub(in super::super) fn field_in_layout(b: &mut FunctionBuilder<'_>, object: Value, (shape, offset): (Value, Value), other: Block) -> Value {
    let own = own_fields(b, object);
    let same = b.icmp(IntCC::Eq, own.shape, shape);
    b.guard(same, other);
    b.binary(Bin::Iadd, own.slots, offset)
}

/// Whether an object with this [`abi::RECORD_SHAPE`] has its fields in its slot. For a list that is negative.
pub(super) fn has_fields(b: &mut FunctionBuilder<'_>, shape: Value) -> Value {
    let zero = b.iconst(Type::I64, 0);
    b.icmp(IntCC::Sgt, shape, zero)
}

/// The fields of `object`, for reads. A table that has them in the slot of the object says so at a fixed
/// place there, and only for others the view is read, too.
pub(in super::super) fn fields(b: &mut FunctionBuilder<'_>, object: Value, slow: Block) -> Fields {
    let (apart, found) = (b.create_block(), b.create_block());
    let shape = b.append_block_param(found, Type::I64);
    let slots = b.append_block_param(found, Type::I64);
    let own = own_fields(b, object);
    let here = has_fields(b, own.shape);
    b.brif(here, found, &[own.shape, own.slots], apart, &[]);
    b.switch_to_block(apart);
    b.mark_cold();
    let view = b.load(MemKind::I64, object, abi::VIEW_OFFSET as i32);
    even(b, view, true, slow);
    let other = b.load(MemKind::I64, view, offset_of!(abi::Direct, shape) as i32);
    let at = b.load(MemKind::I64, view, offset_of!(abi::Direct, slots) as i32);
    b.jump(found, &[other, at]);
    b.switch_to_block(found);
    Fields { shape, slots }
}

/// What an object says about its fields: their shape, its prototype as [`abi::Direct::proto`] has it, and the address of
/// slot 0. Any can be zero.
#[derive(Clone, Copy)]
pub(in super::super) struct Told {
    pub view: Value,
    pub shape: Value,
    pub proto: Value,
    pub slots: Value,
}

impl Told {
    pub fn fields(self) -> Fields { Fields { shape: self.shape, slots: self.slots } }
}

/// What the object with this view says there.
pub(in super::super) fn told_by(b: &mut FunctionBuilder<'_>, view: Value) -> Told {
    let [shape, proto, slots] = [offset_of!(abi::Direct, shape), offset_of!(abi::Direct, proto), offset_of!(abi::Direct, slots)]
        .map(|at| b.load(MemKind::I64, view, at as i32));
    Told { view, shape, proto, slots }
}

/// What `object` says, which it does itself when its fields lie in its slot or when it is no more than elements, and
/// otherwise in its view.
pub(in super::super) fn told(b: &mut FunctionBuilder<'_>, object: Value, slow: Block) -> Told {
    let [apart, table, found] = std::array::from_fn(|_| b.create_block());
    let [shape, proto, slots] = std::array::from_fn(|_| b.append_block_param(found, Type::I64));
    let own = own_fields(b, object);
    let inherits = b.load(MemKind::I64, object, abi::RECORD_PROTO as i32);
    let view = b.load(MemKind::I64, object, abi::VIEW_OFFSET as i32);
    let here = has_fields(b, own.shape);
    b.brif(here, found, &[own.shape, inherits, own.slots], apart, &[]);
    b.switch_to_block(apart);
    let (zero, alone, lent) = (b.iconst(Type::I64, 0), b.iconst(Type::I64, 1), b.iconst(Type::I64, !abi::LIST_LENT as i64));
    let library = b.binary(Bin::Band, own.shape, lent);
    let elements = b.icmp(IntCC::Ne, own.shape, zero);
    b.brif(elements, found, &[library, alone, zero], table, &[]);
    b.switch_to_block(table);
    even(b, view, true, slow);
    let other = told_by(b, view);
    b.jump(found, &[other.shape, other.proto, other.slots]);
    b.switch_to_block(found);
    Told { view, shape, proto, slots }
}

/// The prototype of `object`, which has fields, as [`abi::Direct::proto`] has it.
pub(in super::super) fn inherits_from(b: &mut FunctionBuilder<'_>, object: Value) -> Value {
    let (apart, found) = (b.create_block(), b.create_block());
    let proto = b.append_block_param(found, Type::I64);
    let shape = b.load(MemKind::I64, object, abi::RECORD_SHAPE as i32);
    let own = b.load(MemKind::I64, object, abi::RECORD_PROTO as i32);
    let here = has_fields(b, shape);
    b.brif(here, found, &[own], apart, &[]);
    b.switch_to_block(apart);
    b.mark_cold();
    let view = b.load(MemKind::I64, object, abi::VIEW_OFFSET as i32);
    let other = b.load(MemKind::I64, view, offset_of!(abi::Direct, proto) as i32);
    b.jump(found, &[other]);
    b.switch_to_block(found);
    proto
}

/// Where the fields of an object are replaced.
#[derive(Clone, Copy)]
pub(in super::super) struct Open {
    /// The address of slot 0, and zero where the object takes no stores or the runtime has to see them.
    pub slots: Value,
    /// The view of an object with a table, else zero.
    table: Value,
}

/// How the fields of `object`, which has any or room for them, are replaced.
pub(in super::super) fn open(b: &mut FunctionBuilder<'_>, object: Value) -> Open {
    let (other, found) = (b.create_block(), b.create_block());
    let (slots, table) = (b.append_block_param(found, Type::I64), b.append_block_param(found, Type::I64));
    let room = b.load(MemKind::I32, object, abi::RECORD_ROOM as i32);
    let (none, zero) = (b.iconst(Type::I32, 0), b.iconst(Type::I64, 0));
    let offset = b.iconst(Type::I64, i64::from(abi::RECORD_FIELDS));
    let own = b.binary(Bin::Iadd, object, offset);
    let bare = b.icmp(IntCC::Ne, room, none);
    b.brif(bare, found, &[own, zero], other, &[]);
    b.switch_to_block(other);
    b.mark_cold();
    let view = b.load(MemKind::I64, object, abi::VIEW_OFFSET as i32);
    let writes = b.load(MemKind::I64, view, offset_of!(abi::Direct, writes) as i32);
    b.jump(found, &[writes, view]);
    b.switch_to_block(found);
    Open { slots, table }
}

impl Open {
    /// Go on where the object takes stores.
    pub fn check(self, b: &mut FunctionBuilder<'_>, slow: Block) {
        let zero = b.iconst(Type::I64, 0);
        let open = b.icmp(IntCC::Ne, self.slots, zero);
        b.guard(open, slow);
    }

    /// The same for a field that a record gave the place of (see [`abi::LOOKUP_PLACE`]) where the object has no
    /// `shape`: the record said that stores may go there, and nothing is kept for the functions of such an object.
    pub fn or_placed(self, b: &mut FunctionBuilder<'_>, shape: Value) -> Self {
        let (zero, one) = (b.iconst(Type::I64, 0), b.iconst(Type::I64, 1));
        let placed = b.icmp(IntCC::Eq, shape, zero);
        Self { slots: b.select(placed, one, self.slots), table: b.select(placed, zero, self.table) }
    }

    /// The object's own functions may be others now. One without a table has none that anything was kept for.
    pub fn forget_natives(self, b: &mut FunctionBuilder<'_>) {
        #[cfg(target_pointer_width = "64")]
        {
            let (forget, done) = (b.create_block(), b.create_block());
            let zero = b.iconst(Type::I64, 0);
            let has = b.icmp(IntCC::Ne, self.table, zero);
            b.brif(has, forget, &[], done, &[]);
            b.switch_to_block(forget);
            b.mark_cold();
            let none = b.iconst(Type::I32, 0);
            b.store(MemKind::I32, self.table, none, offset_of!(abi::Direct, own_native) as i32);
            b.jump(done, &[]);
            b.switch_to_block(done);
        }
        #[cfg(not(target_pointer_width = "64"))]
        let _ = (b, self.table);
    }
}

/// Go on where `object`, which has fields or room for them, takes new ones. One that is closed may ignore a store.
pub(in super::super) fn grows(b: &mut FunctionBuilder<'_>, object: Value, slow: Block) {
    let (other, done) = (b.create_block(), b.create_block());
    let room = b.load(MemKind::I32, object, abi::RECORD_ROOM as i32);
    let none = b.iconst(Type::I32, 0);
    let bare = b.icmp(IntCC::Ne, room, none);
    b.brif(bare, done, &[], other, &[]);
    b.switch_to_block(other);
    b.mark_cold();
    let view = b.load(MemKind::I64, object, abi::VIEW_OFFSET as i32);
    let grown = b.load(MemKind::I64, view, offset_of!(abi::Direct, grown) as i32);
    let zero = b.iconst(Type::I64, 0);
    let more = b.icmp(IntCC::Ne, grown, zero);
    b.guard(more, slow);
    b.jump(done, &[]);
    b.switch_to_block(done);
}

/// The address of the field in the slot that the record of `site` names for the shape of `fields`.
pub(in super::super) fn cached_field(
    b: &mut FunctionBuilder<'_>, ctx: Value, fields: Fields, site: u32, slow: Block,
) -> Value {
    let site = b.iconst(Type::I32, i64::from(site));
    field_at_site(b, ctx, fields, site, slow)
}

pub(super) fn field_at_site(b: &mut FunctionBuilder<'_>, ctx: Value, fields: Fields, site: Value, slow: Block) -> Value {
    let (_, record) = record_of(b, ctx, site, slow);
    let column = layout_of(b, fields.shape, record, true, slow);
    slot_at(b, fields.slots, column, slow)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in super::super) enum Probe {
    /// Inline all local layouts on hot paths.
    Inline,
    /// Share the cold layout search between sites.
    Shared,
    /// A miss repeats the general body, so try the shared slot first.
    Twin,
}

/// The address of the field that `key` names in the index of a shape. With `ahead` the first layout of the record of
/// `site` comes before that: its slot can be read in parallel with the object, which is worth it at the end of a chain
/// of loads. A record that has no layout yet gets the one that the index knows.
pub(super) fn index_field(
    b: &mut FunctionBuilder<'_>, ctx: Value, fields: Fields, site: u32, key: (usize, u32), ahead: bool, probe: Probe, miss: Block,
) -> Value {
    if !ahead || site == 0 {
        let slot = indexed_slot(b, fields.shape, key, miss);
        return b.scaled_addr(fields.slots, slot, i64::from(abi::WORD_BYTES));
    }
    let (learn, other, done) = (b.create_block(), b.create_block(), b.create_block());
    let found = b.append_block_param(done, Type::I64);
    let (stack, record) = method_entry(b, ctx, site, miss);
    let (shape_at, slot_at) = (offset_of!(abi::Method, shape) as i32, offset_of!(abi::Method, slot) as i32);
    let primary = b.load(MemKind::I64U32, record, slot_at);
    let cached = b.load(MemKind::I64, record, shape_at);
    let (one, limit) = (b.iconst(Type::I64, 1), b.iconst(Type::I64, abi::MAX_FIELDS as i64));
    let slot = b.binary(Bin::Isub, primary, one);
    let same = b.icmp(IntCC::Eq, fields.shape, cached);
    let inside = b.icmp(IntCC::Ult, slot, limit);
    // A record that knows a slot has a shape, and that shape is proof that the object has the slot.
    let hit = b.binary(Bin::Band, same, inside);
    b.brif(hit, done, &[slot], other, &[]);
    b.switch_to_block(other);
    let zero = b.iconst(Type::I64, 0);
    let empty = [b.icmp(IntCC::Eq, primary, zero), b.icmp(IntCC::Eq, cached, zero)];
    let empty = emit::all(b, &empty);
    let shared = (probe == Probe::Twin).then(|| b.create_block());
    let learned = b.append_block_param(learn, Type::I64);
    let slot = indexed_slot(b, fields.shape, key, shared.unwrap_or(miss));
    b.brif(empty, learn, &[slot], done, &[slot]);
    if let Some(shared) = shared {
        b.switch_to_block(shared);
        b.mark_cold();
        // A previous shared lookup can have completed the read without
        // teaching this site. Recover only a proved own slot. A prototype
        // result cannot establish an offset in the receiver.
        b.guard(empty, miss);
        let lookup = abi::ShapeSlots::lookup_key(key.1);
        let lookup = b.iconst(Type::I64, lookup as i64);
        let entry = super::found::probe_key(b, stack, fields.shape, lookup, miss);
        let kind = b.load(MemKind::I32, entry, offset_of!(abi::Lookup, kind) as i32);
        let own = b.iconst(Type::I32, i64::from(abi::LOOKUP_SLOT));
        let valid = b.icmp(IntCC::Eq, kind, own);
        b.guard(valid, miss);
        let slot = b.load(MemKind::I64, entry, (offset_of!(abi::Lookup, value) as u32 + abi::BITS_OFFSET) as i32);
        let valid = b.icmp(IntCC::Ult, slot, limit);
        b.guard(valid, miss);
        b.jump(learn, &[slot]);
    }
    b.switch_to_block(learn);
    b.mark_cold();
    let slot = learned;
    let next = b.binary(Bin::Iadd, slot, one);
    let next = b.convert(lumen_codegen::ConvOp::Wrap, Type::I32, next);
    b.store(MemKind::I64, record, fields.shape, shape_at);
    b.store(MemKind::I32, record, next, slot_at);
    b.jump(done, &[slot]);
    b.switch_to_block(done);
    b.scaled_addr(fields.slots, found, i64::from(abi::WORD_BYTES))
}

/// The first layout of the record of `site`: a shape and how far behind slot 0 the field of its objects lies. The shape
/// is one that no object has when the record knows none.
pub(in super::super) fn first_layout(b: &mut FunctionBuilder<'_>, ctx: Value, site: u32) -> (Value, Value) {
    let stack = b.load(MemKind::I64, ctx, 0);
    let first = b.load(MemKind::I64, stack, offset_of!(abi::CallStack, methods) as i32);
    let record = b.iconst(Type::I64, i64::from(site - 1) * std::mem::size_of::<abi::Method>() as i64);
    let record = b.binary(Bin::Iadd, first, record);
    let shape = b.load(MemKind::I64, record, offset_of!(abi::Method, shape) as i32);
    let slot = b.load(MemKind::I64U32, record, offset_of!(abi::Method, slot) as i32);
    let (zero, one, limit) = (b.iconst(Type::I64, 0), b.iconst(Type::I64, 1), b.iconst(Type::I64, abi::MAX_FIELDS as i64));
    let slot = b.binary(Bin::Isub, slot, one);
    let known = [b.icmp(IntCC::Ult, slot, limit), b.icmp(IntCC::Ne, shape, zero)];
    let known = emit::all(b, &known);
    let shape = b.select(known, shape, one);
    let offset = b.scaled_addr(zero, slot, i64::from(abi::WORD_BYTES));
    (shape, offset)
}

fn cached_signature() -> Signature {
    use Type::{I32, I64};
    Signature::new(vec![I64, I64, I64, I32], vec![I64])
}

/// A pure probe. No owner changes and no service can invalidate the returned address.
fn emit_cached(b: &mut FunctionBuilder<'_>) {
    let entry = b.create_entry_block();
    let &[ctx, shape, slots, site] = b.block_params(entry) else { unreachable!() };
    let miss = b.create_block();
    let at = field_at_site(b, ctx, Fields { shape, slots }, site, miss);
    b.ret(&[at]);
    b.switch_to_block(miss);
    let zero = b.iconst(Type::I64, 0);
    b.ret(&[zero]);
}

/// Keep the shape index inline. Only when it fails do we need the full
/// four-layout search, shared by every indexed field in the module.
pub(in super::super) fn known_field(
    b: &mut FunctionBuilder<'_>, build: &mut Build<'_>, refs: &mut Refs,
    ctx: Value, fields: Fields, site: u32, ahead: bool, probe: Probe, slow: Block,
) -> Result<Value, String> {
    let Some(key) = build.shape_key(site) else { return Ok(cached_field(b, ctx, fields, site, slow)) };
    let (more, done) = (b.create_block(), b.create_block());
    let word = b.append_block_param(done, Type::I64);
    let at = index_field(b, ctx, fields, site, key, ahead, probe, more);
    b.jump(done, &[at]);
    b.switch_to_block(more);
    b.mark_cold();
    // A polymorphic loop can miss the index on every iteration.
    if probe != Probe::Shared {
        let at = cached_field(b, ctx, fields, site, slow);
        b.jump(done, &[at]);
        b.switch_to_block(done);
        return Ok(word);
    }
    let id = super::super::helpers::CACHED_FIELD;
    let helper = build.reference(b, refs, id, cached_signature(), |build, sig| {
        let mut f = Function::new("cached_field", sig.clone());
        let mut body = FunctionBuilder::new(&mut f);
        emit_cached(&mut body);
        body.finish();
        build.module.define_local(id, &f, &[0], &[], 0, true)
    })?;
    let site = b.iconst(Type::I32, i64::from(site));
    let at = b.call_fn(helper, &[ctx, fields.shape, fields.slots, site])[0];
    let none = b.iconst(Type::I64, 0);
    let found = b.icmp(IntCC::Ne, at, none);
    b.brif(found, done, &[at], slow, &[]);
    b.switch_to_block(done);
    Ok(word)
}

/// The slot that the index of `shape` has for a field. The key is matched completely. The shape certifies the extent
/// of the current storage. The caller still checks presence and permission to write.
fn indexed_slot(b: &mut FunctionBuilder<'_>, shape: Value, (at, key): (usize, u32), slow: Block) -> Value {
    let zero = b.iconst(Type::I64, 0);
    let some = b.icmp(IntCC::Ne, shape, zero);
    b.guard(some, slow);
    even(b, shape, true, slow);
    let entry = b.load(MemKind::I32, shape, (at * std::mem::size_of::<u32>()) as i32);
    let mask = b.iconst(Type::I32, i64::from(!abi::ShapeSlots::SLOT as i32));
    let actual = b.binary(Bin::Band, entry, mask);
    let want = b.iconst(Type::I32, i64::from(key as i32));
    let hit = b.icmp(IntCC::Eq, actual, want);
    b.guard(hit, slow);
    let low = b.iconst(Type::I32, i64::from(abi::ShapeSlots::SLOT));
    let slot = b.binary(Bin::Band, entry, low);
    b.convert(lumen_codegen::ConvOp::Uext, Type::I64, slot)
}

/// The actual REF is live until this pure projection finishes. Cells
/// have an odd view. Other objects have a Direct prefix but cannot
/// publish this closure marker. Old runtimes return zero and miss.
pub(in super::super) fn closure(b: &mut FunctionBuilder<'_>, bits: Value, unit: u32, n: u16, slow: Block) -> Value {
    let view = b.load(MemKind::I64, bits, abi::VIEW_OFFSET as i32);
    even(b, view, true, slow);
    let actual = b.load(MemKind::I64, view, offset_of!(abi::Direct, length) as i32);
    let want = b.iconst(Type::I64, abi::closure_marker(unit, n) as i64);
    let hit = b.icmp(IntCC::Eq, actual, want);
    b.guard(hit, slow);
    b.load(MemKind::I64, view, offset_of!(abi::Direct, data) as i32)
}

/// Go on when the word at `at` is a function without a property under the name of a library method: one of the library,
/// or a closure that has none, or only those that the record of site `site` names.
pub(super) fn plain_function(b: &mut FunctionBuilder<'_>, ctx: Value, at: Value, site: u32, slow: Block) {
    let (other, closure, some, done) = (b.create_block(), b.create_block(), b.create_block(), b.create_block());
    let tag = b.load(MemKind::I32, at, abi::TAG_OFFSET as i32);
    let native = b.iconst(Type::I32, i64::from(abi::NATIVE));
    let native = b.icmp(IntCC::Eq, tag, native);
    b.brif(native, done, &[], other, &[]);
    b.switch_to_block(other);
    let reference = b.iconst(Type::I32, i64::from(abi::REF));
    let held = b.icmp(IntCC::Eq, tag, reference);
    b.brif(held, closure, &[], slow, &[]);
    b.switch_to_block(closure);
    let bits = b.load(MemKind::I64, at, abi::BITS_OFFSET as i32);
    let view = b.load(MemKind::I64, bits, abi::VIEW_OFFSET as i32);
    even(b, view, true, slow);
    // The low half of a marker says that it is one.
    let length = b.load(MemKind::I64, view, offset_of!(abi::Direct, length) as i32);
    let low = b.iconst(Type::I64, 0xffff);
    let low = b.binary(Bin::Band, length, low);
    let marker = b.iconst(Type::I64, (abi::closure_marker(0, 0) & 0xffff) as i64);
    let marked = b.icmp(IntCC::Eq, low, marker);
    b.guard(marked, slow);
    let place = b.iconst(Type::I64, i64::from(abi::CLOSURE_FIELDS));
    let fields = b.binary(Bin::Iadd, bits, place);
    let tag = b.load(MemKind::I32, fields, abi::TAG_OFFSET as i32);
    let nil = b.iconst(Type::I32, i64::from(abi::NIL));
    let none = b.icmp(IntCC::Eq, tag, nil);
    b.brif(none, done, &[], some, &[]);
    b.switch_to_block(some);
    let own = object(b, fields, slow);
    let Told { shape, proto, .. } = told(b, own, slow);
    let (_, record) = method_entry(b, ctx, site, slow);
    let (kept, kind) = (b.load(MemKind::I64, record, offset_of!(abi::Method, shape) as i32), b.load(MemKind::I64, record, offset_of!(abi::Method, proto) as i32));
    let (alone, functions) = (b.iconst(Type::I64, 1), b.iconst(Type::I64, abi::FUNCTION_PROTO as i64));
    let tests = [b.icmp(IntCC::Eq, shape, kept), b.icmp(IntCC::Eq, proto, alone), b.icmp(IntCC::Eq, kind, functions)];
    let same = emit::all(b, &tests);
    b.brif(same, done, &[], slow, &[]);
    b.switch_to_block(done);
}

/// The captures of the closure in the word at `at`, zero where it has none to read in place.
pub(super) fn environment(b: &mut FunctionBuilder<'_>, at: Value) -> Value {
    let (some, done) = (b.create_block(), b.create_block());
    let data = b.append_block_param(done, Type::I64);
    let tag = b.load(MemKind::I32, at, abi::TAG_OFFSET as i32);
    let reference = b.iconst(Type::I32, i64::from(abi::REF));
    let held = b.icmp(IntCC::Eq, tag, reference);
    let zero = b.iconst(Type::I64, 0);
    b.brif(held, some, &[], done, &[zero]);
    b.switch_to_block(some);
    let bits = b.load(MemKind::I64, at, abi::BITS_OFFSET as i32);
    let found = known_closure(b, bits);
    b.jump(done, &[found]);
    b.switch_to_block(done);
    data
}

/// The address of the word in the cell that the capture `index` in `data` is, zero where there is none.
pub(super) fn captured_cell(b: &mut FunctionBuilder<'_>, data: Value, index: u32) -> Value {
    let (some, cell, done) = (b.create_block(), b.create_block(), b.create_block());
    let found = b.append_block_param(done, Type::I64);
    let zero = b.iconst(Type::I64, 0);
    let any = b.icmp(IntCC::Ne, data, zero);
    b.brif(any, some, &[], done, &[zero]);
    b.switch_to_block(some);
    let at = word(b, data, index);
    let tag = b.load(MemKind::I32, at, abi::TAG_OFFSET as i32);
    let reference = b.iconst(Type::I32, i64::from(abi::REF));
    let held = b.icmp(IntCC::Eq, tag, reference);
    b.brif(held, cell, &[], done, &[zero]);
    b.switch_to_block(cell);
    let object = b.load(MemKind::I64, at, abi::BITS_OFFSET as i32);
    let view = b.load(MemKind::I64, object, abi::VIEW_OFFSET as i32);
    let one = b.iconst(Type::I64, 1);
    let odd = b.binary(Bin::Band, view, one);
    let address = b.binary(Bin::Isub, view, one);
    let odd = b.convert(lumen_codegen::ConvOp::Wrap, Type::I32, odd);
    let address = b.select(odd, address, zero);
    b.jump(done, &[address]);
    b.switch_to_block(done);
    found
}

/// The captures of a closure whose function is known.
pub(super) fn known_closure(b: &mut FunctionBuilder<'_>, bits: Value) -> Value {
    let view = b.load(MemKind::I64, bits, abi::VIEW_OFFSET as i32);
    b.load(MemKind::I64, view, offset_of!(abi::Direct, data) as i32)
}

pub(super) fn cache_entry<T>(
    b: &mut FunctionBuilder<'_>, ctx: Value, index: u32, count: usize, first: usize, slow: Block,
) -> (Value, Value) {
    let at = b.iconst(Type::I64, i64::from(index));
    cache_at::<T>(b, ctx, at, count, first, slow)
}

fn cache_at<T>(
    b: &mut FunctionBuilder<'_>, ctx: Value, at: Value, count: usize, first: usize, slow: Block,
) -> (Value, Value) {
    let stack = b.load(MemKind::I64, ctx, 0);
    let count = b.load(MemKind::I64, stack, count as i32);
    let kept = b.icmp(IntCC::Ult, at, count);
    b.guard(kept, slow);
    let first = b.load(MemKind::I64, stack, first as i32);
    let width = b.iconst(Type::I64, std::mem::size_of::<T>() as i64);
    let offset = b.binary(Bin::Imul, at, width);
    (stack, b.binary(Bin::Iadd, first, offset))
}

pub(super) fn method_entry(b: &mut FunctionBuilder<'_>, ctx: Value, site: u32, slow: Block) -> (Value, Value) {
    // Site zero means uncached. All others have a record as long as the program is open.
    let kept = b.iconst(Type::I32, i64::from(site != 0));
    b.guard(kept, slow);
    let stack = b.load(MemKind::I64, ctx, 0);
    let first = b.load(MemKind::I64, stack, offset_of!(abi::CallStack, methods) as i32);
    let offset = b.iconst(Type::I64, i64::from(site.saturating_sub(1)) * std::mem::size_of::<abi::Method>() as i64);
    (stack, b.binary(Bin::Iadd, first, offset))
}

/// The stack header and the record of the site whose one-based number is the I32 `site`.
pub(super) fn record_of(b: &mut FunctionBuilder<'_>, ctx: Value, site: Value, slow: Block) -> (Value, Value) {
    let one = b.iconst(Type::I32, 1);
    let index = b.binary(Bin::Isub, site, one);
    let index = b.convert(lumen_codegen::ConvOp::Uext, Type::I64, index);
    cache_at::<abi::Method>(b, ctx, index, offset_of!(abi::CallStack, method_count), offset_of!(abi::CallStack, methods), slow)
}

/// The [`abi::Method`] record of site `site` when it holds for the table that says `on`:
/// it has the shape and prototype the record names, no table the lookup read changed
/// since, and the I32 at `kind` in the record is not zero. Otherwise control goes to `slow`.
/// With `called` it is one of GetCalled, which may also have found an own native on this exact, unchanged receiver.
pub(in super::super) fn method_record(
    b: &mut FunctionBuilder<'_>, ctx: Value, on: Told, site: u32, kind: usize, called: bool, slow: Block,
) -> Value {
    let (stack, record) = method_entry(b, ctx, site, slow);
    if called {
        let [done, other] = std::array::from_fn(|_| b.create_block());
        let now = shared_method(b, (stack, record), on, (done, other), slow);
        b.switch_to_block(other);
        own_method(b, record, on.view, now, done, slow);
        b.switch_to_block(done);
        return record;
    }
    let field = |f: usize| f as i32;
    let kept = (
        b.load(MemKind::I64, record, field(offset_of!(abi::Method, shape))),
        b.load(MemKind::I64, record, field(offset_of!(abi::Method, proto))),
        b.load(MemKind::I32, record, field(offset_of!(abi::Method, changes))),
    );
    let now = changes(b, stack);
    ordinary_method(b, record, (on.shape, on.proto, now), kept, kind, slow);
    record
}

/// The count of changes to the tables that kept lookups read.
fn changes(b: &mut FunctionBuilder<'_>, stack: Value) -> Value {
    let counter = b.load(MemKind::I64, stack, offset_of!(abi::CallStack, changes) as i32);
    b.load(MemKind::I32, counter, 0)
}

/// Go to `done` when the record of a GetCalled site has a function that all objects of the shape and prototype of `on`
/// find, to `slow` when that cannot be known of any, and else to `other`. Gives the current [`changes`].
fn shared_method(
    b: &mut FunctionBuilder<'_>, (stack, record): (Value, Value), on: Told, (done, other): (Block, Block), slow: Block,
) -> Value {
    let field = |f: usize| f as i32;
    // Neither a slot nor a token of an own native.
    const { assert!(offset_of!(abi::Method, spare) == offset_of!(abi::Method, slot) + 4) };
    let own = b.load(MemKind::I64, record, field(offset_of!(abi::Method, slot)));
    let shape = b.load(MemKind::I64, record, field(offset_of!(abi::Method, shape)));
    let proto = b.load(MemKind::I64, record, field(offset_of!(abi::Method, proto)));
    let then = b.load(MemKind::I32, record, field(offset_of!(abi::Method, changes)));
    let now = changes(b, stack);
    let moved = b.binary(Bin::Bxor, now, then);
    let moved = b.convert(ConvOp::Uext, Type::I64, moved);
    let shape = b.binary(Bin::Bxor, shape, on.shape);
    let proto = b.binary(Bin::Bxor, proto, on.proto);
    let differs = [own, shape, proto].into_iter().fold(moved, |all, one| b.binary(Bin::Bor, all, one));
    let zero = b.iconst(Type::I64, 0);
    let same = b.icmp(IntCC::Eq, differs, zero);
    let found = b.create_block();
    b.brif(same, found, &[], other, &[]);
    b.switch_to_block(found);
    let passes = b.load(MemKind::I64U32, record, field(offset_of!(abi::Method, passes)));
    let tests = [b.icmp(IntCC::Ne, on.proto, zero), b.icmp(IntCC::Ne, passes, zero)];
    let kept = emit::all(b, &tests);
    b.brif(kept, done, &[], slow, &[]);
    now
}

/// Go to `done` when the record of a GetCalled site has the own native of the receiver with this `view`, else to `slow`.
#[cfg(target_pointer_width = "64")]
fn own_method(b: &mut FunctionBuilder<'_>, record: Value, view: Value, now: Value, done: Block, slow: Block) {
    let field = |f: usize| f as i32;
    // Old runtimes always write zero to spare. Only read the formerly unused
    // bytes of Direct when the runtime explicitly supplied a nonzero token.
    let expected = b.load(MemKind::I32, record, field(offset_of!(abi::Method, spare)));
    let none = b.iconst(Type::I32, 0);
    let tagged = b.icmp(IntCC::Ne, expected, none);
    let [own, untagged, special] = std::array::from_fn(|_| b.create_block());
    b.brif(tagged, own, &[], untagged, &[]);
    b.switch_to_block(own);
    let actual = b.load(MemKind::I32, view, field(offset_of!(abi::Direct, own_native)));
    let same = b.icmp(IntCC::Eq, actual, expected);
    b.brif(same, done, &[], slow, &[]);
    b.switch_to_block(untagged);
    // Only a new runtime advertises the receiver version. Never
    // read the old layout's padding without a matching marker.
    let proto = b.load(MemKind::I64, record, field(offset_of!(abi::Method, proto)));
    let marker = b.iconst(Type::I64, abi::VERSIONED_PROTO as i64);
    let by_version = b.icmp(IntCC::Eq, proto, marker);
    b.brif(by_version, special, &[], slow, &[]);
    b.switch_to_block(special);
    let version = b.load(MemKind::I64U32, view, field(offset_of!(abi::Direct, own_native)));
    let shape = b.load(MemKind::I64, record, field(offset_of!(abi::Method, shape)));
    let then = b.load(MemKind::I32, record, field(offset_of!(abi::Method, changes)));
    let zero = b.iconst(Type::I64, 0);
    let tests = [b.icmp(IntCC::Ne, version, zero), b.icmp(IntCC::Eq, version, shape), b.icmp(IntCC::Eq, now, then)];
    let valid = emit::all(b, &tests);
    b.brif(valid, done, &[], slow, &[]);
}

#[cfg(not(target_pointer_width = "64"))]
fn own_method(b: &mut FunctionBuilder<'_>, _record: Value, _view: Value, _now: Value, _done: Block, slow: Block) {
    b.jump(slow, &[]);
}

fn ordinary_method(
    b: &mut FunctionBuilder<'_>, record: Value, (shape, proto, now): (Value, Value, Value),
    (kept_shape, kept_proto, then): (Value, Value, Value), kind: usize, slow: Block,
) {
    let marked = b.load(MemKind::I32, record, kind as i32);
    let (zero, none) = (b.iconst(Type::I64, 0), b.iconst(Type::I32, 0));
    let tests = [
        b.icmp(IntCC::Eq, shape, kept_shape),
        b.icmp(IntCC::Eq, proto, kept_proto),
        b.icmp(IntCC::Ne, proto, zero),
        b.icmp(IntCC::Eq, now, then),
        b.icmp(IntCC::Ne, marked, none),
    ];
    let hit = emit::all(b, &tests);
    b.guard(hit, slow);
}

/// Only an inherited method is shared by all fresh instances with this
/// layout. In particular a slot number or an own native token is no proof.
pub(super) fn inherited(
    b: &mut FunctionBuilder<'_>, record: Value, layout: (Value, Value, Value), slow: Block,
) -> Value {
    let at = |f: usize| f as i32;
    let slot = b.load(MemKind::I32, record, at(offset_of!(abi::Method, slot)));
    let own = b.load(MemKind::I32, record, at(offset_of!(abi::Method, spare)));
    let either = b.binary(Bin::Bor, slot, own);
    let zero = b.iconst(Type::I32, 0);
    let shared = b.icmp(IntCC::Eq, either, zero);
    b.guard(shared, slow);
    let kept = (
        b.load(MemKind::I64, record, at(offset_of!(abi::Method, shape))),
        b.load(MemKind::I64, record, at(offset_of!(abi::Method, proto))),
        b.load(MemKind::I32, record, at(offset_of!(abi::Method, changes))),
    );
    ordinary_method(b, record, layout, kept, offset_of!(abi::Method, passes), slow);
    let offset = b.iconst(Type::I64, offset_of!(abi::Method, function) as i64);
    b.binary(Bin::Iadd, record, offset)
}

pub(super) fn is_packed(b: &mut FunctionBuilder<'_>, view: Value) -> Value {
    let marker = b.load(MemKind::I64, view, offset_of!(abi::Direct, length) as i32);
    let packed = b.iconst(Type::I64, abi::PACKED_VIEW as i64);
    b.icmp(IntCC::Eq, marker, packed)
}

pub(in super::super) fn check_packed(b: &mut FunctionBuilder<'_>, view: Value, slow: Block) {
    let valid = is_packed(b, view);
    b.guard(valid, slow);
}

/// A length by name can be shadowed even on a packed view.
pub(in super::super) fn check_length(b: &mut FunctionBuilder<'_>, ctx: Value, view: Value, site: u32, slow: Block) {
    let at = offset_of!(abi::Method, slot);
    let on = told_by(b, view);
    let record = method_record(b, ctx, on, site, at, false, slow);
    let slot = b.load(MemKind::I32, record, at as i32);
    let length = b.iconst(Type::I32, i64::from(abi::LENGTH_SLOT));
    let hit = b.icmp(IntCC::Eq, slot, length);
    b.guard(hit, slow);
}

/// A GetCalled site contains either a current method record or an own
/// field location. Never reuse the previous closure as the field value.
pub(super) fn called_word(
    b: &mut FunctionBuilder<'_>, ctx: Value, on: Told, site: u32, slow: Block,
) -> Value {
    let (stack, record) = method_entry(b, ctx, site, slow);
    let [own, other, unslotted, kept, done] = std::array::from_fn(|_| b.create_block());
    let result = b.append_block_param(done, Type::I64);
    let now = shared_method(b, (stack, record), on, (kept, other), slow);
    b.switch_to_block(other);
    let position = b.load(MemKind::I64U32, record, offset_of!(abi::Method, slot) as i32);
    let zero = b.iconst(Type::I64, 0);
    let in_slot = b.icmp(IntCC::Ne, position, zero);
    b.brif(in_slot, own, &[], unslotted, &[]);
    b.switch_to_block(own);
    let (_, hit) = primary_of(b, on.shape, record);
    b.guard(hit, slow);
    let word = slot_at(b, on.slots, position, slow);
    b.jump(done, &[word]);
    b.switch_to_block(unslotted);
    own_method(b, record, on.view, now, kept, slow);
    b.switch_to_block(kept);
    let offset = b.iconst(Type::I64, offset_of!(abi::Method, function) as i64);
    let word = b.binary(Bin::Iadd, record, offset);
    b.jump(done, &[word]);
    b.switch_to_block(done);
    result
}

/// Whether there is a shape, and whether it is the first of the record.
fn primary_of(b: &mut FunctionBuilder<'_>, shape: Value, record: Value) -> (Value, Value) {
    let cached = b.load(MemKind::I64, record, offset_of!(abi::Method, shape) as i32);
    let zero = b.iconst(Type::I64, 0);
    let same = b.icmp(IntCC::Eq, shape, cached);
    let some = b.icmp(IntCC::Ne, shape, zero);
    let hit = b.binary(Bin::Band, same, some);
    (some, hit)
}

/// The one-based slot that the record of `site` has for the shape `shape`, or [`abi::LENGTH_SLOT`].
pub(in super::super) fn field_cache(
    b: &mut FunctionBuilder<'_>, ctx: Value, shape: Value, site: u32, slow: Block,
) -> Value {
    let (_, record) = method_entry(b, ctx, site, slow);
    layout_of(b, shape, record, true, slow)
}

fn layout_of(b: &mut FunctionBuilder<'_>, shape: Value, record: Value, extended: bool, slow: Block) -> Value {
    let (some, hit) = primary_of(b, shape, record);
    let primary = b.load(MemKind::I64U32, record, offset_of!(abi::Method, slot) as i32);
    let (other, selected) = (b.create_block(), b.create_block());
    let index = b.append_block_param(selected, Type::I64);
    b.brif(hit, selected, &[primary], other, &[]);
    b.switch_to_block(other);
    let alternate = b.load(MemKind::I64, record, offset_of!(abi::Method, proto) as i32);
    let encoded = b.load(MemKind::I64U32, record, offset_of!(abi::Method, passes) as i32);
    let one = b.iconst(Type::I64, 1);
    let present = b.icmp(IntCC::Ugt, encoded, one);
    let second = b.icmp(IntCC::Eq, shape, alternate);
    let matches = b.binary(Bin::Band, second, some);
    let usable = b.binary(Bin::Band, matches, present);
    let slot = b.binary(Bin::Isub, encoded, one);
    if !extended {
        b.guard(usable, slow);
        b.jump(selected, &[slot]);
        b.switch_to_block(selected);
        return index;
    }
    let more = b.create_block();
    b.brif(usable, selected, &[slot], more, &[]);
    b.switch_to_block(more);
    // Cold or two-layout records never interpret a method as an offset.
    let marker = b.load(MemKind::I32, record, offset_of!(abi::Method, changes) as i32);
    let extra = b.iconst(Type::I32, i64::from(abi::MULTI_SLOT as i32));
    let extended = b.icmp(IntCC::Eq, marker, extra);
    let valid = emit::all(b, &[extended, present, some]);
    b.guard(valid, slow);
    let mut additional = |at: usize| {
        let id = b.load(MemKind::I64, record, (at + abi::BITS_OFFSET as usize) as i32);
        let same = b.icmp(IntCC::Eq, shape, id);
        let column = b.load(MemKind::I64U32, record, (at + abi::AUX_OFFSET as usize) as i32);
        (same, column)
    };
    let (third, a) = additional(offset_of!(abi::Method, function));
    let (fourth, d) = additional(offset_of!(abi::Method, owner));
    let another = b.binary(Bin::Bor, third, fourth);
    b.guard(another, slow);
    let slot = b.select(third, a, d);
    b.jump(selected, &[slot]);
    b.switch_to_block(selected);
    index
}

/// Positive own property under an actual constant text key. The bucket
/// is only a prediction. Check tag, auxiliary bits and payload, including
/// the symbol bit, before trusting either of the two shape records.
pub(in super::super) fn named_index(
    b: &mut FunctionBuilder<'_>, ctx: Value, on: Fields, key: Value, base: u32, slow: Block,
) -> Value {
    let aux = b.load(MemKind::I64U32, key, abi::AUX_OFFSET as i32);
    let shift = b.iconst(Type::I64, i64::from(abi::TEXT_NAME_SHIFT));
    let name = b.binary(Bin::Ushr, aux, shift);
    let mask = b.iconst(Type::I64, i64::from(abi::INDEX_SLOTS - 1));
    let bucket = b.binary(Bin::Band, name, mask);
    let start = b.iconst(Type::I64, i64::from(base.wrapping_sub(1)));
    let which = b.binary(Bin::Iadd, start, bucket);
    let (_, record) = cache_at::<abi::Method>(b, ctx, which, offset_of!(abi::CallStack, method_count), offset_of!(abi::CallStack, methods), slow);
    for offset in [0, abi::BITS_OFFSET] {
        let live = b.load(MemKind::I64, key, offset as i32);
        let held = b.load(MemKind::I64, record, (offset_of!(abi::Method, function) + offset as usize) as i32);
        let same = b.icmp(IntCC::Eq, live, held);
        b.guard(same, slow);
    }
    let column = layout_of(b, on.shape, record, false, slow);
    slot_at(b, on.slots, column, slow)
}

/// The address of the one-based `slot` where `slots` is that of the first, or zero.
pub(super) fn slot_at(b: &mut FunctionBuilder<'_>, slots: Value, slot: Value, slow: Block) -> Value {
    let (zero, one) = (b.iconst(Type::I64, 0), b.iconst(Type::I64, 1));
    let open = b.icmp(IntCC::Ne, slots, zero);
    // Reject both zero (no field) and LENGTH_SLOT before addressing a word.
    let index = b.binary(Bin::Isub, slot, one);
    let limit = b.iconst(Type::I64, abi::MAX_FIELDS as i64);
    let inside = b.icmp(IntCC::Ult, index, limit);
    let valid = b.binary(Bin::Band, open, inside);
    b.guard(valid, slow);
    b.scaled_addr(slots, index, i64::from(abi::WORD_BYTES))
}

/// A direct table view rules out a prototype, but a hook can also
/// live on the table itself. Like t_unhooked, check the operation's
/// rules and only the relevant hook. A present item has no priority
/// over such a hook. The element view is still valid for iteration.
pub(in super::super) fn own_index_hook(library: &ir::Library, rules: Rules, writes: bool) -> bool {
    let hook = if writes { abi::Hook::SetIndex } else { abi::Hook::GetIndex };
    rules.has(Rules::PROTOTYPE_FIELD) && library.hooks.iter().any(|(role, _)| *role == hook)
}

/// The address of the first of some elements, and how many there are.
#[derive(Clone, Copy)]
pub(in super::super) struct Items {
    pub data: Value,
    pub count: Value,
}

impl Items {
    /// The address of the element at `at`, which goes to `slow` where there is none.
    pub fn at(self, b: &mut FunctionBuilder<'_>, at: Value, slow: Block) -> Value {
        b.guard_in_bounds(at, self.count, slow);
        b.scaled_addr(self.data, at, i64::from(abi::WORD_BYTES))
    }
}

/// What a list or tuple that is no more than its elements says of them (see [`abi::LIST_ITEMS`]).
pub(in super::super) fn own_items(b: &mut FunctionBuilder<'_>, object: Value) -> Items {
    let at = abi::LIST_ITEMS as i32;
    Items { data: b.load(MemKind::I64, object, at), count: length_of(b, object) }
}

fn length_of(b: &mut FunctionBuilder<'_>, object: Value) -> Value {
    super::super::regions::load_length(b, MemKind::I64, object, abi::LIST_ITEMS as i32 + abi::LIST_LENGTH_OFFSET)
}

/// Go on where `object` is such a list or tuple.
pub(in super::super) fn listed(b: &mut FunctionBuilder<'_>, object: Value, other: Block) {
    let shape = b.load(MemKind::I64, object, abi::RECORD_SHAPE as i32);
    let zero = b.iconst(Type::I64, 0);
    let elements = b.icmp(IntCC::Slt, shape, zero);
    b.guard(elements, other);
}

/// Whether an object with this [`abi::RECORD_SHAPE`] is such a list, also one that takes no stores.
pub(in super::super) fn is_list(b: &mut FunctionBuilder<'_>, shape: Value) -> Value {
    const FROZEN: u64 = abi::library_shape(abi::LIST, true, false) ^ abi::library_shape(abi::LIST, true, true);
    let (mask, list) = (b.iconst(Type::I64, !(abi::LIST_LENT | FROZEN) as i64), b.iconst(Type::I64, abi::PLAIN_LIST as i64));
    let shape = b.binary(Bin::Band, shape, mask);
    b.icmp(IntCC::Eq, shape, list)
}

/// Go on where `object` is such a list and takes stores. Answers with the address that [`abi::LIST_LENGTH_OFFSET`] and
/// [`abi::LIST_CAPACITY_OFFSET`] are from.
pub(in super::super) fn open_list(b: &mut FunctionBuilder<'_>, object: Value, other: Block) -> Value {
    let shape = b.load(MemKind::I64, object, abi::RECORD_SHAPE as i32);
    let plain = b.iconst(Type::I64, abi::PLAIN_LIST as i64);
    let open = b.icmp(IntCC::Eq, shape, plain);
    b.guard(open, other);
    let offset = b.iconst(Type::I64, i64::from(abi::LIST_ITEMS));
    b.binary(Bin::Iadd, object, offset)
}

/// How many elements the open list that has them at `storage` has room for.
pub(in super::super) fn list_room(b: &mut FunctionBuilder<'_>, storage: Value) -> Value {
    let room = b.load(MemKind::I64, storage, abi::LIST_CAPACITY_OFFSET);
    let count = b.iconst(Type::I64, !abi::LIST_IN_SLOT as i64);
    b.binary(Bin::Band, room, count)
}

/// The elements that an object with this view shows.
pub(in super::super) fn shown_items(b: &mut FunctionBuilder<'_>, view: Value, writes: bool) -> Items {
    let field = if writes { offset_of!(abi::Direct, writable) } else { offset_of!(abi::Direct, readable) };
    Items { data: b.load(MemKind::I64, view, offset_of!(abi::Direct, data) as i32), count: b.load(MemKind::I64U32, view, field as i32) }
}

/// The view of `object`, which is no closure's cell.
pub(in super::super) fn even_view(b: &mut FunctionBuilder<'_>, object: Value, slow: Block) -> Value {
    let view = b.load(MemKind::I64, object, abi::VIEW_OFFSET as i32);
    even(b, view, true, slow);
    view
}

/// The elements of `object` that can be read, or replaced when it `writes`. With `lists` these are mostly those of lists,
/// and otherwise those of maps that keep their first positions as a list does.
pub(in super::super) fn items(b: &mut FunctionBuilder<'_>, object: Value, writes: bool, lists: bool, slow: Block) -> Items {
    let [other, found] = std::array::from_fn(|_| b.create_block());
    let [data, count] = std::array::from_fn(|_| b.append_block_param(found, Type::I64));
    if writes { open_list(b, object, other); } else { listed(b, object, other); }
    if !lists { b.mark_cold(); }
    let own = own_items(b, object);
    b.jump(found, &[own.data, own.count]);
    b.switch_to_block(other);
    // Without this the optimizer makes one load of the two, from an address that it has to wait for.
    if lists { b.mark_cold(); }
    let view = even_view(b, object, slow);
    let shown = shown_items(b, view, writes);
    b.jump(found, &[shown.data, shown.count]);
    b.switch_to_block(found);
    Items { data, count }
}

pub(in super::super) fn nil(b: &mut FunctionBuilder<'_>, tag: Value, empty: bool) -> Value {
    let limit = b.iconst(Type::I32, i64::from(if empty { abi::NULL } else { abi::NIL }));
    b.icmp(IntCC::Ule, tag, limit)
}

pub(in super::super) fn truth(
    b: &mut FunctionBuilder<'_>, word: Value, tag: Value, library: &ir::Library, rules: Rules, out: Block, slow: Block,
) {
    let aux = b.load(MemKind::I32, word, abi::AUX_OFFSET as i32);
    let bits = b.load(MemKind::I64, word, abi::BITS_OFFSET as i32);
    truth_of(b, (tag, aux, bits), library, rules, out, slow);
}

/// [`truth`] of a word that is in registers.
pub(super) fn truth_of(
    b: &mut FunctionBuilder<'_>, (tag, aux, bits): (Value, Value, Value), library: &ir::Library, rules: Rules, out: Block, slow: Block,
) {
    let quick = b.create_block();
    let last = b.iconst(Type::I32, i64::from(abi::INT32));
    let scalar = b.icmp(IntCC::Ule, tag, last);
    let objects = words::plain_table_truth(library, rules);
    let other = if objects { b.create_block() } else { slow };
    let strings = b.create_block();
    b.brif(scalar, quick, &[], strings, &[]);
    b.switch_to_block(strings);
    let (text, truth) = words::text_truth(b, tag, aux, bits, rules);
    b.brif(text, out, &[truth], other, &[]);
    if objects {
        b.switch_to_block(other);
        // Only a table or typed view can have a nonempty shape.
        let reference = b.iconst(Type::I32, i64::from(abi::REF));
        let object = b.icmp(IntCC::Eq, tag, reference);
        b.guard(object, slow);
        let own = b.load(MemKind::I64, bits, abi::RECORD_SHAPE as i32);
        let shaped = emit::int_truth(b, own);
        let apart = b.create_block();
        b.brif(shaped, out, &[shaped], apart, &[]);
        b.switch_to_block(apart);
        let view = even_view(b, bits, slow);
        let shape = b.load(MemKind::I64, view, offset_of!(abi::Direct, shape) as i32);
        let present = emit::int_truth(b, shape);
        b.brif(present, out, &[present], slow, &[]);
    }
    b.switch_to_block(quick);
    let v = words::scalar_truth(b, tag, bits, rules);
    b.jump(out, &[v]);
}

pub(in super::super) fn constant_at(b: &mut FunctionBuilder<'_>, ctx: Value, index: u32) -> Value {
    let stack = b.load(MemKind::I64, ctx, 0);
    let constants = b.load(MemKind::I64, stack, offset_of!(abi::CallStack, constants) as i32);
    word(b, constants, index)
}

pub(in super::super) fn text_is(
    b: &mut FunctionBuilder<'_>, ctx: Value, input: Value, constant: u32, inline: Option<abi::Word>, slow: Block,
) -> Value {
    let parts = |b: &mut FunctionBuilder<'_>, p| (tag(b, p), b.load(MemKind::I64, p, abi::BITS_OFFSET as i32));
    let left = parts(b, input);
    let right = if let Some(word) = inline {
        (b.iconst(Type::I32, i64::from(word.tag)), b.iconst(Type::I64, word.bits as i64))
    } else {
        let literal = constant_at(b, ctx, constant);
        parts(b, literal)
    };
    words::text_equal(b, left, right, slow)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_codegen::interp::{run, BufferEnv, Env};

    #[test]
    fn a_private_instance_can_only_borrow_an_unchanged_inherited_method() {
        let mut f = Function::new("inherited", Signature::new(vec![Type::I64], vec![Type::I64]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let record = b.block_params(entry)[0];
        let slow = b.create_block();
        let layout = (b.iconst(Type::I64, 32), b.iconst(Type::I64, 64), b.iconst(Type::I32, 7));
        let word = inherited(&mut b, record, layout, slow);
        b.ret(&[word]);
        b.switch_to_block(slow);
        let none = b.iconst(Type::I64, 0);
        b.ret(&[none]);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let mut env = BufferEnv { mem: vec![0; std::mem::size_of::<abi::Method>()] };
        let fields = [
            (offset_of!(abi::Method, shape), 8, 32), (offset_of!(abi::Method, proto), 8, 64),
            (offset_of!(abi::Method, changes), 4, 7), (offset_of!(abi::Method, passes), 4, 1),
            (offset_of!(abi::Method, slot), 4, 0), (offset_of!(abi::Method, spare), 4, 0),
        ];
        for (at, size, value) in fields { env.store(at as u64, size, value); }
        assert_eq!(run(&f, &mut env, &[0]).unwrap(), [offset_of!(abi::Method, function) as u64]);
        for (at, size, value) in fields {
            env.store(at as u64, size, value ^ 1);
            assert_eq!(run(&f, &mut env, &[0]).unwrap(), [0]);
            env.store(at as u64, size, value);
        }
    }

    /// The answer for the object at 32 whose view is at 128.
    fn asked(ask: impl FnOnce(&mut FunctionBuilder<'_>, Value, Block) -> Value) -> impl Fn(&[(usize, usize, u64)]) -> u64 {
        let mut f = Function::new("asked", Signature::new(vec![Type::I64], vec![Type::I64]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let object = b.block_params(entry)[0];
        let slow = b.create_block();
        let answer = ask(&mut b, object, slow);
        b.ret(&[answer]);
        b.switch_to_block(slow);
        let miss = b.iconst(Type::I64, -1);
        b.ret(&[miss]);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        move |words| {
            let mut env = BufferEnv { mem: vec![0; 128 + size_of::<abi::Direct>()] };
            env.store(32 + u64::from(abi::VIEW_OFFSET), 8, 128);
            for &(at, size, value) in words { env.store(at as u64, size as u32, value); }
            run(&f, &mut env, &[32]).unwrap()[0]
        }
    }

    const SHAPE: usize = 32 + abi::RECORD_SHAPE as usize;
    const ITEMS: usize = 32 + abi::LIST_ITEMS as usize;
    const LENGTH: usize = ITEMS + abi::LIST_LENGTH_OFFSET as usize;

    #[test]
    fn elements_come_from_a_list_itself_or_from_what_a_view_shows() {
        let [frozen, tuple] = [(abi::LIST, true), (abi::TUPLE, false)].map(|(kind, frozen)| abi::library_shape(kind, true, frozen));
        for lists in [false, true] {
            for writes in [false, true] {
                let element = asked(|b, object, slow| { let at = b.iconst(Type::I64, 2); items(b, object, writes, lists, slow).at(b, at, slow) });
                for (shape, open) in [(abi::PLAIN_LIST, true), (frozen, false), (tuple, false), (abi::PLAIN_LIST | abi::LIST_LENT, false)] {
                    let expected = if open || !writes { 1032 } else { u64::MAX };
                    assert_eq!(element(&[(SHAPE, 8, shape), (ITEMS, 8, 1000), (LENGTH, 8, 3)]), expected, "{shape:x} {writes}");
                    assert_eq!(element(&[(SHAPE, 8, shape), (ITEMS, 8, 1000), (LENGTH, 8, 2)]), u64::MAX);
                }
                let shown = |readable, writable| element(&[
                    (128 + offset_of!(abi::Direct, data), 8, 2000), (128 + offset_of!(abi::Direct, readable), 4, readable),
                    (128 + offset_of!(abi::Direct, writable), 4, writable),
                ]);
                assert_eq!([shown(3, 3), shown(3, 0), shown(2, 2)], [2032, if writes { u64::MAX } else { 2032 }, u64::MAX]);
                assert_eq!(element(&[(32 + abi::VIEW_OFFSET as usize, 8, 129)]), u64::MAX);
            }
        }
    }

    #[test]
    fn a_list_is_no_object_with_fields_of_its_own() {
        let tuple = abi::library_shape(abi::TUPLE, true, false);
        let shape = asked(|b, object, slow| told(b, object, slow).shape);
        let proto = asked(|b, object, slow| told(b, object, slow).proto);
        let view = [(128 + offset_of!(abi::Direct, shape), 8, 96), (128 + offset_of!(abi::Direct, proto), 8, 64)];
        for own in [abi::PLAIN_LIST, abi::PLAIN_LIST | abi::LIST_LENT, tuple] {
            let mut words = view.to_vec();
            words.extend([(SHAPE, 8, own), (ITEMS, 8, 1000)]);
            assert_eq!((shape(&words), proto(&words)), (own & !abi::LIST_LENT, 1));
        }
        assert_eq!((shape(&view), proto(&view)), (96, 64));
        let list = asked(|b, object, _| {
            let shape = b.load(MemKind::I64, object, abi::RECORD_SHAPE as i32);
            let list = is_list(b, shape);
            b.convert(lumen_codegen::ConvOp::Uext, Type::I64, list)
        });
        let yes = [abi::PLAIN_LIST, abi::library_shape(abi::LIST, true, true), abi::PLAIN_LIST | abi::LIST_LENT];
        assert_eq!(yes.map(|shape| list(&[(SHAPE, 8, shape)])), [1; 3]);
        assert_eq!([0, 96, tuple].map(|shape| list(&[(SHAPE, 8, shape)])), [0; 3]);
    }

    #[test]
    fn closure_identity_requires_the_exact_unbound_unit_and_capture_count() {
        let mut f = Function::new("closure", Signature::new(vec![Type::I64], vec![Type::I64]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let value = b.block_params(entry)[0];
        let miss = b.create_block();
        let data = closure(&mut b, value, 7, 2, miss);
        b.ret(&[data]);
        b.switch_to_block(miss);
        let zero = b.iconst(Type::I64, 0);
        b.ret(&[zero]);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let mut env = BufferEnv { mem: vec![0; 256] };
        env.store(32 + u64::from(abi::VIEW_OFFSET), 8, 96);
        env.store(96 + offset_of!(abi::Direct, data) as u64, 8, 192);
        let length = 96 + offset_of!(abi::Direct, length) as u64;
        for invalid in [0, abi::PACKED_VIEW, 192, abi::closure_marker(7, 1),
                        abi::closure_marker(7, 3), abi::closure_marker(6, 2)] {
            env.store(length, 8, invalid);
            assert_eq!(run(&f, &mut env, &[32]).unwrap(), [0]);
        }
        env.store(length, 8, abi::closure_marker(7, 2));
        assert_eq!(run(&f, &mut env, &[32]).unwrap(), [192]);
        env.store(32 + u64::from(abi::VIEW_OFFSET), 8, 255);
        assert_eq!(run(&f, &mut env, &[32]).unwrap(), [0]);
    }

    #[test]
    fn own_index_hooks_only_block_the_related_element_operation() {
        let own = Rules::PROTOTYPE_FIELD;
        let mut library = ir::Library::default();
        for writes in [false, true] {
            assert!(!own_index_hook(&library, own, writes));
            let role = if writes { abi::Hook::SetIndex } else { abi::Hook::GetIndex };
            library.hooks.push((role, "hook".into()));
            assert!(own_index_hook(&library, own, writes));
            assert!(!own_index_hook(&library, own, !writes));
            assert!(!own_index_hook(&library, Rules::default(), writes));
            library.hooks.clear();
        }
    }

    #[test]
    fn field_site_named_indices_check_complete_keys_and_both_layouts() {
        let mut f = Function::new("index", Signature::new(vec![Type::I64; 3], vec![Type::I64]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let args = b.block_params(entry);
        let (ctx, view, key) = (args[0], args[1], args[2]);
        let miss = b.create_block();
        let on = told_by(&mut b, view).fields();
        let address = named_index(&mut b, ctx, on, key, 2, miss);
        present(&mut b, address, miss);
        b.ret(&[address]);
        b.switch_to_block(miss);
        let zero = b.iconst(Type::I64, 0);
        b.ret(&[zero]);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let mut env = BufferEnv { mem: vec![0; 1536] };
        env.store(0, 8, 32);
        env.store(32 + offset_of!(abi::CallStack, methods) as u64, 8, 448);
        let count = 32 + offset_of!(abi::CallStack, method_count) as u64;
        env.store(count, 8, 3);
        let site = 448 + 2 * std::mem::size_of::<abi::Method>() as u64;
        env.store(site + offset_of!(abi::Method, shape) as u64, 8, 4);
        env.store(site + offset_of!(abi::Method, slot) as u64, 4, 2);
        env.store(site + offset_of!(abi::Method, proto) as u64, 8, 8);
        env.store(site + offset_of!(abi::Method, passes) as u64, 4, 2);
        let word = site + offset_of!(abi::Method, function) as u64;
        let name = 1 << abi::TEXT_NAME_SHIFT;
        env.store(word + u64::from(abi::TAG_OFFSET), 4, u64::from(abi::TEXT));
        env.store(word + u64::from(abi::AUX_OFFSET), 4, u64::from(name));
        env.store(word + u64::from(abi::BITS_OFFSET), 8, 96);
        env.store(768 + offset_of!(abi::Direct, slots) as u64, 8, 1056);
        for (shape, tag, aux, bits, expected) in [
            (4, abi::TEXT, name, 96, 1072), (8, abi::TEXT, name, 96, 1056),
            (0, abi::TEXT, name, 96, 0), (12, abi::TEXT, name, 96, 0),
            (4, abi::SHORT, name, 96, 0), (4, abi::TEXT, name, 111, 0),
            (4, abi::TEXT, name | abi::TEXT_SYMBOL, 96, 0),
            (4, abi::TEXT, name * (abi::INDEX_SLOTS + 1), 96, 0),
            (4, abi::TEXT, name, 96, 1072),
        ] {
            env.store(768 + offset_of!(abi::Direct, shape) as u64, 8, shape);
            env.store(944 + u64::from(abi::TAG_OFFSET), 4, u64::from(tag));
            env.store(944 + u64::from(abi::AUX_OFFSET), 4, u64::from(aux));
            env.store(944 + u64::from(abi::BITS_OFFSET), 8, bits);
            assert_eq!(run(&f, &mut env, &[0, 768, 944]).unwrap(), [expected]);
        }
        env.store(1072 + u64::from(abi::TAG_OFFSET), 4, u64::from(abi::HOLE));
        assert_eq!(run(&f, &mut env, &[0, 768, 944]).unwrap(), [0]);
        env.store(count, 8, 2);
        env.store(1072 + u64::from(abi::TAG_OFFSET), 4, u64::from(abi::NUM));
        assert_eq!(run(&f, &mut env, &[0, 768, 944]).unwrap(), [0]);
    }

    #[test]
    fn field_site_called_slot_requires_a_matching_present_layout() {
        let mut f = Function::new("called", Signature::new(vec![Type::I64, Type::I64], vec![Type::I64]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let (ctx, view) = (b.block_params(entry)[0], b.block_params(entry)[1]);
        let miss = b.create_block();
        let on = told_by(&mut b, view);
        let address = called_word(&mut b, ctx, on, 1, miss);
        present(&mut b, address, miss);
        b.ret(&[address]);
        b.switch_to_block(miss);
        let zero = b.iconst(Type::I64, 0);
        b.ret(&[zero]);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let mut env = BufferEnv { mem: vec![0; 1024] };
        env.store(0, 8, 32);
        env.store(32 + offset_of!(abi::CallStack, methods) as u64, 8, 512);
        env.store(32 + offset_of!(abi::CallStack, method_count) as u64, 8, 1);
        env.store(512 + offset_of!(abi::Method, shape) as u64, 8, 4);
        for (shape, slots, index, tag, expected) in [
            (0, 896, 2, abi::REF, 0), (4, 896, 2, abi::REF, 912), (4, 896, 2, abi::HOLE, 0),
            (8, 896, 2, abi::REF, 0), (4, 0, 2, abi::REF, 0), (4, 896, abi::LENGTH_SLOT, abi::REF, 0),
        ] {
            env.store(768 + offset_of!(abi::Direct, shape) as u64, 8, shape);
            env.store(768 + offset_of!(abi::Direct, slots) as u64, 8, slots);
            env.store(512 + offset_of!(abi::Method, slot) as u64, 4, u64::from(index));
            env.store(912 + u64::from(abi::TAG_OFFSET), 4, u64::from(tag));
            assert_eq!(run(&f, &mut env, &[0, 768]).unwrap(), [expected]);
        }
    }

    #[test]
    fn a_record_ahead_of_the_index_knows_one_layout_and_learns_it_from_there() {
        let mut f = Function::new("ahead", Signature::new(vec![Type::I64; 3], vec![Type::I64]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let (ctx, shape, slots) = (b.block_params(entry)[0], b.block_params(entry)[1], b.block_params(entry)[2]);
        let miss = b.create_block();
        let key = abi::ShapeSlots::key(1, 0).unwrap();
        let word = index_field(&mut b, ctx, Fields { shape, slots }, 1, key, true, Probe::Twin, miss);
        b.ret(&[word]);
        b.switch_to_block(miss);
        let zero = b.iconst(Type::I64, 0);
        b.ret(&[zero]);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        const CTX: u64 = 0;
        const STACK: u64 = 32;
        const RECORD: u64 = 512;
        let kept = |env: &mut BufferEnv| (env.load(RECORD + offset_of!(abi::Method, shape) as u64, 8), env.load(RECORD + offset_of!(abi::Method, slot) as u64, 4));
        let mut env = BufferEnv { mem: vec![0; 1024] };
        env.store(CTX, 8, STACK);
        env.store(STACK + offset_of!(abi::CallStack, methods) as u64, 8, RECORD);
        // Two shapes that have the field, in slots 2 and 3, and one that has another field in that place.
        for (shape, entry) in [(640, key.1 | 2), (768, key.1 | 3), (896, abi::ShapeSlots::key(33, 0).unwrap().1)] {
            env.store(shape + key.0 as u64 * 4, 4, u64::from(entry));
        }
        let find = |env: &mut BufferEnv, shape: u64| run(&f, env, &[CTX, shape, 0x5000]).unwrap()[0];
        assert_eq!(find(&mut env, 896), 0);
        assert_eq!(kept(&mut env), (0, 0));
        // A shared entry needs both the complete key and a slot kind.
        let mut shared = BufferEnv { mem: env.mem.clone() };
        shared.mem.resize(1536, 0);
        shared.store(STACK + offset_of!(abi::CallStack, lookups) as u64, 8, 1024);
        shared.store(1024 + offset_of!(abi::Lookup, shape) as u64, 8, 896);
        shared.store(1024 + offset_of!(abi::Lookup, value) as u64 + u64::from(abi::BITS_OFFSET), 8, 2);
        for (name, kind, expected) in [(33, abi::LOOKUP_SLOT, 0), (1, abi::LOOKUP_GETTER, 0), (1, abi::LOOKUP_SLOT, 0x5020)] {
            shared.store(1024 + offset_of!(abi::Lookup, key) as u64, 8, abi::Lookup::key(name, 0));
            shared.store(1024 + offset_of!(abi::Lookup, kind) as u64, 4, u64::from(kind));
            assert_eq!(find(&mut shared, 896), expected);
        }
        assert_eq!(kept(&mut shared), (896, 3));
        assert_eq!(find(&mut env, 640), 0x5020);
        assert_eq!(kept(&mut env), (640, 3));
        // The first one stays.
        assert_eq!(find(&mut env, 768), 0x5030);
        assert_eq!(kept(&mut env), (640, 3));
        for shape in [0, abi::PACKED_SHAPE, abi::library_shape(abi::LIST, true, false)] { assert_eq!(find(&mut env, shape), 0); }
        // It answers without the index, but only for a slot.
        env.store(640 + key.0 as u64 * 4, 4, 0);
        assert_eq!(find(&mut env, 640), 0x5020);
        env.store(RECORD + offset_of!(abi::Method, slot) as u64, 4, u64::from(abi::LENGTH_SLOT));
        assert_eq!(find(&mut env, 640), 0);
    }

    #[test]
    fn a_shape_slot_requires_a_real_shape_and_the_exact_name_and_rules() {
        let mut f = Function::new("indexed", Signature::new(vec![Type::I64, Type::I64], vec![Type::I64]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let fields = Fields { shape: b.block_params(entry)[0], slots: b.block_params(entry)[1] };
        let miss = b.create_block();
        let key = abi::ShapeSlots::key(1, 200).unwrap();
        let word = index_field(&mut b, fields.shape, fields, 1, key, false, Probe::Inline, miss);
        b.ret(&[word]);
        b.switch_to_block(miss);
        let zero = b.iconst(Type::I64, 0);
        b.ret(&[zero]);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let mut env = BufferEnv { mem: vec![0; 320] };
        for shape in [0, abi::PACKED_SHAPE, abi::library_shape(abi::LIST, true, false), 64] {
            assert_eq!(run(&f, &mut env, &[shape, 512]).unwrap(), [0]);
        }
        for (name, rules, slot, expected) in [(33, 200, 1, 0), (1, 201, 2, 0), (1, 200, 0, 512), (1, 200, 3, 560)] {
            let (at, tag) = abi::ShapeSlots::key(name, rules).unwrap();
            assert_eq!(at, key.0);
            env.store(64 + at as u64 * 4, 4, u64::from(tag | slot));
            assert_eq!(run(&f, &mut env, &[64, 512]).unwrap(), [expected]);
        }
        assert!(abi::ShapeSlots::key(65535, 0).is_none());
        assert!(abi::ShapeSlots::key(0, 256).is_none());
    }

    #[test]
    fn shared_field_probe_checks_site_layout_and_slot_before_returning_an_address() {
        let mut f = Function::new("cached_field", cached_signature());
        let mut b = FunctionBuilder::new(&mut f);
        emit_cached(&mut b);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let mut env = BufferEnv { mem: vec![0; 1024] };
        env.store(0, 8, 32);
        env.store(32 + offset_of!(abi::CallStack, methods) as u64, 8, 512);
        env.store(32 + offset_of!(abi::CallStack, method_count) as u64, 8, 1);
        for (offset, width, value) in [
            (offset_of!(abi::Method, shape), 8, 4),
            (offset_of!(abi::Method, slot), 4, u64::from(abi::LENGTH_SLOT)),
            (offset_of!(abi::Method, proto), 8, 12),
            (offset_of!(abi::Method, passes), 4, 3),
            (offset_of!(abi::Method, changes), 4, u64::from(abi::MULTI_SLOT)),
            (offset_of!(abi::Method, function) + abi::BITS_OFFSET as usize, 8, 16),
            (offset_of!(abi::Method, function) + abi::AUX_OFFSET as usize, 4, 4),
            (offset_of!(abi::Method, owner) + abi::BITS_OFFSET as usize, 8, 20),
            (offset_of!(abi::Method, owner) + abi::AUX_OFFSET as usize, 4, 5),
        ] { env.store(512 + offset as u64, width, value); }
        let before = env.mem.clone();
        for (shape, slots, site, expected) in [
            (12, 768, 1, 784), (16, 768, 1, 816), (20, 768, 1, 832),
            (0, 768, 1, 0), (4, 768, 1, 0), (8, 768, 1, 0),
            (12, 0, 1, 0), (12, 768, 0, 0), (12, 768, 2, 0),
        ] {
            assert_eq!(run(&f, &mut env, &[0, shape, slots, site]).unwrap(), [expected]);
        }
        assert_eq!(env.mem, before);
    }

    #[test]
    fn fields_in_the_slot_of_an_object_are_read_without_its_view() {
        let mut f = Function::new("field", Signature::new(vec![Type::I64, Type::I64], vec![Type::I64]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let (ctx, word) = (b.block_params(entry)[0], b.block_params(entry)[1]);
        let miss = b.create_block();
        let object = object(&mut b, word, miss);
        let at = fields(&mut b, object, miss);
        let address = cached_field(&mut b, ctx, at, 1, miss);
        b.ret(&[address]);
        b.switch_to_block(miss);
        let zero = b.iconst(Type::I64, 0);
        b.ret(&[zero]);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let mut env = BufferEnv { mem: vec![0; 1536] };
        const OBJECT: u64 = 1024;
        env.store(0, 8, 32);
        env.store(32 + offset_of!(abi::CallStack, methods) as u64, 8, 512);
        env.store(32 + offset_of!(abi::CallStack, method_count) as u64, 8, 1);
        env.store(512 + offset_of!(abi::Method, shape) as u64, 8, 4);
        env.store(512 + offset_of!(abi::Method, slot) as u64, 4, 1);
        env.store(512 + offset_of!(abi::Method, proto) as u64, 8, 12);
        env.store(512 + offset_of!(abi::Method, passes) as u64, 4, 3);
        env.store(960 + u64::from(abi::BITS_OFFSET), 8, OBJECT);
        env.store(768 + offset_of!(abi::Direct, slots) as u64, 8, 896);
        let own = OBJECT + u64::from(abi::RECORD_FIELDS);
        for (tag, record, view, shape, expected) in [
            // The view is not looked at when the object has a shape. An odd one is that of a cell.
            (abi::REF, 4, 769, 4, own), (abi::REF, 12, 769, 4, own + 16), (abi::REF, 8, 768, 4, 0),
            (abi::REF, 0, 768, 4, 896), (abi::REF, 0, 768, 12, 912), (abi::REF, 0, 768, 0, 0),
            (abi::REF, 0, 769, 4, 0), (abi::NUM, 4, 768, 4, 0),
        ] {
            env.store(960 + u64::from(abi::TAG_OFFSET), 4, u64::from(tag));
            env.store(OBJECT + u64::from(abi::RECORD_SHAPE), 8, record);
            env.store(OBJECT + u64::from(abi::VIEW_OFFSET), 8, view);
            env.store(768 + offset_of!(abi::Direct, shape) as u64, 8, shape);
            assert_eq!(run(&f, &mut env, &[0, 960]).unwrap(), [expected], "{record} {view} {shape}");
        }
        // A record that adds a field names no slot.
        env.store(512 + offset_of!(abi::Method, slot) as u64, 4, 0);
        env.store(OBJECT + u64::from(abi::RECORD_SHAPE), 8, 4);
        env.store(960 + u64::from(abi::TAG_OFFSET), 4, u64::from(abi::REF));
        assert_eq!(run(&f, &mut env, &[0, 960]).unwrap(), [0]);
    }

    #[test]
    fn an_object_says_what_its_view_says_where_it_can() {
        const OBJECT: u64 = 512;
        const VIEW: u64 = 768;
        let run_for = |mem: &BufferEnv, body: &dyn Fn(&mut FunctionBuilder<'_>, Value, Block) -> Value| {
            let mut f = Function::new("told", Signature::new(vec![Type::I64], vec![Type::I64]));
            let mut b = FunctionBuilder::new(&mut f);
            let entry = b.create_entry_block();
            let object = b.block_params(entry)[0];
            let miss = b.create_block();
            let result = body(&mut b, object, miss);
            b.ret(&[result]);
            b.switch_to_block(miss);
            let none = b.iconst(Type::I64, -1);
            b.ret(&[none]);
            b.finish();
            lumen_codegen::verify::verify(&f).unwrap();
            let mut env = BufferEnv { mem: mem.mem.clone() };
            (run(&f, &mut env, &[OBJECT]).unwrap()[0], env)
        };
        let mut env = BufferEnv { mem: vec![0; 1024] };
        for (at, value) in [
            (OBJECT + u64::from(abi::VIEW_OFFSET), VIEW), (OBJECT + u64::from(abi::RECORD_PROTO), 21),
            (VIEW + offset_of!(abi::Direct, shape) as u64, 12), (VIEW + offset_of!(abi::Direct, proto) as u64, 22),
            (VIEW + offset_of!(abi::Direct, slots) as u64, 23), (VIEW + offset_of!(abi::Direct, writes) as u64, 24),
            (VIEW + offset_of!(abi::Direct, grown) as u64, 25),
        ] { env.store(at, 8, value); }
        env.store(VIEW + offset_of!(abi::Direct, own_native) as u64, 4, 26);
        let own = OBJECT + u64::from(abi::RECORD_FIELDS);
        // A shape and room in the object, the shape, prototype and slots it then says, and where its fields are replaced.
        for (shape, room, says, writes) in [(0, 0, [12, 22, 23], 24), (8, 0, [8, 21, own], 24), (8, 4, [8, 21, own], own)] {
            env.store(OBJECT + u64::from(abi::RECORD_SHAPE), 8, shape);
            env.store(OBJECT + u64::from(abi::RECORD_ROOM), 4, room);
            let part = |n: usize| run_for(&env, &|b, on, miss| { let t = told(b, on, miss); [t.shape, t.proto, t.slots][n] }).0;
            assert_eq!([part(0), part(1), part(2)], says);
            assert_eq!(run_for(&env, &|b, on, _| inherits_from(b, on)).0, says[1]);
            let (at, after) = run_for(&env, &|b, on, miss| { let o = open(b, on); o.check(b, miss); o.forget_natives(b); o.slots });
            assert_eq!(at, writes);
            assert_eq!(after.mem[VIEW as usize + offset_of!(abi::Direct, own_native)], if room == 0 { 0 } else { 26 });
            assert_eq!(run_for(&env, &|b, on, miss| { grows(b, on, miss); on }).0, OBJECT);
        }
        // What is closed takes no stores, and only an object with a table can be.
        env.store(VIEW + offset_of!(abi::Direct, writes) as u64, 8, 0);
        env.store(VIEW + offset_of!(abi::Direct, grown) as u64, 8, 0);
        for (room, closed) in [(4, false), (0, true)] {
            env.store(OBJECT + u64::from(abi::RECORD_ROOM), 4, room);
            assert_eq!(run_for(&env, &|b, on, miss| { open(b, on).check(b, miss); on }).0 == u64::MAX, closed);
            assert_eq!(run_for(&env, &|b, on, miss| { grows(b, on, miss); on }).0 == u64::MAX, closed);
        }
        // An odd view is that of a cell.
        env.store(OBJECT + u64::from(abi::RECORD_SHAPE), 8, 0);
        env.store(OBJECT + u64::from(abi::VIEW_OFFSET), 8, VIEW + 1);
        assert_eq!(run_for(&env, &|b, on, miss| told(b, on, miss).shape).0, u64::MAX);
    }

    #[test]
    fn field_site_second_layout_checks_marker_shape_and_slot_bounds() {
        let mut f = Function::new("cached", Signature::new(vec![Type::I64, Type::I64], vec![Type::I64]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let (ctx, view) = (b.block_params(entry)[0], b.block_params(entry)[1]);
        let miss = b.create_block();
        let on = told_by(&mut b, view);
        let position = field_cache(&mut b, ctx, on.shape, 1, miss);
        let address = slot_at(&mut b, on.slots, position, miss);
        b.ret(&[address]);
        b.switch_to_block(miss);
        let zero = b.iconst(Type::I64, 0);
        b.ret(&[zero]);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let mut env = BufferEnv { mem: vec![0; 1024] };
        env.store(0, 8, 32);
        env.store(32 + offset_of!(abi::CallStack, methods) as u64, 8, 512);
        env.store(32 + offset_of!(abi::CallStack, method_count) as u64, 8, 1);
        env.store(512 + offset_of!(abi::Method, shape) as u64, 8, 4);
        env.store(512 + offset_of!(abi::Method, slot) as u64, 4, 1);
        env.store(512 + offset_of!(abi::Method, proto) as u64, 8, 12);
        env.store(768 + offset_of!(abi::Direct, slots) as u64, 8, 896);
        for (shape, marker, expected) in [
            (0, 2, 0), (4, 3, 896), (12, 0, 0), (12, 1, 0), (12, 3, 912),
            (8, 3, 0), (12, abi::MAX_FIELDS as u64 + 2, 0),
        ] {
            env.store(768 + offset_of!(abi::Direct, shape) as u64, 8, shape);
            env.store(512 + offset_of!(abi::Method, passes) as u64, 4, marker);
            assert_eq!(run(&f, &mut env, &[0, 768]).unwrap(), [expected]);
        }
        let third = 512 + offset_of!(abi::Method, function) as u64;
        let fourth = 512 + offset_of!(abi::Method, owner) as u64;
        for (addr, id, n) in [(third, 16, 3), (fourth, 20, 4)] {
            env.store(addr + u64::from(abi::BITS_OFFSET), 8, id);
            env.store(addr + u64::from(abi::AUX_OFFSET), 4, n);
        }
        let marker = 512 + offset_of!(abi::Method, changes) as u64;
        for (shape, version, expected) in [(16, 0, 0), (16, abi::MULTI_SLOT, 928),
                                           (20, abi::MULTI_SLOT, 944), (24, abi::MULTI_SLOT, 0)] {
            env.store(768 + offset_of!(abi::Direct, shape) as u64, 8, shape);
            env.store(512 + offset_of!(abi::Method, passes) as u64, 4, 3);
            env.store(marker, 4, u64::from(version));
            assert_eq!(run(&f, &mut env, &[0, 768]).unwrap(), [expected]);
        }
        env.store(768 + offset_of!(abi::Direct, shape) as u64, 8, 20);
        for n in [0, abi::MAX_FIELDS as u64 + 1] {
            env.store(fourth + u64::from(abi::AUX_OFFSET), 4, n);
            assert_eq!(run(&f, &mut env, &[0, 768]).unwrap(), [0]);
        }
    }
}
