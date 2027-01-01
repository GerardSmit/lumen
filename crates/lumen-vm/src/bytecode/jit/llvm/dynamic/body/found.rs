//! A read of a field whose place met other shapes last than the one it gets. The runtime keeps what such reads
//! gave for the whole program, by shape and name (see [`abi::Lookup`]): the slot of the field, a value a
//! prototype has, or NIL for a field found nowhere. One helper takes that for every place of a module. It calls
//! a getter itself, as a call of a method does, and another helper does the same for the setters that stores
//! call.
use super::{abi, aot_abi, borrowed, direct, emit, words, Bin, Block, FunctionBuilder, IntCC, Lower, MemKind, Rules, Service, Type, Value};
use super::super::births::word_at;
use super::super::program::{Build, Refs};
use lumen_codegen::{ConvOp, FuncRef, Function, Signature};
use std::mem::offset_of;

const FIND: u32 = super::super::helpers::FIND_FIELD;
const PUT: u32 = super::super::helpers::PUT_FIELD;
const ACCESSOR: u32 = super::super::helpers::ACCESSOR;
/// What the helpers answer: that they did nothing, that they are done, or the status of a function that failed
/// with this added.
const MISSED: i64 = 0;
const DONE: i64 = 1;
const FAILED: i64 = 2;

/// `(context, registers, destination or source, object, name, scratch)`, all but the first two as I32. The
/// registers from `scratch` hold a call.
fn signature() -> Signature {
    use Type::{I32, I64};
    Signature::new(vec![I64, I64, I32, I32, I32, I32], vec![I32])
}

/// How a helper calls an accessor.
struct Calls { helper: FuncRef, clear: FuncRef, site: u32 }

impl Calls {
    /// For accessors that take `count` arguments. None where a call can leave its activation behind.
    fn of(build: &mut Build<'_>, b: &mut FunctionBuilder<'_>, count: u32) -> Result<Option<Self>, String> {
        // All accessors of the program share a call site, which only a call that is not entered directly uses.
        let site = build.call_site(u32::MAX, 0);
        if build.ir.suspends || site == 0 { return Ok(None); }
        let mut refs = Refs::new();
        let helper = direct::helper(build, b, &mut refs, count, true, direct::Receiver::Moved)?;
        let clear = build.service(b, &mut refs, Service::Clear)?;
        Ok(Some(Self { helper, clear, site }))
    }

    /// Call the function in the word at `function` on the object in the word at `object`, with the word at
    /// `argument`. Gives the status. A result is in the register behind `scratch`.
    fn call(
        &self, b: &mut FunctionBuilder<'_>, (ctx, regs, scratch): (Value, Value, Value), function: Value, object: Value,
        argument: Option<Value>, miss: Block,
    ) -> Value {
        borrowed::require(b, function, abi::REF, miss);
        let closure = b.load(MemKind::I64, function, abi::BITS_OFFSET as i32);
        direct::function_of(b, closure, miss);
        let first = word_at(b, regs, scratch);
        let step = |b: &mut FunctionBuilder<'_>, n: usize| {
            let offset = b.iconst(Type::I64, n as i64 * i64::from(abi::WORD_BYTES));
            b.binary(Bin::Iadd, first, offset)
        };
        let words: Vec<Value> = [object, function].into_iter().chain(argument).collect();
        for n in 0..words.len() {
            let to = step(b, n);
            let tag = borrowed::tag(b, to);
            let reference = b.iconst(Type::I32, i64::from(abi::REF));
            let free = b.icmp(IntCC::Ult, tag, reference);
            b.guard(free, miss);
        }
        for (n, &from) in words.iter().enumerate() {
            let (to, tag) = (step(b, n), borrowed::tag(b, from));
            words::copy_into(b, from, tag, to);
        }
        let one = b.iconst(Type::I32, 1);
        let callee = b.binary(Bin::Iadd, scratch, one);
        let want = if argument.is_some() { 1 } else { 2 };
        let (want, site) = (b.iconst(Type::I32, i64::from(abi::RECEIVER | want)), b.iconst(Type::I32, i64::from(self.site)));
        let status = b.call_fn(self.helper, &[ctx, regs, callee, want, site])[0];
        // A call that was not entered directly leaves what it was given.
        for n in (0..words.len()).filter(|&n| n != 1 || argument.is_some()) {
            let index = b.iconst(Type::I32, n as i64);
            let index = b.binary(Bin::Iadd, scratch, index);
            let at = step(b, n);
            direct::release(b, self.clear, ctx, regs, index, at);
            direct::empty(b, at, 0);
        }
        if argument.is_none() {
            // Without a result the function is still there.
            let ok = b.iconst(Type::I32, i64::from(aot_abi::OK));
            let fine = b.icmp(IntCC::Eq, status, ok);
            let (failed, done) = (b.create_block(), b.create_block());
            b.brif(fine, done, &[], failed, &[]);
            b.switch_to_block(failed);
            b.mark_cold();
            let at = step(b, 1);
            direct::release(b, self.clear, ctx, regs, callee, at);
            direct::empty(b, at, 0);
            b.jump(done, &[]);
            b.switch_to_block(done);
        }
        status
    }
}

/// Answer with [`FAILED`] and the status unless the call went well.
fn passes(b: &mut FunctionBuilder<'_>, status: Value) {
    let ok = b.iconst(Type::I32, i64::from(aot_abi::OK));
    let fine = b.icmp(IntCC::Eq, status, ok);
    let (next, failed) = (b.create_block(), b.create_block());
    b.brif(fine, next, &[], failed, &[]);
    b.switch_to_block(failed);
    let more = b.iconst(Type::I32, FAILED);
    let answer = b.binary(Bin::Iadd, status, more);
    b.ret(&[answer]);
    b.switch_to_block(next);
}

impl Lower<'_, '_, '_> {
    /// `dst = on.name` as the runtime found it for the shape before. Control goes to `done` then, to a handler
    /// when a getter failed, and on from here with nothing changed otherwise.
    pub(super) fn find_field(&mut self, dst: u32, on: u32, name: u32, done: Block) -> Result<(), String> {
        self.known_field(FIND, "find_field", (dst, on, name), done, |build, b| {
            let calls = Calls::of(build, b, 0)?;
            emit_find(b, calls.as_ref());
            Ok(())
        })
    }

    /// `on.name = src` where that called a setter for the shape before, as [`Self::find_field`].
    pub(super) fn put_field(&mut self, src: u32, on: u32, name: u32, done: Block) -> Result<(), String> {
        // Only there the runtime keeps where a value lies (see [`abi::LOOKUP_PLACE`]).
        let places = self.rules.has(Rules::PROTOTYPE_FIELD) && self.rules.has(Rules::FIELDS_ARE_KEYS) && !self.rules.has(Rules::FIELD_ROLES);
        if !self.build.setters && !places { return Ok(()); }
        self.known_field(PUT, "put_field", (src, on, name), done, |build, b| {
            let calls = if build.setters { Calls::of(build, b, 1)? } else { None };
            let clear = build.service(b, &mut Refs::new(), Service::Clear)?;
            emit_put(b, calls.as_ref(), clear);
            Ok(())
        })
    }

    /// `dst =` the function that a read of `on.name` or a store there calls, as the runtime found it for the shape
    /// before, or NIL.
    pub(super) fn find_accessor(&mut self, dst: u32, on: u32, name: &super::Const, setter: bool) -> Result<(), String> {
        let zero = self.b.iconst(Type::I64, 0);
        if self.cold() { return self.store(dst, abi::NIL, MemKind::I64, zero); }
        self.record_rules()?;
        let name = self.build.pool.add(name);
        let id = ACCESSOR + u32::from(setter);
        let sig = Signature::new(vec![Type::I64, Type::I64, Type::I32, Type::I32, Type::I32], vec![Type::I32]);
        let helper = self.build.reference(&mut self.b, &mut self.refs, id, sig, |build, sig| {
            let mut f = Function::new(if setter { "find_setter" } else { "find_getter" }, sig.clone());
            let mut body = FunctionBuilder::new(&mut f);
            emit_accessor(&mut body, setter);
            body.finish();
            build.module.define_local(id, &f, &[0, 1], &[], 0, true)
        })?;
        let scratch = self.scratch;
        let args = [self.ctx, self.base, self.int(scratch), self.int(on), self.int(name)];
        let found = self.b.call_fn(helper, &args)[0];
        self.take_found(dst, found)
    }

    /// Whether [`Self::find_accessor`] finds a closure of `function`, which takes the receiver of a call.
    /// A previous hit can still prove the accessor on this path. A miss never proves absence.
    pub(super) fn accessor_test(&mut self, on: u32, name: &super::Const, setter: bool, function: u32, hit: Option<Value>) -> Result<Value, String> {
        if self.cold() { return Ok(self.int(0)); }
        self.record_rules()?;
        let name = self.build.pool.add(name);
        let name = self.int(name);
        let (miss, ready) = (self.b.create_block(), self.b.create_block());
        let answer = self.b.append_block_param(ready, Type::I32);
        if let Some(hit) = hit {
            let probe = self.b.create_block();
            self.b.brif(hit, ready, &[hit], probe, &[]);
            self.b.switch_to_block(probe);
        }
        let object = borrowed::word(&mut self.b, self.base, on);
        let (_, _, closure) = accessor(&mut self.b, self.ctx, object, name, setter, miss);
        self.check_callee(closure, function, miss)?;
        let yes = self.int(1);
        self.b.jump(ready, &[yes]);
        self.b.switch_to_block(miss);
        let no = self.int(0);
        self.b.jump(ready, &[no]);
        self.b.switch_to_block(ready);
        Ok(answer)
    }

    fn known_field(
        &mut self, id: u32, title: &str, (value, on, name): (u32, u32, u32), done: Block,
        emit: impl FnOnce(&mut Build<'_>, &mut FunctionBuilder<'_>) -> Result<(), String>,
    ) -> Result<(), String> {
        self.record_rules()?;
        let helper = self.build.reference(&mut self.b, &mut self.refs, id, signature(), |build, sig| {
            let mut f = Function::new(title, sig.clone());
            let mut body = FunctionBuilder::new(&mut f);
            emit(build, &mut body)?;
            body.finish();
            build.module.define_local(id, &f, &[0, 1], &[], 0, true)
        })?;
        let args = [self.ctx, self.base, self.int(value), self.int(on), self.int(name), self.int(self.scratch)];
        let answer = self.b.call_fn(helper, &args)[0];
        let (other, ask) = (self.b.create_block(), self.b.create_block());
        let expected = self.b.iconst(Type::I32, DONE);
        let hit = self.b.icmp(IntCC::Eq, answer, expected);
        self.b.brif(hit, done, &[], other, &[]);
        self.b.switch_to_block(other);
        if self.build.ir.suspends {
            self.b.jump(ask, &[]);
        } else {
            let (missed, more) = (self.b.iconst(Type::I32, MISSED), self.b.iconst(Type::I32, FAILED));
            let nothing = self.b.icmp(IntCC::Eq, answer, missed);
            let status = self.b.binary(Bin::Isub, answer, more);
            let fail = self.failure();
            self.b.brif(nothing, ask, &[], fail, &[status]);
        }
        self.b.switch_to_block(ask);
        Ok(())
    }
}

/// What stands for `shape`, that of the fields of the table in `object`, in the key of a record: another number for an
/// object without one, or zero. See [`abi::Lookup::TOKEN`] and [`abi::Lookup::ITSELF`].
pub(super) fn identity(b: &mut FunctionBuilder<'_>, object: Value, shape: Value) -> Value {
    #[cfg(target_pointer_width = "64")]
    {
        let (none, done) = (b.create_block(), b.create_block());
        let out = b.append_block_param(done, Type::I64);
        let zero = b.iconst(Type::I64, 0);
        let has = b.icmp(IntCC::Ne, shape, zero);
        b.brif(has, done, &[shape], none, &[]);
        b.switch_to_block(none);
        let view = b.load(MemKind::I64, object, abi::VIEW_OFFSET as i32);
        let token = b.load(MemKind::I64U32, view, offset_of!(abi::Direct, own_native) as i32);
        let bit = b.iconst(Type::I64, abi::Lookup::TOKEN as i64);
        let marked = b.binary(Bin::Bor, token, bit);
        let given = b.icmp(IntCC::Ne, token, zero);
        let bit = b.iconst(Type::I64, abi::Lookup::ITSELF as i64);
        let itself = b.binary(Bin::Bor, object, bit);
        let marked = b.select(given, marked, itself);
        b.jump(done, &[marked]);
        b.switch_to_block(done);
        out
    }
    #[cfg(not(target_pointer_width = "64"))]
    { let _ = (b, object); shape }
}

/// The stack header and the record for the name `key` of the tables with the shape of `fields`, or control goes to
/// `miss`.
fn record(b: &mut FunctionBuilder<'_>, ctx: Value, fields: borrowed::Fields, name: Value, stores: bool, miss: Block) -> (Value, Value) {
    probe(b, ctx, fields.shape, name, if stores { abi::Lookup::STORES } else { 0 }, miss)
}

/// [`record`] of a shape, or of what has an address in its place, with `bit` in the key.
pub(in super::super) fn probe(b: &mut FunctionBuilder<'_>, ctx: Value, shape: Value, name: Value, bit: u64, miss: Block) -> (Value, Value) {
    let (stack, rules) = recorded(b, ctx);
    (stack, probe_in(b, stack, rules, shape, name, bit, miss))
}

/// The stack and the rule set that it names.
pub(in super::super) fn recorded(b: &mut FunctionBuilder<'_>, ctx: Value) -> (Value, Value) {
    let stack = b.load(MemKind::I64, ctx, 0);
    (stack, b.load(MemKind::I64, stack, offset_of!(abi::CallStack, rules) as i32))
}

/// At a frameless entry the stack can still name the caller's rules.
pub(in super::super) fn probe_in(b: &mut FunctionBuilder<'_>, stack: Value, rules: Value, shape: Value, name: Value, bit: u64, miss: Block) -> Value {
    // As `Lookup::key` has it.
    let half = b.iconst(Type::I64, 32);
    let rules = b.binary(Bin::Ishl, rules, half);
    let name = b.convert(ConvOp::Uext, Type::I64, name);
    let mut key = b.binary(Bin::Bor, rules, name);
    if bit != 0 {
        let bit = b.iconst(Type::I64, bit as i64);
        key = b.binary(Bin::Bor, key, bit);
    }
    probe_key(b, stack, shape, key, miss)
}

/// The record with the key `key` of a shape, or of what has an address in its place.
pub(in super::super) fn probe_key(b: &mut FunctionBuilder<'_>, stack: Value, shape: Value, key: Value, miss: Block) -> Value {
    let field = |offset: usize| offset as i32;
    let first = b.load(MemKind::I64, stack, field(offset_of!(abi::CallStack, lookups)));
    let zero = b.iconst(Type::I64, 0);
    let any = b.icmp(IntCC::Ne, first, zero);
    b.guard(any, miss);

    // As `Lookup::index` has it.
    let sum = b.binary(Bin::Iadd, shape, key);
    let spread = b.iconst(Type::I64, abi::Lookup::SPREAD as i64);
    let mixed = b.binary(Bin::Imul, sum, spread);
    let shift = b.iconst(Type::I64, i64::from(abi::Lookup::SHIFT));
    let high = b.binary(Bin::Ushr, mixed, shift);
    let mask = b.load(MemKind::I64, stack, field(offset_of!(abi::CallStack, lookup_mask)));
    let index = b.binary(Bin::Band, high, mask);
    let some = b.icmp(IntCC::Ne, shape, zero);
    b.guard(some, miss);
    let size = std::mem::size_of::<abi::Lookup>() as i64;
    let is_it = |b: &mut FunctionBuilder<'_>, record: Value| {
        let kept_shape = b.load(MemKind::I64, record, field(offset_of!(abi::Lookup, shape)));
        let kept_key = b.load(MemKind::I64, record, field(offset_of!(abi::Lookup, key)));
        let tests = [b.icmp(IntCC::Eq, shape, kept_shape), b.icmp(IntCC::Eq, key, kept_key)];
        emit::all(b, &tests)
    };
    let (other, found) = (b.create_block(), b.create_block());
    let record = b.append_block_param(found, Type::I64);
    let at = b.scaled_addr(first, index, size);
    let hit = is_it(b, at);
    b.brif(hit, found, &[at], other, &[]);
    b.switch_to_block(other);
    // As `Lookup::beside` has it.
    let one = b.iconst(Type::I64, 1);
    let beside = b.binary(Bin::Bxor, index, one);
    let beside = b.binary(Bin::Band, beside, mask);
    let at = b.scaled_addr(first, beside, size);
    let hit = is_it(b, at);
    b.guard(hit, miss);
    b.jump(found, &[at]);
    b.switch_to_block(found);
    record
}

/// Go on where the record holds for tables with the prototype `proto` as the tables that were read are now.
pub(super) fn holds(b: &mut FunctionBuilder<'_>, stack: Value, record: Value, proto: Value, miss: Block) {
    let now = super::super::births::changes(b, stack);
    holds_for(b, record, proto, now, miss);
}

pub(super) fn holds_for(b: &mut FunctionBuilder<'_>, record: Value, proto: Value, now: Value, miss: Block) {
    let kept_proto = b.load(MemKind::I64, record, offset_of!(abi::Lookup, proto) as i32);
    let then = b.load(MemKind::I32, record, offset_of!(abi::Lookup, changes) as i32);
    let tests = [b.icmp(IntCC::Eq, proto, kept_proto), b.icmp(IntCC::Eq, now, then)];
    let holds = emit::all(b, &tests);
    b.guard(holds, miss);
}

/// `(context, registers, destination, object, name)`. Puts the accessor in the destination, which holds no reference,
/// and answers 1, or 0 with nothing changed.
fn emit_accessor(b: &mut FunctionBuilder<'_>, setter: bool) {
    let entry = b.create_entry_block();
    let p = b.block_params(entry).to_vec();
    let (ctx, regs, dst, on, name) = (p[0], p[1], p[2], p[3], p[4]);
    let miss = b.create_block();
    let object = word_at(b, regs, on);
    let (stack, word, closure) = accessor(b, ctx, object, name, setter, miss);
    takes_receiver(b, stack, closure, miss);
    let to = word_at(b, regs, dst);
    let old = borrowed::tag(b, to);
    let reference = b.iconst(Type::I32, i64::from(abi::REF));
    let free = b.icmp(IntCC::Ult, old, reference);
    b.guard(free, miss);
    words::copy_into(b, word, reference, to);
    let found = b.iconst(Type::I32, 1);
    b.ret(&[found]);
    b.switch_to_block(miss);
    let missed = b.iconst(Type::I32, 0);
    b.ret(&[missed]);
}

/// The stack header, the word of the record and the object in it, for the accessor `name` of the object in the word at
/// `object`. Control goes to `miss` where none is known.
fn accessor(b: &mut FunctionBuilder<'_>, ctx: Value, object: Value, name: Value, setter: bool, miss: Block) -> (Value, Value, Value) {
    let table = borrowed::object(b, object, miss);
    let told = borrowed::told(b, table, miss);
    let shape = if setter { told.shape } else { identity(b, table, told.shape) };
    let (stack, record) = record(b, ctx, borrowed::Fields { shape, ..told.fields() }, name, setter, miss);
    accessor_kind(b, record, setter, miss);
    if setter { borrowed::grows(b, table, miss); }
    holds(b, stack, record, told.proto, miss);
    let offset = b.iconst(Type::I64, offset_of!(abi::Lookup, value) as i64);
    let word = b.binary(Bin::Iadd, record, offset);
    let closure = borrowed::object(b, word, miss);
    (stack, word, closure)
}

pub(super) fn accessor_kind(b: &mut FunctionBuilder<'_>, record: Value, setter: bool, miss: Block) {
    let kind = b.load(MemKind::I32, record, offset_of!(abi::Lookup, kind) as i32);
    let wanted = b.iconst(Type::I32, i64::from(if setter { abi::LOOKUP_SETTER } else { abi::LOOKUP_GETTER }));
    let calls = b.icmp(IntCC::Eq, kind, wanted);
    b.guard(calls, miss);
}

/// Go on where `closure` is a plain one of a function that takes the receiver of a call.
pub(in super::super) fn takes_receiver(b: &mut FunctionBuilder<'_>, stack: Value, closure: Value, miss: Block) {
    let which = direct::function_of(b, closure, miss);
    let callees = b.load(MemKind::I64, stack, offset_of!(abi::CallStack, callees) as i32);
    let callee = b.scaled_addr(callees, which, std::mem::size_of::<abi::Callee>() as i64);
    let passes = b.load(MemKind::I32, callee, offset_of!(abi::Callee, passes) as i32);
    let none = b.iconst(Type::I32, 0);
    let takes = b.icmp(IntCC::Ne, passes, none);
    b.guard(takes, miss);
}

fn emit_put(b: &mut FunctionBuilder<'_>, calls: Option<&Calls>, clear: FuncRef) {
    let entry = b.create_entry_block();
    let p = b.block_params(entry).to_vec();
    let (ctx, regs, src, on, name, scratch) = (p[0], p[1], p[2], p[3], p[4], p[5]);
    let [placed, other, miss] = std::array::from_fn(|_| b.create_block());
    let object = word_at(b, regs, on);
    let table = borrowed::object(b, object, miss);
    let told = borrowed::told(b, table, miss);
    let fields = borrowed::Fields { shape: identity(b, table, told.shape), ..told.fields() };
    let (stack, record) = record(b, ctx, fields, name, true, miss);
    holds(b, stack, record, told.proto, miss);
    let kind = b.load(MemKind::I32, record, offset_of!(abi::Lookup, kind) as i32);
    let place = b.iconst(Type::I32, i64::from(abi::LOOKUP_PLACE));
    let is_place = b.icmp(IntCC::Eq, kind, place);
    b.brif(is_place, placed, &[], other, &[]);

    // The old value goes by way of a register, where it is let go of when all is done.
    b.switch_to_block(placed);
    let at = b.load(MemKind::I64, record, offset_of!(abi::Lookup, value) as i32 + abi::BITS_OFFSET as i32);
    let free = word_at(b, regs, scratch);
    let held = borrowed::tag(b, free);
    let reference = b.iconst(Type::I32, i64::from(abi::REF));
    let vacant = b.icmp(IntCC::Ult, held, reference);
    b.guard(vacant, miss);
    let (head, bits) = (b.load_halves(at, 0), b.load(MemKind::I64, at, abi::BITS_OFFSET as i32));
    let from = word_at(b, regs, src);
    let tag = borrowed::tag(b, from);
    words::copy_into(b, from, tag, at);
    b.store_halves(free, head, 0);
    b.store(MemKind::I64, free, bits, abi::BITS_OFFSET as i32);
    direct::release(b, clear, ctx, regs, scratch, free);
    direct::empty(b, free, 0);
    let done = b.iconst(Type::I32, DONE);
    b.ret(&[done]);

    b.switch_to_block(other);
    if let Some(calls) = calls {
        let setter = b.iconst(Type::I32, i64::from(abi::LOOKUP_SETTER));
        let is_setter = b.icmp(IntCC::Eq, kind, setter);
        b.guard(is_setter, miss);
        borrowed::grows(b, table, miss);
        let offset = b.iconst(Type::I64, offset_of!(abi::Lookup, value) as i64);
        let setter = b.binary(Bin::Iadd, record, offset);
        let argument = word_at(b, regs, src);
        let status = calls.call(b, (ctx, regs, scratch), setter, object, Some(argument), miss);
        passes(b, status);
        let done = b.iconst(Type::I32, DONE);
        b.ret(&[done]);
    } else {
        b.jump(miss, &[]);
    }
    b.switch_to_block(miss);
    let missed = b.iconst(Type::I32, MISSED);
    b.ret(&[missed]);
}

/// Where the value lies that the runtime found for the field with the index `name` of the object in the word at `object`.
/// `called` gets the kind and the value of a record that says something else. Control goes to `miss` without a record.
pub(super) fn locate(
    b: &mut FunctionBuilder<'_>, ctx: Value, object: Value, name: Value, miss: Block, called: impl FnOnce(&mut FunctionBuilder<'_>, Value, Value),
) -> Value {
    let field = |offset: usize| offset as i32;
    let table = borrowed::object(b, object, miss);
    let fields = borrowed::fields(b, table, miss);
    let fields = borrowed::Fields { shape: identity(b, table, fields.shape), ..fields };
    let (stack, record) = record(b, ctx, fields, name, false, miss);

    let (own, inherited, found) = (b.create_block(), b.create_block(), b.create_block());
    let at = b.append_block_param(found, Type::I64);
    let kind = b.load(MemKind::I32, record, field(offset_of!(abi::Lookup, kind)));
    let slot = b.iconst(Type::I32, i64::from(abi::LOOKUP_SLOT));
    let in_slot = b.icmp(IntCC::Eq, kind, slot);
    b.brif(in_slot, own, &[], inherited, &[]);

    b.switch_to_block(own);
    let place = b.load(MemKind::I64, record, field(offset_of!(abi::Lookup, value)) + abi::BITS_OFFSET as i32);
    let word = b.scaled_addr(fields.slots, place, i64::from(abi::WORD_BYTES));
    b.jump(found, &[word]);

    b.switch_to_block(inherited);
    let proto = borrowed::inherits_from(b, table);
    holds(b, stack, record, proto, miss);
    let offset = b.iconst(Type::I64, offset_of!(abi::Lookup, value) as i64);
    let word = b.binary(Bin::Iadd, record, offset);
    let value = b.iconst(Type::I32, i64::from(abi::LOOKUP_VALUE));
    let is_value = b.icmp(IntCC::Eq, kind, value);
    let [apart, placed, other] = std::array::from_fn(|_| b.create_block());
    b.brif(is_value, found, &[word], apart, &[]);

    b.switch_to_block(apart);
    let place = b.iconst(Type::I32, i64::from(abi::LOOKUP_PLACE));
    let is_place = b.icmp(IntCC::Eq, kind, place);
    b.brif(is_place, placed, &[], other, &[]);
    b.switch_to_block(placed);
    let lies = b.load(MemKind::I64, word, abi::BITS_OFFSET as i32);
    b.jump(found, &[lies]);
    b.switch_to_block(other);
    called(b, kind, word);
    b.switch_to_block(found);
    at
}

fn emit_find(b: &mut FunctionBuilder<'_>, calls: Option<&Calls>) {
    let entry = b.create_entry_block();
    let p = b.block_params(entry).to_vec();
    let (ctx, regs, dst, on, name, scratch) = (p[0], p[1], p[2], p[3], p[4], p[5]);
    let miss = b.create_block();
    let object = word_at(b, regs, on);
    let ready = b.create_block();
    let head = b.append_block_param(ready, Type::I64);
    let bits = b.append_block_param(ready, Type::I64);
    let at = locate(b, ctx, object, name, miss, |b, kind, word| {
        let Some(calls) = calls else { return b.jump(miss, &[]) };
        let getter = b.iconst(Type::I32, i64::from(abi::LOOKUP_GETTER));
        let is_getter = b.icmp(IntCC::Eq, kind, getter);
        b.guard(is_getter, miss);
        let status = calls.call(b, (ctx, regs, scratch), word, object, None, miss);
        passes(b, status);
        // The result moves out of the register of the call.
        let at = word_at(b, regs, scratch);
        let result = abi::WORD_BYTES as i32;
        let (head, bits) = (b.load_halves(at, result), b.load(MemKind::I64, at, result + abi::BITS_OFFSET as i32));
        direct::empty(b, at, result);
        b.jump(ready, &[head, bits]);
    });
    borrowed::present(b, at, miss);
    let tag = borrowed::tag(b, at);
    if calls.is_none() {
        // With no clear service, leave the last owner to the original read.
        let vacant = b.create_block();
        let to = word_at(b, regs, dst);
        direct::vacate(b, to, vacant, miss);
        b.switch_to_block(vacant);
    }
    // The destination may be the receiver's last owner. Keep its field
    // before releasing it, then finish exactly as for a getter result.
    let (held, value) = words::retained(b, at, tag);
    b.jump(ready, &[held, value]);
    b.switch_to_block(ready);
    let to = word_at(b, regs, dst);
    if let Some(calls) = calls { direct::release(b, calls.clear, ctx, regs, dst, to); }
    b.store_halves(to, head, 0);
    b.store(MemKind::I64, to, bits, abi::BITS_OFFSET as i32);
    let read = b.iconst(Type::I32, DONE);
    b.ret(&[read]);
    b.switch_to_block(miss);
    let missed = b.iconst(Type::I32, MISSED);
    b.ret(&[missed]);
}

#[cfg(all(test, target_pointer_width = "64"))]
mod tests {
    use super::*;
    use lumen_codegen::interp::{run, BufferEnv};

    const STACK: usize = 64;
    const COUNTER: usize = 512;
    const REGS: usize = 576;
    const BOX: usize = 640;
    const VIEW: usize = 704;
    const SLOTS: usize = 832;
    const OTHER: usize = 896;
    const RECORDS: usize = 960;
    const COUNT: u64 = 4;
    const SHAPE: u64 = 0x1230;
    const NAME: u32 = 9;

    fn put(mem: &mut [u8], at: usize, value: u64) { mem[at..at + 8].copy_from_slice(&value.to_le_bytes()); }
    fn put32(mem: &mut [u8], at: usize, value: u32) { mem[at..at + 4].copy_from_slice(&value.to_le_bytes()); }
    fn get(mem: &[u8], at: usize) -> u64 { u64::from_le_bytes(mem[at..at + 8].try_into().unwrap()) }
    fn record() -> usize { RECORDS + 64 * abi::Lookup::index(SHAPE, abi::Lookup::key(NAME, 0), COUNT - 1) as usize }

    /// An object with two fields in register 1 and a record of `kind` for its shape.
    fn memory(kind: u32, value: abi::Word) -> Vec<u8> {
        let mut m = vec![0; RECORDS + 64 * COUNT as usize];
        put(&mut m, 0, STACK as u64);
        put(&mut m, STACK + offset_of!(abi::CallStack, lookups), RECORDS as u64);
        put(&mut m, STACK + offset_of!(abi::CallStack, lookup_mask), COUNT - 1);
        put(&mut m, STACK + offset_of!(abi::CallStack, changes), COUNTER as u64);
        put32(&mut m, COUNTER, 5);
        put32(&mut m, REGS, abi::INT);
        put(&mut m, REGS + 8, 77);
        put32(&mut m, REGS + 16, abi::REF);
        put(&mut m, REGS + 24, BOX as u64);
        put32(&mut m, BOX + abi::STRONG_OFFSET as usize, 2);
        put32(&mut m, OTHER + abi::STRONG_OFFSET as usize, 3);
        put(&mut m, BOX + abi::VIEW_OFFSET as usize, VIEW as u64);
        put(&mut m, VIEW + offset_of!(abi::Direct, shape), SHAPE);
        put(&mut m, VIEW + offset_of!(abi::Direct, proto), 0x40);
        put(&mut m, VIEW + offset_of!(abi::Direct, slots), SLOTS as u64);
        put32(&mut m, SLOTS + 16, abi::INT);
        put(&mut m, SLOTS + 24, 42);
        let r = record();
        put(&mut m, r + offset_of!(abi::Lookup, shape), SHAPE);
        put(&mut m, r + offset_of!(abi::Lookup, key), u64::from(NAME));
        put(&mut m, r + offset_of!(abi::Lookup, proto), 0x40);
        put32(&mut m, r + offset_of!(abi::Lookup, changes), 5);
        put32(&mut m, r + offset_of!(abi::Lookup, kind), kind);
        put32(&mut m, r + offset_of!(abi::Lookup, value), value.tag);
        put(&mut m, r + offset_of!(abi::Lookup, value) + abi::BITS_OFFSET as usize, value.bits);
        m
    }

    fn find(mem: Vec<u8>, dst: u64) -> (u64, Vec<u8>) {
        let mut f = Function::new("find", signature());
        let mut b = FunctionBuilder::new(&mut f);
        emit_find(&mut b, None);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let mut env = BufferEnv { mem };
        let result = run(&f, &mut env, &[0, REGS as u64, dst, 1, u64::from(NAME), 2]).unwrap()[0];
        (result, env.mem)
    }

    #[test]
    fn an_accessor_is_given_while_it_is_what_is_called() {
        const CALLEES: usize = 1216;
        const SEEN: usize = 1344;
        let accessor = |mem: Vec<u8>, setter: bool| {
            let mut f = Function::new("accessor", Signature::new(vec![Type::I64, Type::I64, Type::I32, Type::I32, Type::I32], vec![Type::I32]));
            let mut b = FunctionBuilder::new(&mut f);
            emit_accessor(&mut b, setter);
            b.finish();
            lumen_codegen::verify::verify(&f).unwrap();
            let mut env = BufferEnv { mem };
            let result = run(&f, &mut env, &[0, REGS as u64, 0, 1, u64::from(NAME)]).unwrap()[0];
            (result, env.mem)
        };
        let make = |kind: u32| {
            let mut m = memory(kind, reference());
            m.resize(SEEN + std::mem::size_of::<abi::Direct>(), 0);
            put(&mut m, STACK + offset_of!(abi::CallStack, callees), CALLEES as u64);
            put32(&mut m, CALLEES + std::mem::size_of::<abi::Callee>() + offset_of!(abi::Callee, passes), 1);
            put(&mut m, OTHER + abi::VIEW_OFFSET as usize, SEEN as u64);
            put(&mut m, SEEN + offset_of!(abi::Direct, length), abi::closure_marker(1, 0));
            m
        };
        let (found, m) = accessor(make(abi::LOOKUP_GETTER), false);
        assert_eq!((found, get(&m, REGS) as u32, get(&m, REGS + 8)), (1, abi::REF, OTHER as u64));
        assert_eq!(get(&m, OTHER + abi::STRONG_OFFSET as usize) as u32, 4);
        let plain = make(abi::LOOKUP_VALUE);
        assert_eq!(accessor(plain.clone(), false), (0, plain));
        for (at, value) in [
            (COUNTER, 6), (VIEW + offset_of!(abi::Direct, proto), 1), (REGS, abi::REF), (REGS + 16, abi::INT),
            (CALLEES + std::mem::size_of::<abi::Callee>() + offset_of!(abi::Callee, passes), 0), (SEEN + offset_of!(abi::Direct, length), 0),
        ] {
            let mut m = make(abi::LOOKUP_GETTER);
            put32(&mut m, at, value);
            assert_eq!(accessor(m.clone(), false), (0, m), "{at}");
        }
        // What reads call is not what stores call.
        let getter = make(abi::LOOKUP_GETTER);
        assert_eq!(accessor(getter.clone(), true), (0, getter));
    }

    #[test]
    fn a_store_without_calls_changes_nothing() {
        let before = memory(abi::LOOKUP_SETTER, reference());
        assert_eq!(store(before.clone()), (0, before));
        let before = stores(memory(abi::LOOKUP_SETTER, reference()));
        assert_eq!(store(before.clone()), (0, before));
    }

    /// The store of register 0 without setters to call, with register 2 for what was there.
    fn store(mem: Vec<u8>) -> (u64, Vec<u8>) {
        let mut f = Function::new("put", signature());
        let mut b = FunctionBuilder::new(&mut f);
        let clear = b.func.import_function(Signature::new(vec![Type::I64, Type::I64, Type::I32, Type::I32, Type::I32, Type::I32], vec![Type::I32]), 1);
        emit_put(&mut b, None, clear);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let mut env = BufferEnv { mem };
        let result = run(&f, &mut env, &[0, REGS as u64, 0, 1, u64::from(NAME), 2]).unwrap()[0];
        (result, env.mem)
    }

    /// The record of `m` for stores instead.
    fn stores(mut m: Vec<u8>) -> Vec<u8> {
        let from = record();
        let moved = m[from..from + 64].to_vec();
        m[from..from + 64].fill(0);
        let to = RECORDS + 64 * abi::Lookup::index(SHAPE, u64::from(NAME) | abi::Lookup::STORES, COUNT - 1) as usize;
        m[to..to + 64].copy_from_slice(&moved);
        put(&mut m, to + offset_of!(abi::Lookup, key), u64::from(NAME) | abi::Lookup::STORES);
        m
    }

    #[test]
    fn a_place_is_read_and_replaced_where_it_is() {
        let place = slot(SLOTS as u64 + 16);
        let (read, m) = find(memory(abi::LOOKUP_PLACE, place), 0);
        assert_eq!((read, get(&m, REGS) as u32, get(&m, REGS + 8)), (1, abi::INT, 42));
        // What reads know is not for stores.
        let before = memory(abi::LOOKUP_PLACE, place);
        assert_eq!(store(before.clone()), (0, before));
        let mut m = stores(memory(abi::LOOKUP_PLACE, place));
        put32(&mut m, SLOTS + 16, abi::REF);
        put(&mut m, SLOTS + 24, OTHER as u64);
        let held = |m: &[u8]| get(m, OTHER + abi::STRONG_OFFSET as usize) as u32;
        let before = held(&m);
        let (stored, m) = store(m);
        assert_eq!((stored, get(&m, SLOTS + 16) as u32, get(&m, SLOTS + 24)), (1, abi::INT, 77));
        assert_eq!((held(&m), get(&m, REGS + 32), get(&m, REGS + 40)), (before - 1, 0, 0));
        let mut stale = stores(memory(abi::LOOKUP_PLACE, place));
        put32(&mut stale, COUNTER, 6);
        assert_eq!(store(stale.clone()), (0, stale));
    }

    fn slot(n: u64) -> abi::Word { abi::Word { tag: abi::NIL, aux: 0, bits: n } }
    fn reference() -> abi::Word { abi::Word { tag: abi::REF, aux: 0, bits: OTHER as u64 } }

    #[test]
    fn a_slot_an_inherited_value_and_an_absent_field_are_read() {
        let (read, m) = find(memory(abi::LOOKUP_SLOT, slot(1)), 0);
        assert_eq!((read, get(&m, REGS) as u32, get(&m, REGS + 8)), (1, abi::INT, 42));
        let (read, m) = find(memory(abi::LOOKUP_VALUE, abi::Word::NIL), 0);
        assert_eq!((read, get(&m, REGS) as u32), (1, abi::NIL));
        let (read, m) = find(memory(abi::LOOKUP_VALUE, reference()), 0);
        assert_eq!((read, get(&m, REGS) as u32, get(&m, REGS + 8)), (1, abi::REF, OTHER as u64));
        assert_eq!(get(&m, OTHER + abi::STRONG_OFFSET as usize) as u32, 4);
        // Over the object itself, which has another owner.
        let (read, m) = find(memory(abi::LOOKUP_SLOT, slot(1)), 1);
        assert_eq!((read, get(&m, REGS + 24), get(&m, BOX + abi::STRONG_OFFSET as usize) as u32), (1, 42, 1));
    }

    #[test]
    fn a_shared_lookup_can_replace_the_last_owner_of_the_receiver() {
        use lumen_codegen::{interp::Env, ExtFunc};
        struct Heap(BufferEnv);
        impl Env for Heap {
            fn load(&mut self, at: u64, bytes: u32) -> u64 { self.0.load(at, bytes) }
            fn store(&mut self, at: u64, bytes: u32, value: u64) { self.0.store(at, bytes, value); }
            fn call(&mut self, func: &ExtFunc, _: &Signature, args: &[u64]) -> Result<Vec<u64>, u32> {
                assert_eq!(func.id, 1);
                assert_eq!(args, &[0, REGS as u64, 1, 0, 0, 0]);
                let m = &mut self.0.mem;
                assert_eq!(get(m, REGS + 24), BOX as u64);
                // Its child must already have the new owner before this one goes away.
                let count = OTHER + abi::STRONG_OFFSET as usize;
                assert_eq!(get(m, count) as u32, 4);
                put32(m, count, 3);
                m[SLOTS..SLOTS + 32].fill(0);
                m[REGS + 16..REGS + 32].fill(0);
                Ok(vec![0])
            }
            fn call_indirect(&mut self, _: &Signature, _: u64, _: &[u64]) -> Result<Vec<u64>, u32> { unreachable!() }
        }
        let mut f = Function::new("find", signature());
        let mut b = FunctionBuilder::new(&mut f);
        let clear = b.func.import_function(signature(), 1);
        let helper = b.func.import_function(direct::signature(), 2);
        emit_find(&mut b, Some(&Calls { helper, clear, site: 1 }));
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let mut mem = memory(abi::LOOKUP_SLOT, slot(1));
        put32(&mut mem, BOX + abi::STRONG_OFFSET as usize, 1);
        put32(&mut mem, SLOTS + 16, abi::REF);
        put(&mut mem, SLOTS + 24, OTHER as u64);
        let mut heap = Heap(BufferEnv { mem });
        assert_eq!(run(&f, &mut heap, &[0, REGS as u64, 1, 1, u64::from(NAME), 2]).unwrap(), [1]);
        let m = &heap.0.mem;
        assert_eq!((get(m, REGS + 16) as u32, get(m, REGS + 24)), (abi::REF, OTHER as u64));
        assert_eq!((get(m, SLOTS + 24), get(m, OTHER + abi::STRONG_OFFSET as usize) as u32), (0, 3));
    }

    #[test]
    fn a_record_is_read_at_its_own_address() {
        let mut m = memory(abi::LOOKUP_SLOT, slot(1));
        m.resize(2048, 0);
        // The object moves to where its fields fit behind it. Its view names another shape.
        const RECORD: usize = 1536;
        put(&mut m, REGS + 24, RECORD as u64);
        put32(&mut m, RECORD + abi::STRONG_OFFSET as usize, 2);
        put(&mut m, RECORD + abi::VIEW_OFFSET as usize, VIEW as u64);
        put(&mut m, VIEW + offset_of!(abi::Direct, shape), 0x7770);
        put(&mut m, RECORD + abi::RECORD_SHAPE as usize, SHAPE);
        put32(&mut m, RECORD + abi::RECORD_FIELDS as usize + 16, abi::INT);
        put(&mut m, RECORD + abi::RECORD_FIELDS as usize + 24, 43);
        let (read, m) = find(m, 0);
        assert_eq!((read, get(&m, REGS) as u32, get(&m, REGS + 8)), (1, abi::INT, 43));
    }

    #[test]
    fn anything_else_changes_nothing() {
        let unchanged = |m: Vec<u8>, dst: u64, why: &str| assert_eq!(find(m.clone(), dst), (0, m), "{why}");
        unchanged(memory(abi::LOOKUP_GETTER, reference()), 0, "a getter");
        let lookup = |f: usize| record() + f;
        for (at, value) in [
            (COUNTER, 6), (REGS + 16, abi::INT), (VIEW + offset_of!(abi::Direct, proto), 1),
            (VIEW + offset_of!(abi::Direct, shape), 0), (lookup(offset_of!(abi::Lookup, key)), 8),
            (lookup(offset_of!(abi::Lookup, shape)), 0x1240), (STACK + offset_of!(abi::CallStack, lookups), 0),
            (STACK + offset_of!(abi::CallStack, rules), 1),
        ] {
            let mut m = memory(abi::LOOKUP_VALUE, abi::Word::NIL);
            put32(&mut m, at, value);
            unchanged(m, 0, &format!("a change at {at}"));
        }
        let mut m = memory(abi::LOOKUP_SLOT, slot(1));
        put32(&mut m, SLOTS + 16, abi::HOLE);
        unchanged(m, 0, "a hole");
        // The last owner of an object lets go of it in the service.
        let mut m = memory(abi::LOOKUP_SLOT, slot(1));
        put32(&mut m, BOX + abi::STRONG_OFFSET as usize, 1);
        unchanged(m, 1, "the last owner");
    }
}
