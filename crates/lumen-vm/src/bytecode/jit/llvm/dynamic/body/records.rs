//! Making a record that the program writes with its names or a short list, without the runtime: a free slot of the heap
//! gets the image that the runtime keeps of one like it (see [`abi::CallStack::literals`]), and then its own values.
use super::{abi, borrowed, direct, ir, words, Bin, Block, Const, ConvOp, Function, FunctionBuilder, IntCC, Lower, MemKind, Op, Refs, Rules, Service, Type, Value};
use super::super::{births, image};
use lumen_codegen::{FuncRef, Signature};
use std::collections::BTreeSet;
use std::mem::{offset_of, size_of};

const RECORD: u32 = super::super::helpers::RECORD;
const LISTS: u32 = super::super::helpers::LISTS;
const INSTANCES: u32 = super::super::helpers::INSTANCES;
const EMPTY: u32 = super::super::helpers::EMPTY;
/// The most values: those that have room in a slot of the heap.
const MOST: usize = abi::SHORT_LIST as usize;
/// How many instructions before the record are searched for its names.
const NEAR: usize = 200;

/// `(context, registers, destination, first pair or element, number of the names)`. Answers 1, or 0 with nothing
/// changed.
fn signature() -> Signature {
    use Type::{I32, I64};
    Signature::new(vec![I64, I64, I32, I32, I32], vec![I32])
}

/// The constant that the register `r` was set to last before the instruction at `pc`, in the order of the code, and
/// where that was.
fn text_at(f: &ir::Function, pc: usize, r: usize) -> Option<(&Const, usize)> {
    for (at, i) in f.code[..pc].iter().enumerate().rev().take(NEAR) {
        if let Op::Const { dst, value } = &i.op { if *dst == r { return Some((value, at)).filter(|(v, _)| matches!(v, Const::Text(_))); } }
        let mut written = false;
        i.op.visit(&mut |x, writes| written |= writes && x == r);
        if written { return None; }
    }
    None
}

/// A literal that takes its values out of machine registers.
#[derive(Clone)]
pub(super) struct Literal {
    /// The registers of the names and values, which nothing reads any more.
    pub items: Vec<u32>,
    /// Whether every second one of them, from the first on, is a name.
    pub named: bool,
    /// Whether these hold the names for sure.
    pub proven: bool,
}

/// The literal at an instruction, where it can be made that way. `entered` says where control can come from elsewhere.
pub(super) fn literal(f: &ir::Function, ends: &ir::live::Ends, rules: Rules, entered: &BTreeSet<usize>, pc: usize) -> Option<Literal> {
    let (items, named, proto) = match &f.code[pc].op {
        Op::New { kind: abi::OBJECT, items, .. } => (items, true, None),
        Op::New { kind: abi::LIST | abi::TUPLE, items, .. } => (items, false, None),
        Op::NewInstance { proto, items, .. } => (items, true, Some(*proto)),
        _ => return None,
    };
    let count = if named { items.len() / 2 } else { items.len() };
    let apart = items.iter().chain(&proto).collect::<BTreeSet<_>>().len() == items.len() + usize::from(proto.is_some());
    if count == 0 || count > MOST || !apart || named && rules.has(Rules::NIL_REMOVES) || !items.iter().all(|&r| ends.ends(pc, r)) { return None; }
    let mut proven = true;
    if named {
        for pair in items.chunks_exact(2) {
            let (_, at) = text_at(f, pc, pair[0])?;
            proven &= entered.range(at + 1..=pc).next().is_none();
        }
    }
    Some(Literal { items: items.iter().map(|&r| r as u32).collect(), named, proven })
}

impl Lower<'_, '_, '_> {
    /// [`text_at`] the current instruction. Control can come from elsewhere, so this has to be checked where it matters.
    pub(super) fn text_before(&self, r: usize) -> Option<&Const> { text_at(self.f, self.pc, r).map(|(name, _)| name) }

    /// `dst =` the record of the pairs of names and values in the registers `items`, which follow each other.
    pub(super) fn new_record(&mut self, dst: u32, items: &[usize]) -> Result<(), String> {
        let (first, count) = (super::first(items), items.len() / 2);
        if self.passing.literal.is_some() { return self.new_apart(dst, None, items, abi::OBJECT); }
        let names: Option<Vec<Const>> = if self.cold() || count > MOST { None } else { items.chunks_exact(2).map(|pair| self.text_before(pair[0]).cloned()).collect() };
        let Some(names) = names else { return self.call(Service::New, dst, first, count as u32, abi::OBJECT) };
        let keys: Vec<u32> = names.iter().map(|name| self.build.pool.add(name)).collect();
        if keys.is_empty() { return self.record_of(dst, first, &keys); }
        // The registers hold other names only where control came another way than it seems.
        let other = self.b.create_block();
        for (i, (name, &key)) in names.iter().zip(&keys).enumerate() {
            let r = first + 2 * i as u32;
            self.holds_text(r, name, key, other);
        }
        self.record_of(dst, first, &keys)?;
        self.or(other, |l| l.call(Service::New, dst, first, count as u32, abi::OBJECT))
    }

    /// Go on where the register `r` holds the text `name`, which is the constant `key`.
    pub(super) fn holds_text(&mut self, r: u32, name: &Const, key: u32, other: Block) {
        let held = (self.head(r), self.bits(MemKind::I64, r));
        self.is_name(held, name, key, other);
    }

    fn is_name(&mut self, (held, held_bits): (Value, Value), name: &Const, key: u32, other: Block) {
        let (head, bits) = self.text_word(name, key);
        let tests = [self.b.icmp(IntCC::Eq, held, head), self.b.icmp(IntCC::Eq, held_bits, bits)];
        let same = self.all(&tests);
        self.check(same, other);
    }

    /// The two halves of the text `name`, which is the constant `key`.
    pub(super) fn text_word(&mut self, name: &Const, key: u32) -> (Value, Value) {
        match image::inline_text(&self.build.sets, name, key) {
            Some(word) => (self.b.iconst(Type::I64, (u64::from(word.aux) << 32 | u64::from(word.tag)) as i64), self.b.iconst(Type::I64, word.bits as i64)),
            None => {
                let at = borrowed::constant_at(&mut self.b, self.ctx, key);
                (self.b.load_halves(at, abi::TAG_OFFSET as i32), self.b.load(MemKind::I64, at, abi::BITS_OFFSET as i32))
            }
        }
    }

    /// `dst =` a literal of the kind `kind` whose names and values are what [`Self::passing`] has, or else in the
    /// registers `items`, which are NIL or without an owner after. The object comes without values from a helper, and
    /// these go into it from here.
    fn new_apart(&mut self, dst: u32, proto: Option<u32>, items: &[usize], kind: u32) -> Result<(), String> {
        let mut passing = std::mem::take(&mut self.passing);
        let literal = passing.literal.take().ok_or("no literal")?;
        let known = self.known.clone();
        let word = |l: &mut Self, r: u32| passing.word(r).unwrap_or_else(|| (l.head(r), l.bits(MemKind::I64, r)));
        let other = self.b.create_block();
        let (step, like) = match (literal.named, proto) { (false, _) => (1, Like::List), (true, None) => (2, Like::Record), (true, Some(_)) => (2, Like::Instance) };
        let count = items.len() / step;
        let mut marks = match like { Like::List => vec![u32::MAX, u32::MAX - kind, count as u32, 0], Like::Record => vec![], Like::Instance => vec![u32::MAX; 2] };
        if literal.named {
            for pair in items.chunks_exact(2) {
                let name = self.text_before(pair[0]).cloned().ok_or("a literal without a name")?;
                let key = self.build.pool.add(&name);
                if !literal.proven {
                    let held = word(self, pair[0] as u32);
                    self.is_name(held, &name, key, other);
                }
                marks.push(key);
            }
        }
        let number = self.build.literal(&marks);
        let flags = kind | abi::TAKES_ITEMS | number.map_or(0, |n| (n + 1) << abi::LITERAL_SHIFT);
        let service = |l: &mut Self, passing| {
            l.settle(passing)?;
            l.call(Service::New, dst, super::first(items), count as u32, flags)
        };
        if let Some(number) = number {
            use Type::{I32, I64};
            let id = EMPTY + like as u32;
            let helper = self.build.reference(&mut self.b, &mut self.refs, id, Signature::new(vec![I64, I32, I64], vec![I64]), |build, sig| {
                let mut f = Function::new("empty_record", sig.clone());
                let mut b = FunctionBuilder::new(&mut f);
                emit_empty(&mut b, like);
                b.finish();
                build.module.define_local(id, &f, &[0], &[], 0, true)
            })?;
            let more = match (like, proto) {
                (Like::Instance, Some(proto)) => word(self, proto).1,
                _ => self.b.iconst(Type::I64, count as i64),
            };
            let args = [self.ctx, self.int(number), more];
            let slot = self.b.call_fn(helper, &args)[0];
            let zero = self.b.iconst(Type::I64, 0);
            let made = self.b.icmp(IntCC::Ne, slot, zero);
            self.check(made, other);
            // Nothing fails from here on. The object is complete before what the register held goes.
            for (i, &r) in items.iter().skip(step - 1).step_by(step).enumerate() {
                let r = r as u32;
                let (head, bits) = word(self, r);
                let at = (abi::RECORD_FIELDS + i as u32 * abi::WORD_BYTES) as i32;
                self.b.store_halves(slot, head, at + abi::TAG_OFFSET as i32);
                self.b.store(MemKind::I64, slot, bits, at + abi::BITS_OFFSET as i32);
                if passing.word(r).is_none() && !self.known_plain(r) {
                    self.put_word(r, zero, zero);
                    self.known.insert(r, abi::NIL);
                }
            }
            self.replace(dst)?;
            let tag = self.int(abi::REF);
            self.put(dst, tag, MemKind::I64, slot);
            self.or(other, |l| service(l, passing))?;
        } else {
            // Without a check of the names nothing goes to the other block.
            self.b.jump(other, &[]);
            self.b.switch_to_block(other);
            service(self, passing)?;
        }
        // Only these registers have changed.
        self.known = known;
        for &r in items { self.known.remove(&(r as u32)); }
        self.known.remove(&dst);
        Ok(())
    }

    /// `dst =` the record of as many pairs from the register `first` on as there are `keys`, the constants that the
    /// names in the registers are.
    pub(super) fn record_of(&mut self, dst: u32, first: u32, keys: &[u32]) -> Result<(), String> {
        self.record_like(dst, first, keys.len(), keys)
    }

    /// `dst =` a new record with room for `room` fields.
    pub(super) fn sized_record(&mut self, dst: u32, room: u32) -> Result<(), String> {
        if room == 0 || room as usize > MOST { return self.call(Service::New, dst, room, 0, abi::OBJECT); }
        // No constant has that index, so these are the names of nothing else.
        self.record_like(dst, room, 0, &[u32::MAX, room])
    }

    /// `dst =` the record of `count` pairs from the register `first` on that looks like others with these `marks`.
    /// Without pairs `first` is how many fields it has room for.
    fn record_like(&mut self, dst: u32, first: u32, count: usize, marks: &[u32]) -> Result<(), String> {
        let number = if self.cold() || count > MOST || self.rules.has(Rules::NIL_REMOVES) { None } else { self.build.literal(marks) };
        let Some(number) = number else { return self.call(Service::New, dst, first, count as u32, abi::OBJECT) };
        self.made_like(dst, first, count, number, RECORD + count as u32, Values::Pairs, abi::OBJECT)
    }

    /// `dst =` a new object with the prototype in the register `proto` and the pairs `items` behind it.
    pub(super) fn new_instance(&mut self, dst: u32, proto: u32, items: &[usize]) -> Result<(), String> {
        let (first, count) = (proto + 1, items.len() / 2);
        if self.passing.literal.is_some() { return self.new_apart(dst, Some(proto), items, abi::OBJECT | abi::INHERITS); }
        let names: Option<Vec<Const>> = if self.cold() || count > MOST || self.rules.has(Rules::NIL_REMOVES) { None }
            else { items.chunks_exact(2).map(|pair| self.text_before(pair[0]).cloned()).collect() };
        let marks = names.map(|names| [u32::MAX, u32::MAX].into_iter().chain(names.iter().map(|name| self.build.pool.add(name))).collect::<Vec<_>>());
        let Some(number) = marks.and_then(|marks| self.build.literal(&marks)) else {
            return self.call(Service::New, dst, first, count as u32, abi::OBJECT | abi::INHERITS);
        };
        self.made_like(dst, first, count, number, INSTANCES + count as u32, Values::Instance, abi::OBJECT | abi::INHERITS)
    }

    /// `dst =` a new object without fields that inherits from what the register `proto` holds, when anything can.
    pub(super) fn inheriting(&mut self, dst: u32, proto: u32) -> Result<(), String> {
        // Places of a program have prototypes of their own, so each has its own image. No names have these marks.
        let number = self.build.literal(&[u32::MAX, u32::MAX, u32::MAX, self.unit, self.pc as u32]);
        let flags = abi::OBJECT | abi::INHERITS;
        let Some(number) = number else { return self.call(Service::New, dst, proto + 1, 0, flags) };
        self.made_like(dst, proto + 1, 0, number, INSTANCES, Values::Instance, flags)
    }

    /// `dst =` a list or tuple of the elements in the registers `items`, which follow each other. Without any it has
    /// room for `room`.
    pub(super) fn new_list(&mut self, dst: u32, kind: u32, items: &[usize], room: u32) -> Result<(), String> {
        let count = items.len();
        if self.passing.literal.is_some() { return self.new_apart(dst, None, items, kind); }
        let first = if count == 0 { room } else { super::first(items) };
        let takes = count != 0 && items.iter().all(|&i| self.ends.ends(self.pc, i));
        let flag = if takes { abi::TAKES_ITEMS } else { 0 };
        let number = if self.cold() || count.max(room as usize) > MOST { None } else { self.build.literal(&[u32::MAX, u32::MAX - kind, count as u32, room]) };
        let Some(number) = number else { return self.call(Service::New, dst, first, count as u32, kind | flag) };
        let (id, values) = if takes { (LISTS + (MOST + 1 + count) as u32, Values::Taken) } else { (LISTS + count as u32, Values::Copied) };
        self.made_like(dst, first, count, number, id, values, kind | flag)
    }

    /// `dst =` what is like the image `number` with `count` values of its own, made by the helper `id` or else by the
    /// service, which keeps the image then.
    #[allow(clippy::too_many_arguments)]
    fn made_like(&mut self, dst: u32, first: u32, count: usize, number: u32, id: u32, values: Values, kind: u32) -> Result<(), String> {
        let helper = self.build.reference(&mut self.b, &mut self.refs, id, signature(), |build, sig| {
            let mut f = Function::new("record", sig.clone());
            let mut b = FunctionBuilder::new(&mut f);
            let clear = build.service(&mut b, &mut Refs::new(), Service::Clear)?;
            emit_record(&mut b, clear, count, values);
            b.finish();
            build.module.define_local(id, &f, &[0, 1], &[], 0, true)
        })?;
        let args = [self.ctx, self.base, self.int(dst), self.int(first), self.int(number)];
        let made = self.b.call_fn(helper, &args)[0];
        let mut known = self.known.clone();
        let other = self.b.create_block();
        self.check(made, other);
        self.or(other, |l| l.call(Service::New, dst, first, count as u32, kind | (number + 1) << abi::LITERAL_SHIFT))?;
        // Only these registers have changed.
        if values == Values::Taken { known.extend((first..first + count as u32).map(|r| (r, abi::NIL))); }
        known.remove(&dst);
        self.known = known;
        Ok(())
    }
}

/// How the values lie in the registers.
#[derive(Clone, Copy, PartialEq)]
enum Values {
    /// Each behind its name.
    Pairs,
    /// The same with the prototype before the first name.
    Instance,
    Copied,
    /// The registers are NIL after that.
    Taken,
}

/// What an image is of.
#[derive(Clone, Copy, PartialEq)]
enum Like {
    Record,
    /// With a prototype.
    Instance,
    List,
}

/// `(context, number of the names, bits of the prototype or number of the values)`. Answers with an object without
/// values, whose only owner the caller is, or zero with nothing changed.
fn emit_empty(b: &mut FunctionBuilder<'_>, like: Like) {
    let entry = b.create_entry_block();
    let p = b.block_params(entry).to_vec();
    let miss = b.create_block();
    let slot = empty(b, p[0], p[1], like, p[2], miss);
    b.ret(&[slot]);
    b.switch_to_block(miss);
    let none = b.iconst(Type::I64, 0);
    b.ret(&[none]);
}

/// How [`abi::Direct::proto`] names the prototype in the word at `at`, which is an object or null.
fn prototype(b: &mut FunctionBuilder<'_>, at: Value, miss: Block) -> Value {
    let (other, named) = (b.create_block(), b.create_block());
    let key = b.append_block_param(named, Type::I64);
    let (tag, bits) = (borrowed::tag(b, at), b.load(MemKind::I64, at, abi::BITS_OFFSET as i32));
    let reference = b.iconst(Type::I32, i64::from(abi::REF));
    let object = b.icmp(IntCC::Eq, tag, reference);
    b.brif(object, named, &[bits], other, &[]);
    b.switch_to_block(other);
    let null = b.iconst(Type::I32, i64::from(abi::NULL));
    let null = b.icmp(IntCC::Eq, tag, null);
    b.guard(null, miss);
    let none = b.iconst(Type::I64, abi::NO_METHODS as i64);
    b.jump(named, &[none]);
    b.switch_to_block(named);
    key
}

/// An object that looks like the image `number`, without its values. `more` names the prototype it has to have, or is
/// how many elements a list gets.
fn empty(b: &mut FunctionBuilder<'_>, ctx: Value, number: Value, like: Like, more: Value, miss: Block) -> Value {
    let field = |offset: usize| offset as i32;
    let stack = b.load(MemKind::I64, ctx, 0);
    let kept = b.load(MemKind::I64, stack, field(offset_of!(abi::CallStack, literal_count)));
    let number = b.convert(ConvOp::Uext, Type::I64, number);
    let inside = b.icmp(IntCC::Ult, number, kept);
    b.guard(inside, miss);
    let records = b.load(MemKind::I64, stack, field(offset_of!(abi::CallStack, literals)));
    let record = b.scaled_addr(records, number, size_of::<abi::Birth>() as i64);
    let image = b.load(MemKind::I64, record, field(offset_of!(abi::Birth, image)));
    let zero = b.iconst(Type::I64, 0);
    let any = b.icmp(IntCC::Ne, image, zero);
    b.guard(any, miss);
    let (new, made) = (b.create_block(), b.create_block());
    let slot = b.append_block_param(made, Type::I64);
    let shape = b.load(MemKind::I64, record, field(offset_of!(abi::Birth, shape)));
    if like != Like::List {
        let proto = if like == Like::Instance {
            let kept = b.load(MemKind::I64, record, field(offset_of!(abi::Birth, proto)));
            let same = b.icmp(IntCC::Eq, more, kept);
            b.guard(same, miss);
            more
        } else {
            // As `abi::Direct::proto` has it for an object without a prototype of its own.
            b.iconst(Type::I64, 1)
        };
        let shaped = b.icmp(IntCC::Ne, shape, zero);
        b.guard(shaped, new);
        let waited = births::again(b, shape, proto, new);
        b.jump(made, &[waited]);
        b.switch_to_block(new);
        let taken = births::take(b, record, miss);
        births::fill_record(b, record, taken, None);
        if like == Like::Instance {
            let none = b.iconst(Type::I64, abi::NO_METHODS as i64);
            let (owned, whole) = (b.create_block(), b.create_block());
            let inherits = b.icmp(IntCC::Ugt, more, none);
            b.brif(inherits, owned, &[], whole, &[]);
            b.switch_to_block(owned);
            let reference = b.iconst(Type::I32, i64::from(abi::REF));
            direct::retain(b, reference, more);
            b.jump(whole, &[]);
            b.switch_to_block(whole);
        }
        b.jump(made, &[taken]);
    } else {
        let waits = b.icmp(IntCC::Ne, shape, zero);
        b.guard(waits, new);
        let none = b.iconst(Type::I64, 1);
        let waited = births::again(b, shape, none, new);
        // All but the length is as in the image.
        b.store(MemKind::I64, waited, more, abi::LIST_ITEMS as i32 + abi::LIST_LENGTH_OFFSET);
        b.jump(made, &[waited]);
        b.switch_to_block(new);
        let taken = births::take(b, record, miss);
        births::fill_head(b, record, taken);
        // The elements lie in the slot, whose address no image has.
        let behind = b.iconst(Type::I64, i64::from(abi::RECORD_FIELDS));
        let data = b.binary(Bin::Iadd, taken, behind);
        b.store(MemKind::I64, taken, data, abi::LIST_ITEMS as i32);
        b.jump(made, &[taken]);
    }
    b.switch_to_block(made);
    slot
}

fn emit_record(b: &mut FunctionBuilder<'_>, clear: FuncRef, count: usize, values: Values) {
    let entry = b.create_entry_block();
    let p = b.block_params(entry).to_vec();
    let (ctx, regs, to, first, number) = (p[0], p[1], p[2], p[3], p[4]);
    let miss = b.create_block();
    let pairs = births::word_at(b, regs, first);
    let (like, more) = match values {
        Values::Pairs => (Like::Record, b.iconst(Type::I64, 0)),
        Values::Instance => {
            let before = b.iconst(Type::I64, i64::from(abi::WORD_BYTES));
            let at = b.binary(Bin::Isub, pairs, before);
            (Like::Instance, prototype(b, at, miss))
        }
        Values::Copied | Values::Taken => (Like::List, b.iconst(Type::I64, count as i64)),
    };
    let slot = empty(b, ctx, number, like, more, miss);

    // Nothing failed. The record is complete before what the register held goes, which can be a value.
    for i in 0..count as i64 {
        let from = b.iconst(Type::I64, if matches!(values, Values::Pairs | Values::Instance) { 2 * i + 1 } else { i } * i64::from(abi::WORD_BYTES));
        let from = b.binary(Bin::Iadd, pairs, from);
        let at = b.iconst(Type::I64, i64::from(abi::RECORD_FIELDS) + i * i64::from(abi::WORD_BYTES));
        let at = b.binary(Bin::Iadd, slot, at);
        if values == Values::Taken {
            words::give_into(b, from, at);
        } else {
            let tag = borrowed::tag(b, from);
            words::copy_into(b, from, tag, at);
        }
    }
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
    const HEAP: usize = 512;
    const HELD: usize = 576;
    const IMAGE: usize = 640;
    const RECORDS: usize = 1024;
    const SLOT: usize = 1536;
    const END: usize = 2560;
    /// Where the words past the head go, behind two values.
    const REST: usize = abi::RECORD_FIELDS as usize + 32;
    const NUMBER: u32 = 1;

    fn put(m: &mut [u8], at: usize, value: u64) { m[at..at + 8].copy_from_slice(&value.to_le_bytes()); }
    fn put32(m: &mut [u8], at: usize, value: u32) { m[at..at + 4].copy_from_slice(&value.to_le_bytes()); }
    fn get(m: &[u8], at: usize) -> u64 { u64::from_le_bytes(m[at..at + 8].try_into().unwrap()) }
    fn get32(m: &[u8], at: usize) -> u32 { u32::from_le_bytes(m[at..at + 4].try_into().unwrap()) }
    fn record() -> usize { RECORDS + NUMBER as usize * size_of::<abi::Birth>() }

    /// Two pairs from register 1 on, with a number and an object that has two owners, and one free slot.
    fn memory() -> Vec<u8> {
        let (words, first) = ((abi::Birth::HEAD + abi::Birth::LEAST) as usize, IMAGE + abi::Birth::WORDS as usize);
        assert!(first + words * 8 <= RECORDS && record() + size_of::<abi::Birth>() <= SLOT);
        let mut m = vec![0; END];
        put(&mut m, 0, STACK as u64);
        put(&mut m, STACK + offset_of!(abi::CallStack, literals), RECORDS as u64);
        put(&mut m, STACK + offset_of!(abi::CallStack, literal_count), 2);
        for (r, tag, bits) in [(2, abi::NUM, 1.5f64.to_bits()), (4, abi::REF, HELD as u64)] {
            put32(&mut m, REGS + r * 16, tag);
            put(&mut m, REGS + r * 16 + 8, bits);
        }
        put32(&mut m, HELD, 2);
        for (n, value) in [7, 9, SLOT as u64].into_iter().enumerate() { put(&mut m, HEAP + n * 8, value); }
        put(&mut m, SLOT + abi::VIEW_OFFSET as usize, 0x77);
        for n in 0..abi::Birth::MOVED as usize { put(&mut m, IMAGE + n * 8, u64::from(abi::VIEW_OFFSET) | (REST as u64) << 32); }
        for n in 0..words { put(&mut m, first + n * 8, n as u64 + 100); }
        put(&mut m, first, 1 | 1 << 32);
        for (offset, value) in [
            (offset_of!(abi::Birth, image), IMAGE), (offset_of!(abi::Birth, left), HEAP), (offset_of!(abi::Birth, due), HEAP + 8),
            (offset_of!(abi::Birth, free), HEAP + 16), (offset_of!(abi::Birth, most), 3),
        ] { put(&mut m, record() + offset, value as u64); }
        put32(&mut m, record() + offset_of!(abi::Birth, at), REST as u32);
        put32(&mut m, record() + offset_of!(abi::Birth, rest), abi::Birth::LEAST);
        m
    }

    fn make(mem: Vec<u8>, to: u64) -> (u64, Vec<u8>) { make_of(mem, to, 1, Values::Pairs) }

    fn make_of(mem: Vec<u8>, to: u64, first: u64, values: Values) -> (u64, Vec<u8>) {
        let mut f = Function::new("record", signature());
        let mut b = FunctionBuilder::new(&mut f);
        let clear = b.func.import_function(Signature::new(vec![Type::I64, Type::I64, Type::I32, Type::I32, Type::I32, Type::I32], vec![Type::I32]), 1);
        emit_record(&mut b, clear, 2, values);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let mut env = BufferEnv { mem };
        let made = run(&f, &mut env, &[0, REGS as u64, to, first, u64::from(NUMBER)]).unwrap()[0];
        (made, env.mem)
    }

    #[test]
    fn a_record_is_the_image_with_its_own_values() {
        // Also into the register of a value, which the record then holds.
        for to in [0, 4] {
            let (made, m) = make(memory(), to);
            assert_eq!(made, 1);
            assert_eq!((get(&m, HEAP), get(&m, HEAP + 16)), (6, 0x77));
            // The head says what it is, and there is no more behind the values.
            assert_eq!(get(&m, SLOT), 1 | 1 << 32);
            for n in 1..abi::Birth::HEAD as usize { assert_eq!(get(&m, SLOT + n * 8), n as u64 + 100); }
            assert_eq!(get(&m, SLOT + REST), 0);
            let values = SLOT + abi::RECORD_FIELDS as usize;
            assert_eq!((get32(&m, values), get(&m, values + 8)), (abi::NUM, 1.5f64.to_bits()));
            assert_eq!((get32(&m, values + 16), get(&m, values + 24)), (abi::REF, HELD as u64));
            assert_eq!(get32(&m, HELD), if to == 4 { 2 } else { 3 });
            let at = REGS + to as usize * 16;
            assert_eq!((get32(&m, at), get(&m, at + 8)), (abi::REF, SLOT as u64));
        }
    }

    #[test]
    fn an_instance_is_made_of_an_image_with_its_prototype() {
        // The object that register 4 holds is a value and, in register 2, the prototype of the pairs from register 3 on.
        let mut m = memory();
        put(&mut m, record() + offset_of!(abi::Birth, proto), HELD as u64);
        for (r, tag, bits) in [(2, abi::REF, HELD as u64), (6, abi::NUM, 2.5f64.to_bits())] {
            put32(&mut m, REGS + r * 16, tag);
            put(&mut m, REGS + r * 16 + 8, bits);
        }
        let (made, after) = make_of(m.clone(), 0, 3, Values::Instance);
        assert_eq!(made, 1);
        assert_eq!((get32(&after, HELD), get(&after, REGS + 8)), (4, SLOT as u64));
        let values = SLOT + abi::RECORD_FIELDS as usize;
        assert_eq!([8, 24].map(|at| get(&after, values + at)), [HELD as u64, 2.5f64.to_bits()]);

        put(&mut m, record() + offset_of!(abi::Birth, proto), SLOT as u64);
        assert_eq!(make_of(m.clone(), 0, 3, Values::Instance), (0, m));
    }

    #[test]
    fn an_object_without_values_is_the_image_alone() {
        let make = |mem: Vec<u8>, like: Like, more: u64| {
            let mut f = Function::new("empty", Signature::new(vec![Type::I64, Type::I32, Type::I64], vec![Type::I64]));
            let mut b = FunctionBuilder::new(&mut f);
            emit_empty(&mut b, like);
            b.finish();
            lumen_codegen::verify::verify(&f).unwrap();
            let mut env = BufferEnv { mem };
            let slot = run(&f, &mut env, &[0, u64::from(NUMBER), more]).unwrap()[0];
            (slot, env.mem)
        };
        let mut m = memory();
        put(&mut m, record() + offset_of!(abi::Birth, proto), HELD as u64);
        for (like, more, owners) in [(Like::Record, 2, 2), (Like::Instance, HELD as u64, 3), (Like::List, 2, 2)] {
            let (slot, after) = make(m.clone(), like, more);
            assert_eq!((slot, get(&after, SLOT), get32(&after, HELD)), (SLOT as u64, 1 | 1 << 32, owners));
            let items = abi::LIST_ITEMS as usize;
            for n in (1..abi::Birth::HEAD as usize).filter(|n| like != Like::List || n * 8 != items) { assert_eq!(get(&after, SLOT + n * 8), n as u64 + 100); }
            if like == Like::List { assert_eq!(get(&after, SLOT + items), (SLOT + abi::RECORD_FIELDS as usize) as u64); }
            // The values are left to the caller, and so are the registers.
            let values = SLOT + abi::RECORD_FIELDS as usize;
            assert_eq!(after[values..values + 32], m[values..values + 32]);
            assert_eq!(after[REGS..HEAP], m[REGS..HEAP]);
        }
        assert_eq!(make(m.clone(), Like::Instance, SLOT as u64), (0, m.clone()));
        put(&mut m, HEAP + 16, 0);
        assert_eq!(make(m.clone(), Like::Record, 2), (0, m));
    }

    #[test]
    fn a_literal_takes_values_that_nothing_reads_after_it() {
        use ir::Builder;
        let made = |rules: Rules, kind: u32, change: &dyn Fn(&mut Builder, usize), after: bool| {
            let mut b = Builder::new("f", 1);
            let (dst, items) = (b.reg(), b.regs(4));
            for (r, name) in [(items, "x"), (items + 2, "y")] {
                b.constant(r, Const::text(name));
                b.constant(r + 1, Const::Nil);
            }
            change(&mut b, items);
            b.emit(Op::New { dst, kind, items: (items..items + 4).collect() });
            if after { b.ret([dst, items + 3]) } else { b.ret([dst]) }
            let f = b.finish().unwrap();
            let pc = f.code.iter().position(|i| matches!(i.op, Op::New { .. })).unwrap();
            let entered = f.code.iter().filter_map(|i| i.op.target()).collect();
            literal(&f, &ir::live::Ends::of(&f), rules, &entered, pc).map(|l| (l.items, l.named, l.proven))
        };
        let plain = |_: &mut Builder, _| {};
        let (none, all) = (Rules::default(), vec![2, 3, 4, 5]);
        assert_eq!(made(none, abi::OBJECT, &plain, false), Some((all.clone(), true, true)));
        assert_eq!(made(none, abi::LIST, &plain, false), Some((all.clone(), false, true)));
        assert_eq!(made(none, abi::OBJECT, &plain, true), None);
        assert_eq!(made(none, abi::MAP, &plain, false), None);
        // A map without the names whose values are NIL is another object. A list has all of its elements.
        assert_eq!(made(Rules::NIL_REMOVES, abi::OBJECT, &plain, false), None);
        assert_eq!(made(Rules::NIL_REMOVES, abi::LIST, &plain, false), Some((all.clone(), false, true)));
        // Not a constant.
        assert_eq!(made(none, abi::OBJECT, &|b, items| b.copy(items, 0), false), None);
        // Control can come from elsewhere behind the first name, so that has to be looked at.
        let joined = |b: &mut Builder, items: usize| {
            let skip = b.label();
            b.branch(0, true, skip);
            b.constant(items + 1, Const::Bool(true));
            b.bind(skip);
        };
        assert_eq!(made(none, abi::OBJECT, &joined, false), Some((all, true, false)));
    }

    #[test]
    fn a_list_takes_its_elements_out_of_registers_that_end() {
        for values in [Values::Copied, Values::Taken] {
            let (made, m) = make_of(memory(), 0, 3, values);
            assert_eq!(made, 1);
            assert_eq!((get(&m, SLOT), get(&m, SLOT + abi::LIST_ITEMS as usize)), (1 | 1 << 32, (SLOT + abi::RECORD_FIELDS as usize) as u64));
            for n in (1..abi::Birth::HEAD as usize).filter(|n| n * 8 != abi::LIST_ITEMS as usize) { assert_eq!(get(&m, SLOT + n * 8), n as u64 + 100); }
            let elements = SLOT + abi::RECORD_FIELDS as usize;
            // Register 3 is NIL, and 4 an object with two owners.
            assert_eq!((get32(&m, elements), get32(&m, elements + 16), get(&m, elements + 24)), (abi::NIL, abi::REF, HELD as u64));
            let taken = values == Values::Taken;
            assert_eq!(get32(&m, HELD), if taken { 2 } else { 3 });
            assert_eq!(get32(&m, REGS + 4 * 16), if taken { abi::NIL } else { abi::REF });
            assert_eq!((get32(&m, REGS), get(&m, REGS + 8)), (abi::REF, SLOT as u64));
        }
    }

    #[test]
    fn a_list_that_waited_gets_an_owner_a_length_and_elements() {
        const SPARES: usize = SLOT + 512;
        const PLACE: usize = SPARES + size_of::<abi::Spares>();
        const { assert!(PLACE + 8 <= END && SPARES >= SLOT + abi::RECORD_FIELDS as usize + 32) };
        let mut m = memory();
        put(&mut m, record() + offset_of!(abi::Birth, shape), (SPARES - abi::Spares::AT as usize) as u64);
        put32(&mut m, SPARES + offset_of!(abi::Spares, count), 1);
        put(&mut m, SPARES + offset_of!(abi::Spares, proto), 1);
        put(&mut m, SPARES + offset_of!(abi::Spares, list), PLACE as u64);
        put(&mut m, PLACE, SLOT as u64);
        put32(&mut m, SLOT + abi::SCRATCH_OFFSET as usize, 77);
        put(&mut m, HEAP + 16, 0);
        let (made, after) = make_of(m.clone(), 0, 3, Values::Copied);
        assert_eq!((made, get32(&after, SPARES), get(&after, REGS + 8), get(&after, HEAP)), (1, 0, SLOT as u64, 7));
        assert_eq!((get32(&after, SLOT), get32(&after, SLOT + abi::SCRATCH_OFFSET as usize)), (1, 0));
        assert_eq!(get(&after, SLOT + abi::LIST_ITEMS as usize + abi::LIST_LENGTH_OFFSET as usize), 2);
        let elements = SLOT + abi::RECORD_FIELDS as usize;
        assert_eq!((get32(&after, elements), get32(&after, elements + 16), get(&after, elements + 24)), (abi::NIL, abi::REF, HELD as u64));
        // When none waits it is made as others are, and there is no slot for that here.
        put32(&mut m, SPARES + offset_of!(abi::Spares, count), 0);
        assert_eq!(make_of(m.clone(), 0, 3, Values::Copied), (0, m));
    }

    #[test]
    fn without_an_image_or_a_slot_nothing_changes() {
        for (at, value) in [
            (STACK + offset_of!(abi::CallStack, literal_count), 1), (record() + offset_of!(abi::Birth, image), 0),
            (HEAP + 16, 0), (HEAP, 1), (record() + offset_of!(abi::Birth, most), 2),
        ] {
            let mut m = memory();
            put(&mut m, at, value);
            assert_eq!(make(m.clone(), 0), (0, m), "{at}");
        }
    }
}
