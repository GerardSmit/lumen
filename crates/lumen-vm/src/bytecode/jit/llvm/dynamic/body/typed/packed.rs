//! Indexed operations with unboxed numeric operands. A miss restores the
//! activation at the current instruction, before any memory has changed.
use super::spans::EXPECTED_WORDS;
use super::super::borrowed;
use super::{abi, widen_number, Kind, Lower, Policy, Range};
use crate::bytecode::jit::emit;
use lumen_codegen::{AliasClass, BinaryOp, Block, ConvOp, Function, FunctionBuilder, IntCC, MemFlags, MemKind, Signature, Type, UnaryOp, Value};
use std::mem::offset_of;

mod contiguous;
mod undo;
pub(in super::super::super) use undo::Undo;

// A single description of the in-memory scalar encodings supported by
// indexed loads, stores and scans. Wide elements need the VM.
const ELEMENTS: [(u32, MemKind); 8] = [
    (abi::ELEM_F64, MemKind::F64), (abi::ELEM_F32, MemKind::F32),
    (abi::ELEM_I32, MemKind::I32), (abi::ELEM_U32, MemKind::I32),
    (abi::ELEM_U8, MemKind::I32U8), (abi::ELEM_I8, MemKind::I32S8),
    (abi::ELEM_U16, MemKind::I32U16), (abi::ELEM_I16, MemKind::I32S16),
];

/// A byte that takes the nearest value it can hold. Only its stores differ from those of an ordinary one.
const CLAMPED: (u32, MemKind) = (abi::ELEM_U8_CLAMPED, MemKind::I32U8);

fn encodings() -> impl Iterator<Item = (u32, MemKind)> { ELEMENTS.into_iter().chain([CLAMPED]) }

/// The kinds of elements that are integers which a double has exactly.
pub(super) const INTEGERS: u32 = 1 << abi::ELEM_I8 | 1 << abi::ELEM_U8 | 1 << abi::ELEM_U8_CLAMPED | 1 << abi::ELEM_I16 | 1 << abi::ELEM_U16
    | 1 << abi::ELEM_I32 | 1 << abi::ELEM_U32;

/// All kinds of elements, where a bit for each `ELEM_*` code says which there can be.
pub(in super::super::super) const ANY_KIND: u32 = !0;

fn as_double(b: &mut FunctionBuilder<'_>, code: u32, mem: MemKind, bits: Value) -> Value {
    match mem {
        MemKind::F64 => bits,
        MemKind::F32 => b.convert(ConvOp::Promote, Type::F64, bits),
        _ if code == abi::ELEM_U32 => b.convert(ConvOp::FromUint, Type::F64, bits),
        _ => b.convert(ConvOp::FromSint, Type::F64, bits),
    }
}

pub(in super::super::super) fn index_word(b: &mut FunctionBuilder<'_>, (v, k): (Value, Kind), bail: Block) -> Value {
    match k {
        Kind::Num => b.index_from_f64(v, Type::I64, bail),
        Kind::Int32 => b.convert(ConvOp::Sext, Type::I64, v),
        _ => v,
    }
}

/// The caller proved index < count. What is no kind of [`encodings`] or not one of `kinds` goes to `miss`.
/// Shared by the register body and the independent numeric scan loops.
pub(in super::super) fn read_element(
    b: &mut FunctionBuilder<'_>, start: Value, kinds: (Value, u32), index: Value, miss: Block,
) -> Value {
    read_as(b, Position::Index(start, index), kinds, false, miss)
}

/// A checked position, with the byte address already computed for a
/// span whose format can vary. Narrow sets keep the native scaled load.
#[derive(Clone, Copy)]
pub(super) enum Position {
    Index(Value, Value),
    Address(Value),
}

impl Position {
    pub(super) fn scaled(b: &mut FunctionBuilder<'_>, data: Value, index: Value, shift: Value) -> Self {
        let offset = b.binary(BinaryOp::Ishl, index, shift);
        Self::Address(b.binary(BinaryOp::Iadd, data, offset))
    }

    pub(super) fn at(self, b: &mut FunctionBuilder<'_>, bytes: u32) -> Value {
        match self {
            Self::Index(start, index) => b.scaled_addr(start, index, i64::from(bytes)),
            Self::Address(at) => at,
        }
    }

    /// Otherwise a loop can carry a separate induction variable for
    /// every width, including widths never used on this invocation.
    pub(super) fn several_widths(kinds: u32) -> bool {
        let mut widths = if kinds & EXPECTED_WORDS != 0 { abi::WORD_BYTES } else { 0 };
        for (code, mem) in encodings() {
            if kinds >> code & 1 != 0 { widths |= mem.bytes(); }
        }
        widths.count_ones() >= 3
    }
}

pub(super) const SUPPORTED: u32 = INTEGERS | 1 << abi::ELEM_F32 | 1 << abi::ELEM_F64;

/// A use may want only some formats of a container. Only when its guards
/// cover every format admitted at loop entry can the last test disappear.
#[derive(Clone, Copy)]
pub(super) struct Formats {
    pub kind: Value,
    pub wanted: u32,
    pub admitted: u32,
}

impl From<(Value, u32)> for Formats {
    fn from((kind, wanted): (Value, u32)) -> Self { Self { kind, wanted, admitted: ANY_KIND } }
}

/// Equal storage widths can share the same operation when it does not
/// observe signedness. A clamped byte has its own store conversion.
#[derive(Clone, Copy)]
enum Operation { Number, Truth, Store }

fn take_group(remaining: &mut u32, op: Operation, code: u32, mem: MemKind) -> (u32, u32) {
    *remaining &= !(1 << code);
    let (mut low, mut high) = (code, code);
    if mem.ty() == Type::I32 {
        for (other, storage) in encodings() {
            if *remaining >> other & 1 == 0 || storage.bytes() != mem.bytes() || storage.ty() != Type::I32 { continue; }
            let same = match op {
                Operation::Number => mem == MemKind::I32U8 && storage == mem,
                Operation::Truth => true,
                Operation::Store => code != abi::ELEM_U8_CLAMPED && other != abi::ELEM_U8_CLAMPED,
            };
            if same && (other + 1 == low || high + 1 == other) {
                low = low.min(other);
                high = high.max(other);
                *remaining &= !(1 << other);
            }
        }
    }
    (low, high)
}

impl Formats {
    fn exhaustive(self) -> bool { self.admitted & !(self.wanted & SUPPORTED) == 0 }

    fn another(self, b: &mut FunctionBuilder<'_>, remaining: u32, low: u32, high: u32) -> Option<Block> {
        if remaining == 0 && self.exhaustive() { return None; }
        let next = b.create_block();
        let want = b.iconst(Type::I32, i64::from(low));
        let fits = if low == high { b.icmp(IntCC::Eq, self.kind, want) } else {
            let rel = b.binary(BinaryOp::Isub, self.kind, want);
            let width = b.iconst(Type::I32, i64::from(high - low));
            b.icmp(IntCC::Ule, rel, width)
        };
        b.guard(fits, next);
        Some(next)
    }
}

/// `read_element`, which gives an integer for `whole`. What is of no kind of those goes to `miss` then, too.
pub(super) fn read_as(
    b: &mut FunctionBuilder<'_>, position: Position, formats: impl Into<Formats>, whole: bool, miss: Block,
) -> Value {
    let mut formats = formats.into();
    if whole { formats.wanted &= INTEGERS; }
    read_with(b, position, formats, if whole { Type::I64 } else { Type::F64 }, miss, |b, code, mem, bits| {
        if whole {
            b.convert(if code == abi::ELEM_U32 { ConvOp::Uext } else { ConvOp::Sext }, Type::I64, bits)
        } else { as_double(b, code, mem, bits) }
    })
}

/// When the only use is a conditional, integer elements need no conversion
/// to double and floating elements can be tested at their original width.
pub(super) fn read_truth(
    b: &mut FunctionBuilder<'_>, position: Position, formats: impl Into<Formats>, rules: abi::Rules, miss: Block,
) -> Value {
    let formats = formats.into();
    if formats.exhaustive() && !rules.has(abi::Rules::FALSY_ZERO) { return b.iconst(Type::I32, 1); }
    read_with(b, position, formats, Type::I32, miss, |b, _, mem, bits| {
        if !rules.has(abi::Rules::FALSY_ZERO) { b.iconst(Type::I32, 1) }
        else if mem.ty() == Type::I32 { emit::int_truth(b, bits) }
        else { emit::float_truth(b, bits, rules.has(abi::Rules::FALSY_NAN)) }
    })
}

fn read_with(
    b: &mut FunctionBuilder<'_>, position: Position, formats: Formats, ty: Type, miss: Block,
    convert: impl Fn(&mut FunctionBuilder<'_>, u32, MemKind, Value) -> Value,
) -> Value {
    let done = b.create_block();
    b.append_block_param(done, ty);
    let mut remaining = formats.wanted & formats.admitted & SUPPORTED;
    let op = if ty == Type::I32 { Operation::Truth } else { Operation::Number };
    for (code, mem) in encodings() {
        if remaining >> code & 1 == 0 { continue; }
        let (low, high) = take_group(&mut remaining, op, code, mem);
        let next = formats.another(b, remaining, low, high);
        let at = position.at(b, mem.bytes());
        let bits = b.load_with(mem, at, 0, MemFlags::new(AliasClass::BYTES).loose());
        let value = convert(b, code, mem, bits);
        b.jump(done, &[value]);
        let Some(next) = next else {
            b.switch_to_block(done);
            return b.block_params(done)[0];
        };
        b.switch_to_block(next);
    }
    b.jump(miss, &[]);
    b.switch_to_block(done);
    b.block_params(done)[0]
}

/// Store a number as an element of `kind` where the elements begin at `start`, which has room at `index` and
/// takes any number. For `whole` the value is an integer.
pub(super) fn write_element(
    b: &mut FunctionBuilder<'_>, position: Position, formats: impl Into<Formats>, (value, whole): (Value, bool), miss: Block,
) {
    let done = b.create_block();
    let formats = formats.into();
    let mut remaining = formats.wanted & formats.admitted & SUPPORTED;
    for (code, mem) in encodings() {
        if remaining >> code & 1 == 0 { continue; }
        let (low, high) = take_group(&mut remaining, Operation::Store, code, mem);
        let next = formats.another(b, remaining, low, high);
        let at = position.at(b, mem.bytes());
        let bits = if whole { integer_bits(b, code, mem, value) } else { element_bits(b, code, mem, value) };
        b.store_with(mem, at, bits, 0, MemFlags::new(AliasClass::BYTES).loose());
        b.jump(done, &[]);
        let Some(next) = next else { return b.switch_to_block(done) };
        b.switch_to_block(next);
    }
    b.jump(miss, &[]);
    b.switch_to_block(done);
}

/// Where a scalar call reads elements from: an object or what [`Span::kept`] read of it before.
#[derive(Clone, Copy)]
pub(in super::super::super) enum Elements { Of(Value), Kept(Span) }

/// Load a number, or directly answer a consuming branch when it is the
/// only observer. A list can hold an arbitrary value. A packed view
/// supplies a double. No pointer into temporary storage escapes.
pub(in super::super::super) fn borrowed_scalar(
    b: &mut FunctionBuilder<'_>, from: Elements, key: (Value, Kind),
    truth: Option<(&crate::ir::Library, abi::Rules)>, bail: Block,
) -> Value {
    let index = index_word(b, key, bail);
    let [typed, list, done] = std::array::from_fn(|_| b.create_block());
    let result = b.append_block_param(done, if truth.is_some() { Type::I32 } else { Type::F64 });
    let word = b.append_block_param(list, Type::I64);
    let view = match from {
        Elements::Of(object) => {
            let [other, table] = std::array::from_fn(|_| b.create_block());
            borrowed::listed(b, object, other);
            let word = borrowed::own_items(b, object).at(b, index, bail);
            b.jump(list, &[word]);
            b.switch_to_block(other);
            let view = borrowed::even_view(b, object, bail);
            let packed = borrowed::is_packed(b, view);
            b.brif(packed, typed, &[], table, &[]);
            b.switch_to_block(table);
            let word = borrowed::shown_items(b, view, false).at(b, index, bail);
            b.jump(list, &[word]);
            view
        }
        Elements::Kept(span) => {
            b.guard_in_bounds(index, span.count, bail);
            let is_list = span.is_list(b);
            let word = b.scaled_addr(span.start, index, i64::from(abi::WORD_BYTES));
            b.brif(is_list, list, &[word], typed, &[]);
            span.start
        }
    };
    b.switch_to_block(typed);
    let span = match from {
        Elements::Of(_) => {
            let span = Span::parameter(b, view, ANY_KIND, bail);
            b.guard_in_bounds(index, span.count, bail);
            span
        }
        Elements::Kept(span) => span,
    };
    let position = Position::Index(span.start, index);
    let formats = Formats { kind: span.kind, wanted: span.kinds, admitted: span.kinds & SUPPORTED };
    let value = match truth {
        Some((_, rules)) => read_truth(b, position, formats, rules, bail),
        None => read_as(b, position, formats, false, bail),
    };
    b.jump(done, &[value]);
    b.switch_to_block(list);
    if let Some((library, rules)) = truth {
        borrowed::present(b, word, bail);
        let tag = borrowed::tag(b, word);
        borrowed::truth(b, word, tag, library, rules, done, bail);
    } else {
        let value = borrowed::number(b, word, bail);
        b.jump(done, &[value]);
    }
    b.switch_to_block(done);
    result
}

/// The backing pointer is borrowed for a single uninterrupted scalar
/// call or scan. A guard may discard it. It never survives a call into
/// guest code, a collection or a return to the ordinary activation.
#[derive(Clone, Copy)]
pub(in super::super::super) struct Span {
    pub(super) start: Value,
    pub(super) count: Value,
    pub(super) kind: Value,
    limit: Value,
    /// What `kind` can be, as in [`super::spans::kinds_of`]. A single one needs no test.
    kinds: u32,
}

/// The integers that elements of these kinds are. None where they can be something else.
pub(in super::super::super) fn integers(kinds: u32) -> Option<Range> {
    if kinds == 0 || kinds & !INTEGERS != 0 { return None; }
    encodings().filter(|e| kinds >> e.0 & 1 != 0).map(|(code, mem)| {
        let bits = 8 * mem.bytes();
        let unsigned = matches!(code, abi::ELEM_U8 | abi::ELEM_U8_CLAMPED | abi::ELEM_U16 | abi::ELEM_U32);
        if unsigned { Range::new(0, (1 << bits) - 1) } else { Range::new(-(1 << (bits - 1)), (1 << (bits - 1)) - 1) }
    }).reduce(Range::join)
}

impl Span {
    /// The caller holds the word for the entire scalar call. A miss can
    /// retry the call because none of the reads can invoke guest code.
    pub(in super::super::super) fn sequence(
        b: &mut FunctionBuilder<'_>, ctx: Value, word: Value, sites: &[u32], miss: Block,
    ) -> Self {
        let object = borrowed::object(b, word, miss);
        let shape = b.load(MemKind::I64, object, abi::RECORD_SHAPE as i32);
        let is_list = borrowed::is_list(b, shape);
        let [list, packed, done] = std::array::from_fn(|_| b.create_block());
        let start = b.append_block_param(done, Type::I64);
        let count = b.append_block_param(done, Type::I64);
        let kind = b.append_block_param(done, Type::I32);
        b.brif(is_list, list, &[], packed, &[]);
        b.switch_to_block(list);
        let own = borrowed::own_items(b, object);
        let words = b.iconst(Type::I32, i64::from(super::spans::WORDS));
        b.jump(done, &[own.data, own.count, words]);
        b.switch_to_block(packed);
        let view = borrowed::even_view(b, object, miss);
        borrowed::check_packed(b, view, miss);
        for &site in sites { borrowed::check_length(b, ctx, view, site, miss); }
        let span = Self::parameter(b, view, ANY_KIND, miss);
        b.jump(done, &[span.start, span.count, span.kind]);
        b.switch_to_block(done);
        Self { start, count, kind, limit: count, kinds: ANY_KIND }
    }

    pub(in super::super::super) fn length(self, b: &mut FunctionBuilder<'_>) -> Value {
        // Both the complete word count and the guarded view limit are u32.
        let count = b.convert(ConvOp::Wrap, Type::I32, self.count);
        b.convert(ConvOp::FromUint, Type::F64, count)
    }

    /// What reads of elements need of the container in the word at `word`, or of the view `word`, which nothing
    /// changes for as long as a scalar call takes. Where it is no container of these, or its elements are not of the
    /// expected `kinds`, no element is in reach.
    pub(in super::super::super) fn kept(b: &mut FunctionBuilder<'_>, word: Value, is_view: bool, kinds: u32) -> Self {
        let [none, done] = std::array::from_fn(|_| b.create_block());
        let start = b.append_block_param(done, Type::I64);
        let count = b.append_block_param(done, Type::I64);
        let kind = b.append_block_param(done, Type::I32);
        let words = b.iconst(Type::I32, i64::from(super::spans::WORDS));
        let kinds = if is_view { kinds & !EXPECTED_WORDS } else { kinds };
        let only = (kinds.count_ones() == 1).then_some(kinds);
        let view = if is_view { word } else {
            let object = borrowed::object(b, word, none);
            let [other, table, packed] = std::array::from_fn(|_| b.create_block());
            let has_words = kinds & EXPECTED_WORDS != 0;
            if has_words {
                borrowed::listed(b, object, other);
                let own = borrowed::own_items(b, object);
                b.jump(done, &[own.data, own.count, words]);
                b.switch_to_block(other);
            }
            let view = borrowed::even_view(b, object, none);
            let is_packed = borrowed::is_packed(b, view);
            let views = if only == Some(EXPECTED_WORDS) { none } else { packed };
            b.brif(is_packed, views, &[], if has_words { table } else { none }, &[]);
            if has_words {
                b.switch_to_block(table);
                let shown = borrowed::shown_items(b, view, false);
                b.jump(done, &[shown.data, shown.count, words]);
            }
            b.switch_to_block(packed);
            view
        };
        let span = Self::parameter(b, view, kinds, none);
        b.jump(done, &[span.start, span.count, span.kind]);
        b.switch_to_block(none);
        let zero = b.iconst(Type::I64, 0);
        b.jump(done, &[zero, zero, words]);
        b.switch_to_block(done);
        Self { start, count, kind, limit: count, kinds }
    }

    fn is_list(self, b: &mut FunctionBuilder<'_>) -> Value {
        let lists = self.kinds & EXPECTED_WORDS != 0;
        if !lists || self.kinds == EXPECTED_WORDS { return b.iconst(Type::I32, i64::from(lists)); }
        let words = b.iconst(Type::I32, i64::from(super::spans::WORDS));
        b.icmp(IntCC::Eq, self.kind, words)
    }

    /// The address of the word of an element.
    pub(in super::super::super) fn word(self, b: &mut FunctionBuilder<'_>, key: (Value, Kind), miss: Block) -> Value {
        let index = index_word(b, key, miss);
        let is_list = self.is_list(b);
        b.guard(is_list, miss);
        b.guard_in_bounds(index, self.count, miss);
        b.scaled_addr(self.start, index, i64::from(abi::WORD_BYTES))
    }

    pub(super) fn checked(b: &mut FunctionBuilder<'_>, view: Value, miss: Block) -> Self {
        Self::with_shift(b, view, miss).0
    }

    /// Return the same shift used to check the available element count.
    pub(super) fn with_shift(b: &mut FunctionBuilder<'_>, view: Value, miss: Block) -> (Self, Value) {
        Self::checked_format(b, view, ANY_KIND, miss)
    }

    /// Validate the predicted format before exposing any element. For a
    /// single width, both the capacity check and the address use constants.
    pub(super) fn checked_format(b: &mut FunctionBuilder<'_>, view: Value, admitted: u32, miss: Block) -> (Self, Value) {
        let admitted = admitted & SUPPORTED;
        let fixed = (admitted.count_ones() == 1).then(|| admitted.trailing_zeros());
        let zero = b.iconst(Type::I64, 0);
        let (start, room, kind, limit) = packed_span(b, view, zero, miss);
        let shift = if let Some(code) = fixed {
            let want = b.iconst(Type::I32, i64::from(code));
            let fits = b.icmp(IntCC::Eq, kind, want);
            b.guard(fits, miss);
            let (_, mem) = encodings().find(|e| e.0 == code).expect("supported format");
            b.iconst(Type::I64, i64::from(mem.bytes().trailing_zeros()))
        } else {
            // Each nibble holds a presence bit and log2(bytes). Check the
            // index before shifting so unsupported codes cannot wrap around.
            let widths = encodings().filter(|e| admitted >> e.0 & 1 != 0).fold(0_i64, |bits, (code, mem)| {
                assert!(code < 16 && mem.bytes() <= 8);
                bits | ((4 | i64::from(mem.bytes().trailing_zeros())) << (code * 4))
            });
            let slots = b.iconst(Type::I32, 16);
            b.guard_in_bounds(kind, slots, miss);
            let wide = b.convert(ConvOp::Uext, Type::I64, kind);
            let two = b.iconst(Type::I64, 2);
            let at = b.binary(BinaryOp::Ishl, wide, two);
            let table = b.iconst(Type::I64, widths);
            let entry = b.binary(BinaryOp::Ushr, table, at);
            let bit = b.iconst(Type::I64, 4);
            let known = b.binary(BinaryOp::Band, entry, bit);
            let valid = b.icmp(IntCC::Ne, known, zero);
            b.guard(valid, miss);
            let mask = b.iconst(Type::I64, 3);
            b.binary(BinaryOp::Band, entry, mask)
        };
        let available = b.binary(BinaryOp::Ushr, room, shift);
        let tracks = tracking(b, view);
        let count = b.select(tracks, available, limit);
        let fits = b.icmp(IntCC::Ule, count, available);
        b.guard(fits, miss);
        let kind = fixed.map_or(kind, |code| b.iconst(Type::I32, i64::from(code)));
        (Self { start, count, kind, limit, kinds: ANY_KIND }, shift)
    }

    fn parameter(b: &mut FunctionBuilder<'_>, view: Value, kinds: u32, miss: Block) -> Self {
        let (span, _) = Self::checked_format(b, view, kinds, miss);
        // Even a tracking view has an ABI index limit. Let the ordinary
        // access check that limit individually on very large buffers.
        let fits = b.icmp(IntCC::Ule, span.count, span.limit);
        b.guard(fits, miss);
        let count = b.convert(ConvOp::Wrap, Type::I32, span.count);
        let count = b.convert(ConvOp::Uext, Type::I64, count);
        Self { count, ..span }
    }
}

/// The caller checks the view, and its register keeps the owner alive.
/// Any miss retries the complete call, after restoring any speculative stores.
pub(in super::super::super) fn read_number(
    b: &mut FunctionBuilder<'_>, view: Value, key: (Value, Kind), bail: Block,
) -> Value {
    let index = index_word(b, key, bail);
    let done = packed_access(b, view, index, None, false, None, bail);
    b.switch_to_block(done);
    b.block_params(done)[0]
}

/// The packed write uses exactly the same width, length and conversion
/// checks as the ordinary body. No guest code may observe an undo entry.
pub(in super::super::super) fn write_number(
    b: &mut FunctionBuilder<'_>, view: Value, key: (Value, Kind), value: Value, undo: Undo, bail: Block,
) {
    let index = index_word(b, key, bail);
    let done = packed_access(b, view, index, Some(value), false, Some(undo), bail);
    b.switch_to_block(done);
}

impl Lower<'_, '_, '_> {
    pub(in super::super::super) fn packed_parameter(&mut self, r: u32, miss: Block) -> Value {
        let view = self.view(r, miss);
        self.even(view, true, miss);
        self.check_packed(view, miss);
        view
    }

    pub(in super::super) fn check_packed(&mut self, view: Value, miss: Block) {
        super::super::borrowed::check_packed(&mut self.b, view, miss);
    }

    /// Validate a borrowed span once for a scan with no calls into the VM.
    /// A fixed view cut short by resizing may have to throw on iteration.
    pub(in super::super) fn scan_span(&mut self, view: Value, miss: Block) -> (Value, Value, Value) {
        let Span { start, count, kind, .. } = Span::checked(&mut self.b, view, miss);
        (start, count, kind)
    }

    pub(in super::super) fn scan_number(&mut self, start: Value, kind: Value, index: Value, miss: Block) -> Value {
        read_element(&mut self.b, start, (kind, ANY_KIND), index, miss)
    }

    /// Use the same table bounds and replacement checks as the general
    /// body, without writing the index, source or result to a frame slot.
    /// Appends, holes and ownership changes stay on the general path.
    fn dense_number(&mut self, object: Value, at: Value, src: Option<(Value, Kind)>,
                    expected: Option<Kind>, bail: Block) -> Option<(Value, Option<Value>)> {
        let address = self.word_element(object, at, src.is_some(), bail);
        self.dense_at(address, src, expected, bail)
    }

    /// The number in the word of an element, or a number stored over it.
    pub(super) fn dense_at(&mut self, address: Value, src: Option<(Value, Kind)>, expected: Option<Kind>, bail: Block) -> Option<(Value, Option<Value>)> {
        if let Some((v, k)) = src {
            self.check_element_write(address, bail);
            let tag = self.int(k.tag().unwrap());
            self.put_tag(address, 0, tag);
            let (mem, bits) = match k {
                Kind::Num => (MemKind::F64, v),
                Kind::Int32 => (MemKind::I64, self.b.convert(ConvOp::Sext, Type::I64, v)),
                _ => (MemKind::I64, v),
            };
            self.b.store(mem, address, bits, abi::BITS_OFFSET as i32);
            return None;
        }
        let tag = self.b.load(MemKind::I32, address, abi::TAG_OFFSET as i32);
        let valid = if let Some(k) = expected {
            let want = self.int(k.tag().unwrap());
            self.b.icmp(IntCC::Eq, tag, want)
        } else {
            let int = self.int(abi::INT);
            let num = self.int(abi::NUM);
            let is_int = self.b.icmp(IntCC::Eq, tag, int);
            let is_num = self.b.icmp(IntCC::Eq, tag, num);
            self.b.binary(BinaryOp::Bor, is_int, is_num)
        };
        self.check(valid, bail);
        let mem = if expected == Some(Kind::Num) { MemKind::F64 } else { MemKind::I64 };
        let mut v = self.b.load(mem, address, abi::BITS_OFFSET as i32);
        if expected == Some(Kind::Int32) { v = self.b.convert(ConvOp::Wrap, Type::I32, v); }
        Some((v, expected.is_none().then_some(tag)))
    }

    /// Loads return an unboxed value or the bits and tag of a numeric word.
    pub(super) fn indexed_number(&mut self, on: u32, index: Value, src: Option<(Value, Kind)>,
                                 policy: Policy, bail: Block) -> Result<Option<(Value, Option<Value>)>, String> {
        let object = self.object(on, bail);
        let expected = policy.element_kind();
        if !policy.packed { return Ok(self.dense_number(object, index, src, expected, bail)); }
        let [other, ordinary] = std::array::from_fn(|_| self.b.create_block());
        borrowed::listed(&mut self.b, object, other);
        self.b.jump(ordinary, &[]);
        self.b.switch_to_block(other);
        let view = borrowed::even_view(&mut self.b, object, bail);
        self.check_packed(view, ordinary);
        let original = src;
        let src = src.map(|(v, k)| {
            if k == Kind::Num { v } else { self.b.convert(ConvOp::FromSint, Type::F64, v) }
        });
        let tagged = expected.is_none();
        // A span already tried its formats. Elsewhere only inline the inferred
        // encodings. Unusual views still run the full checked operation.
        let done = if src.is_some() || expected == Some(Kind::Num) && policy.rules.has(abi::Rules::DOUBLE_NUMBERS) {
            let kinds = if self.overlay()?.span.is_some() { 0 } else {
                let inferred = self.build.types[self.unit as usize].elements(self.pc, on as usize);
                super::spans::kinds_of(inferred, 0) & !EXPECTED_WORDS
            };
            let done = if kinds == 0 {
                let done = self.b.create_block();
                if src.is_none() { self.b.append_block_param(done, Type::F64); }
                done
            } else {
                let miss = self.b.create_block();
                let done = packed_access_for(&mut self.b, (view, kinds), index, src, false, None, miss);
                self.b.switch_to_block(miss);
                self.b.mark_cold();
                done
            };
            if let Some(value) = src {
                let helper = self.packed_helper(Access::WriteNumber)?;
                let ok = self.b.call_fn(helper, &[view, index, value])[0];
                self.check(ok, bail);
                self.b.jump(done, &[]);
            } else {
                let v = self.element_apart(on, index, true, false, bail)?.0;
                self.b.jump(done, &[v]);
            }
            done
        } else {
            packed_access(&mut self.b, view, index, src, tagged, None, bail)
        };
        self.b.switch_to_block(ordinary);
        match self.dense_number(object, index, original, expected, bail) {
            None => self.b.jump(done, &[]),
            Some((v, None)) => self.b.jump(done, &[v]),
            Some((v, Some(tag))) => self.b.jump(done, &[v, tag]),
        }
        self.b.switch_to_block(done);
        let values = self.b.block_params(done);
        Ok(values.first().map(|&v| (v, values.get(1).copied())))
    }

    fn packed_helper(&mut self, mode: Access) -> Result<lumen_codegen::FuncRef, String> {
        let id = super::super::super::helpers::PACKED + mode as u32;
        self.build.reference(&mut self.b, &mut self.refs, id, signature(mode), |build, sig| {
            let mut f = Function::new("packed_access", sig.clone());
            let mut b = FunctionBuilder::new(&mut f);
            emit_helper(&mut b, mode);
            b.finish();
            let pointers: &[usize] = if mode == Access::WriteNumber { &[0] } else { &[0, 2] };
            build.module.define_local(id, &f, pointers, &[], 0, true)
        })
    }

    /// Try the same typed operation in an ordinary dynamic body. Only
    /// programs which can construct views have these shared helpers. Control goes to `words` for a view of those, and to
    /// the block that this answers with after the operation.
    pub(in super::super) fn access_packed(
        &mut self, value: u32, view: Value, index: Value, write: bool, slow: Block, words: Block,
    ) -> Result<Block, String> {
        self.check_packed(view, words);
        let mode = if write { Access::Write } else if self.rules.has(abi::Rules::DOUBLE_NUMBERS) {
            Access::ReadDouble
        } else { Access::ReadTagged };
        let helper = self.packed_helper(mode)?;
        let offset = self.b.iconst(Type::I64, i64::from(value * abi::WORD_BYTES));
        let slot = self.b.binary(BinaryOp::Iadd, self.base, offset);
        let ok = self.b.call_fn(helper, &[view, index, slot])[0];
        self.check(ok, slow);
        let done = self.b.create_block();
        self.b.jump(done, &[]);
        Ok(done)
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Access { ReadTagged, ReadDouble, Write, WriteNumber }

fn signature(mode: Access) -> Signature {
    let last = if mode == Access::WriteNumber { Type::F64 } else { Type::I64 };
    Signature::new(vec![Type::I64, Type::I64, last], vec![Type::I32])
}

/// The caller proved PACKED_VIEW. Accept an unboxed number or a tagged source, or
/// require a destination that is not the last owner of what it holds, which
/// may be the view. Everything that can miss precedes any write, so the
/// original service always sees the unmodified registers.
fn emit_helper(b: &mut FunctionBuilder<'_>, mode: Access) {
    let entry = b.create_entry_block();
    let args = b.block_params(entry);
    let (view, index, slot) = (args[0], args[1], args[2]);
    let bail = b.create_block();
    let reference = b.iconst(Type::I32, i64::from(abi::REF));
    let src = match mode {
        Access::WriteNumber => Some(slot),
        Access::Write => {
            let tag = b.load(MemKind::I32, slot, abi::TAG_OFFSET as i32);
            let bits = b.load(MemKind::I64, slot, abi::BITS_OFFSET as i32);
            Some(widen_number(b, tag, bits, true, bail))
        }
        _ => None,
    };
    let done = packed_access(b, view, index, src, mode == Access::ReadTagged, None, bail);
    b.switch_to_block(done);
    if src.is_none() {
        let tag = b.load(MemKind::I32, slot, abi::TAG_OFFSET as i32);
        let result = b.block_params(done).to_vec();
        let (held, value) = (tag, result[0]);
        let (tag, mem) = if mode == Access::ReadTagged {
            (result[1], MemKind::I64)
        } else {
            (b.iconst(Type::I32, i64::from(abi::NUM)), MemKind::F64)
        };
        let (counted, ready) = (b.create_block(), b.create_block());
        let plain = b.icmp(IntCC::Ult, held, reference);
        b.brif(plain, ready, &[], counted, &[]);
        b.switch_to_block(counted);
        let bits = b.load(MemKind::I64, slot, abi::BITS_OFFSET as i32);
        super::super::super::direct::drop_shared(b, bits, bail);
        b.jump(ready, &[]);
        b.switch_to_block(ready);
        let zero = b.iconst(Type::I32, 0);
        b.store(MemKind::I32, slot, tag, abi::TAG_OFFSET as i32);
        b.store(MemKind::I32, slot, zero, abi::AUX_OFFSET as i32);
        b.store(mem, slot, value, abi::BITS_OFFSET as i32);
    }
    let yes = b.iconst(Type::I32, 1);
    b.ret(&[yes]);
    b.switch_to_block(bail);
    let no = b.iconst(Type::I32, 0);
    b.ret(&[no]);
}

fn packed_span(b: &mut FunctionBuilder<'_>, view: Value, index: Value, bail: Block) -> (Value, Value, Value, Value) {
    // Tracking views use u32::MAX. Keep the unsigned limit, including
    // for fixed views with more than i32::MAX elements.
    let limit = b.load(MemKind::I64U32, view, offset_of!(abi::PackedView, limit) as i32);
    b.guard_in_bounds(index, limit, bail);
    // Never cache a Vec's allocation across a runtime call. Transfer,
    // resizing and a view starting beyond the new end must all miss.
    let len = b.load(MemKind::I64, view, offset_of!(abi::PackedView, bytes) as i32);
    let bytes = b.load(MemKind::I64, len, 0);
    let offset = b.load(MemKind::I64, view, offset_of!(abi::PackedView, offset) as i32);
    b.guard_in_bounds(offset, bytes, bail);
    let room = b.binary(BinaryOp::Isub, bytes, offset);
    let ptr = b.load(MemKind::I64, view, offset_of!(abi::PackedView, pointer) as i32);
    let data = b.load_with(MemKind::I64, ptr, 0, MemFlags::new(super::super::super::regions::BUFFER_ADDRESS));
    let start = b.binary(BinaryOp::Iadd, data, offset);
    let kind = b.load(MemKind::I32, view, offset_of!(abi::PackedView, kind) as i32);
    (start, room, kind, limit)
}

fn tracking(b: &mut FunctionBuilder<'_>, view: Value) -> Value {
    let flags = b.load(MemKind::I32, view, offset_of!(abi::PackedView, flags) as i32);
    let bit = b.iconst(Type::I32, i64::from(abi::TYPED_TRACKING));
    b.binary(BinaryOp::Band, flags, bit)
}

/// Return the last element that must fit in the current backing store.
/// packed_span proved index < limit, so limit - 1 exists and covers
/// index. Fixed views need that whole prefix even on a read of element
/// zero. A tracking view needs only the requested index.
fn indexed_span(b: &mut FunctionBuilder<'_>, view: Value, index: Value, miss: Block) -> (Value, Value, Value, Value) {
    let (start, room, kind, limit) = packed_span(b, view, index, miss);
    let tracks = tracking(b, view);
    let one = b.iconst(Type::I64, 1);
    let last = b.binary(BinaryOp::Isub, limit, one);
    let required = b.select(tracks, index, last);
    (start, room, kind, required)
}

/// The view takes any number, in an encoding of [`ELEMENTS`]: what copies bits in a loop cannot clamp them.
fn check_store(b: &mut FunctionBuilder<'_>, view: Value, kind: Value, bail: Block) {
    let clamped = b.iconst(Type::I32, i64::from(abi::ELEM_U8_CLAMPED));
    let plain = b.icmp(IntCC::Ne, kind, clamped);
    b.guard(plain, bail);
    check_lenient(b, view, kind, bail);
}

fn check_lenient(b: &mut FunctionBuilder<'_>, view: Value, kind: Value, bail: Block) {
    // Narrow stores that can raise on overflow need the runtime.
    let flags = b.load(MemKind::I32, view, offset_of!(abi::PackedView, flags) as i32);
    let mask = b.iconst(Type::I32, i64::from(abi::TYPED_LENIENT));
    let lenient = b.binary(BinaryOp::Band, flags, mask);
    let code = b.iconst(Type::I32, i64::from(abi::ELEM_F64));
    let double = b.icmp(IntCC::Eq, kind, code);
    let valid = b.binary(BinaryOp::Bor, double, lenient);
    b.guard(valid, bail);
}

/// [`store_bits`] for an element of the kind `code`.
fn element_bits(b: &mut FunctionBuilder<'_>, code: u32, mem: MemKind, value: Value) -> Value {
    if code != abi::ELEM_U8_CLAMPED { return store_bits(b, mem, value); }
    // The nearest integer, the even one of two, and zero for NaN.
    let near = b.unary(UnaryOp::Nearest, value);
    let n = b.convert(ConvOp::ToSintSat, Type::I32, near);
    let (least, most) = (b.iconst(Type::I32, 0), b.iconst(Type::I32, 255));
    let below = b.icmp(IntCC::Slt, n, least);
    let n = b.select(below, least, n);
    let above = b.icmp(IntCC::Sgt, n, most);
    b.select(above, most, n)
}

/// `element_bits` of an integer.
fn integer_bits(b: &mut FunctionBuilder<'_>, code: u32, mem: MemKind, value: Value) -> Value {
    match mem {
        MemKind::F64 | MemKind::F32 => {
            let v = b.convert(ConvOp::FromSint, Type::F64, value);
            store_bits(b, mem, v)
        }
        _ if code == abi::ELEM_U8_CLAMPED => {
            let (least, most) = (b.iconst(Type::I64, 0), b.iconst(Type::I64, 255));
            let below = b.icmp(IntCC::Slt, value, least);
            let v = b.select(below, least, value);
            let above = b.icmp(IntCC::Sgt, v, most);
            let v = b.select(above, most, v);
            b.convert(ConvOp::Wrap, Type::I32, v)
        }
        _ => b.convert(ConvOp::Wrap, Type::I32, value),
    }
}

fn store_bits(b: &mut FunctionBuilder<'_>, mem: MemKind, value: Value) -> Value {
    match mem {
        MemKind::F64 => value,
        MemKind::F32 => b.convert(ConvOp::Demote, Type::F32, value),
        _ => emit::to_int32(b, value),
    }
}

/// Emit a single checked access. Both ordinary helpers and unboxed
/// loops join at the returned block, with a value only on reads.
pub(super) fn packed_access(
    b: &mut FunctionBuilder<'_>, view: Value, index: Value, src: Option<Value>, tagged: bool, undo: Option<Undo>, bail: Block,
) -> Block {
    packed_access_for(b, (view, ANY_KIND), index, src, tagged, undo, bail)
}

fn packed_access_for(
    b: &mut FunctionBuilder<'_>, (view, kinds): (Value, u32), index: Value, src: Option<Value>, tagged: bool, undo: Option<Undo>, bail: Block,
) -> Block {
    let (start, room, kind, required) = indexed_span(b, view, index, bail);
    if src.is_some() { check_lenient(b, view, kind, bail); }
    let done = b.create_block();
    if src.is_none() {
        b.append_block_param(done, if tagged { Type::I64 } else { Type::F64 });
        if tagged { b.append_block_param(done, Type::I32); }
    }
    // Half floats and 64-bit integers have distinct conversion rules.
    // Leave those to the existing runtime.
    for (code, mem) in encodings().filter(|e| kinds >> e.0 & 1 != 0) {
        let next = b.create_block();
        let id = b.iconst(Type::I32, i64::from(code));
        let matches = b.icmp(IntCC::Eq, kind, id);
        b.guard(matches, next);
        let shift = b.iconst(Type::I64, i64::from(mem.bytes().trailing_zeros()));
        let available = b.binary(BinaryOp::Ushr, room, shift);
        b.guard_in_bounds(required, available, bail);
        let at = b.scaled_addr(start, index, i64::from(mem.bytes()));
        if let Some(value) = src {
            let bits = element_bits(b, code, mem, value);
            if let Some(log) = undo { log.record(b, at, mem, bail); }
            b.store_with(mem, at, bits, 0, MemFlags::new(AliasClass::BYTES).loose());
            b.jump(done, &[]);
        } else {
            let bits = b.load_with(mem, at, 0, MemFlags::new(AliasClass::BYTES).loose());
            if tagged && mem.ty() == Type::I32 {
                let extend = if code == abi::ELEM_U32 { ConvOp::Uext } else { ConvOp::Sext };
                let integer = b.convert(extend, Type::I64, bits);
                let tag = b.iconst(Type::I32, i64::from(abi::INT));
                b.jump(done, &[integer, tag]);
                b.switch_to_block(next);
                continue;
            }
            let value = as_double(b, code, mem, bits);
            if tagged {
                let bits = b.convert(ConvOp::Bitcast, Type::I64, value);
                let tag = b.iconst(Type::I32, i64::from(abi::NUM));
                b.jump(done, &[bits, tag]);
            } else {
                b.jump(done, &[value]);
            }
        }
        b.switch_to_block(next);
    }
    b.jump(bail, &[]);
    done
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_codegen::interp::{run, BufferEnv, Env};

    const SLOT: u64 = 192;
    const DATA: u64 = 256;

    fn helper(access: Access) -> Function {
        let mut f = Function::new("packed", signature(access));
        let mut b = FunctionBuilder::new(&mut f);
        emit_helper(&mut b, access);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        f
    }

    fn view(kind: u32) -> BufferEnv {
        let mut env = BufferEnv { mem: vec![0; 384] };
        env.store(offset_of!(abi::PackedView, pointer) as u64, 8, 160);
        env.store(offset_of!(abi::PackedView, bytes) as u64, 8, 168);
        env.store(offset_of!(abi::PackedView, offset) as u64, 8, 8);
        env.store(offset_of!(abi::PackedView, limit) as u64, 4, 3);
        env.store(offset_of!(abi::PackedView, kind) as u64, 4, u64::from(kind));
        env.store(160, 8, DATA);
        env.store(168, 8, 40);
        env
    }

    fn hit(f: &Function, env: &mut BufferEnv, i: u64) -> bool {
        let before = env.mem.clone();
        let status = run(f, env, &[0, i, SLOT]).unwrap()[0];
        if status == 0 { assert_eq!(before, env.mem, "a miss changed a word"); }
        status == 1
    }

    #[test]
    fn groups_never_merge_signed_reads_or_saturating_stores() {
        for mask in [INTEGERS, INTEGERS & !(1 << abi::ELEM_U8)] {
            for op in [Operation::Number, Operation::Truth, Operation::Store] {
                let mut remaining = mask;
                for (code, mem) in encodings() {
                    if remaining >> code & 1 == 0 { continue; }
                    let (lo, hi) = take_group(&mut remaining, op, code, mem);
                    for other in lo..=hi {
                        assert_ne!(mask & (1 << other), 0);
                        let (_, storage) = encodings().find(|e| e.0 == other).unwrap();
                        assert_eq!(storage.bytes(), mem.bytes());
                        if code == other { continue; }
                        match op {
                            Operation::Number => assert_eq!((code, other), (abi::ELEM_U8, abi::ELEM_U8_CLAMPED)),
                            Operation::Store => assert!(![code, other].contains(&abi::ELEM_U8_CLAMPED)),
                            Operation::Truth => {}
                        }
                    }
                }
                assert_eq!(remaining, 0);
            }
        }
    }

    #[test]
    fn grouped_truth_reads_keep_gaps_in_the_allowed_formats() {
        for mask in [INTEGERS, INTEGERS & !(1 << abi::ELEM_U8), 1 << abi::ELEM_U8_CLAMPED] {
            let mut f = Function::new("flag", Signature::new(vec![Type::I64, Type::I32], vec![Type::I32]));
            let mut b = FunctionBuilder::new(&mut f);
            let entry = b.create_entry_block();
            let (base, kind) = (b.block_params(entry)[0], b.block_params(entry)[1]);
            let miss = b.create_block();
            let flag = read_truth(&mut b, Position::Address(base), (kind, mask), abi::Rules::FALSY_ZERO, miss);
            b.ret(&[flag]);
            b.switch_to_block(miss);
            let wrong = b.iconst(Type::I32, 2);
            b.ret(&[wrong]);
            b.finish();
            lumen_codegen::verify::verify(&f).unwrap();
            for code in 0..=abi::ELEM_U64 {
                let mut env = view(code);
                env.store(DATA, 4, 0xffff_ffff);
                let expect = if mask >> code & 1 != 0 { 1 } else { 2 };
                assert_eq!(run(&f, &mut env, &[DATA, u64::from(code)]).unwrap(), [expect]);
            }
        }
    }

    #[test]
    fn a_fixed_view_checks_the_format_before_testing_an_element() {
        let rules = abi::Rules::FALSY_ZERO.with(abi::Rules::FALSY_NAN);
        for (code, mem) in encodings() {
            let mut f = Function::new("flag", Signature::new(vec![Type::I64], vec![Type::I32]));
            let mut b = FunctionBuilder::new(&mut f);
            let entry = b.create_entry_block();
            let base = b.block_params(entry)[0];
            let miss = b.create_block();
            let (span, _) = Span::checked_format(&mut b, base, 1 << code, miss);
            let index = b.iconst(Type::I64, 1);
            b.guard_in_bounds(index, span.count, miss);
            let flag = read_truth(&mut b, Position::Index(span.start, index), (span.kind, 1_u32 << code), rules, miss);
            b.ret(&[flag]);
            b.switch_to_block(miss);
            let wrong = b.iconst(Type::I32, 2);
            b.ret(&[wrong]);
            b.finish();
            lumen_codegen::verify::verify(&f).unwrap();
            let mut env = view(code);
            let at = DATA + 8 + u64::from(mem.bytes());
            assert_eq!(run(&f, &mut env, &[0]).unwrap(), [0]);
            env.store(at, mem.bytes(), 1);
            assert_eq!(run(&f, &mut env, &[0]).unwrap(), [1]);
            if matches!(mem, MemKind::F32 | MemKind::F64) {
                env.store(at, mem.bytes(), u64::MAX);
                assert_eq!(run(&f, &mut env, &[0]).unwrap(), [0]);
                env.store(at, mem.bytes(), 1 << (8 * mem.bytes() - 1));
                assert_eq!(run(&f, &mut env, &[0]).unwrap(), [0]);
            }
            assert_eq!(run(&f, &mut view(code ^ 1), &[0]).unwrap(), [2]);
        }
    }

    #[test]
    fn loop_entry_checks_the_union_and_each_use_keeps_its_narrower_guards() {
        let bytes = (1 << abi::ELEM_U8) | (1 << abi::ELEM_U8_CLAMPED);
        let mixed = bytes | (1 << abi::ELEM_I32) | (1 << abi::ELEM_F32);
        for (admitted, wanted) in [(bytes, bytes), (mixed, mixed), (mixed, bytes), (bytes, mixed)] {
            let mut f = Function::new("loop", Signature::new(vec![Type::I64, Type::I64], vec![Type::I64]));
            let mut b = FunctionBuilder::new(&mut f);
            let entry = b.create_entry_block();
            let (base, index) = (b.block_params(entry)[0], b.block_params(entry)[1]);
            let (miss, absent) = (b.create_block(), b.create_block());
            let (span, shift) = Span::checked_format(&mut b, base, admitted, absent);
            b.guard_in_bounds(index, span.count, absent);
            let at = Position::scaled(&mut b, span.start, index, shift);
            let formats = Formats { kind: span.kind, wanted, admitted };
            let v = b.iconst(Type::I64, 11);
            write_element(&mut b, at, formats, (v, true), miss);
            // An integer read is narrower than a number store.
            let got = read_as(&mut b, at, formats, true, miss);
            b.ret(&[got]);
            for (block, answer) in [(miss, 2), (absent, 3)] {
                b.switch_to_block(block);
                let result = b.iconst(Type::I64, answer);
                b.ret(&[result]);
            }
            b.finish();
            lumen_codegen::verify::verify(&f).unwrap();
            for (code, mem) in encodings() {
                let mut env = view(code);
                let mut expected = view(code);
                let written = admitted & wanted & (1 << code) != 0;
                let want = if admitted & (1 << code) == 0 { 3 } else if !written || mem == MemKind::F32 { 2 } else { 11 };
                if written {
                    let bits = if mem == MemKind::F32 { u64::from(11.0f32.to_bits()) } else { 11 };
                    expected.store(DATA + 8 + u64::from(mem.bytes()), mem.bytes(), bits);
                }
                assert_eq!(run(&f, &mut env, &[0, 1]).unwrap(), [want], "kind {code}");
                assert_eq!(run(&f, &mut env, &[0, 3]).unwrap(), [3]);
                assert_eq!(env.mem, expected.mem, "kind {code}");
            }
        }
    }

    #[test]
    fn span_widths_reject_gaps_and_large_codes_before_addressing() {
        let mut f = Function::new("width", Signature::new(vec![Type::I64], vec![Type::I64]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let base = b.block_params(entry)[0];
        let miss = b.create_block();
        let (_, shift) = Span::with_shift(&mut b, base, miss);
        b.ret(&[shift]);
        b.switch_to_block(miss);
        let failed = b.iconst(Type::I64, -1);
        b.ret(&[failed]);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        for code in (0..32).chain([u32::MAX]) {
            let expected = encodings().find(|e| e.0 == code).map_or(u64::MAX, |(_, mem)| u64::from(mem.bytes().trailing_zeros()));
            assert_eq!(run(&f, &mut view(code), &[0]).unwrap(), [expected], "format {code}");
        }
    }

    #[test]
    fn a_checked_span_scales_once_for_all_element_widths() {
        let narrow = (1 << abi::ELEM_I32) | (1 << abi::ELEM_F32) | (1 << abi::ELEM_U8);
        assert!(!Position::several_widths(narrow));
        assert!(Position::several_widths(narrow | EXPECTED_WORDS));
        let mut f = Function::new("strides", Signature::new(vec![Type::I64; 2], vec![Type::F64]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let (base, index) = (b.block_params(entry)[0], b.block_params(entry)[1]);
        let miss = b.create_block();
        let (span, shift) = Span::with_shift(&mut b, base, miss);
        b.guard_in_bounds(index, span.count, miss);
        let pos = Position::scaled(&mut b, span.start, index, shift);
        let value = b.f64const(7.0);
        write_element(&mut b, pos, (span.kind, ANY_KIND), (value, false), miss);
        let read = read_as(&mut b, pos, (span.kind, ANY_KIND), false, miss);
        b.ret(&[read]);
        b.switch_to_block(miss);
        let failed = b.f64const(-1.0);
        b.ret(&[failed]);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        for (code, mem) in encodings() {
            let mut env = view(code);
            assert_eq!(run(&f, &mut env, &[0, 2]).unwrap(), [7.0f64.to_bits()]);
            let mut expected = view(code);
            let bits = match mem {
                MemKind::F64 => 7.0f64.to_bits(),
                MemKind::F32 => u64::from(7.0f32.to_bits()),
                _ => 7,
            };
            expected.store(DATA + 8 + 2 * u64::from(mem.bytes()), mem.bytes(), bits);
            assert_eq!(env.mem, expected.mem, "format {code}");
            assert_eq!(run(&f, &mut env, &[0, 3]).unwrap(), [(-1.0f64).to_bits()]);
            assert_eq!(env.mem, expected.mem);
        }
    }

    #[test]
    fn a_clamped_byte_takes_the_nearest_value() {
        let mut f = Function::new("clamped", Signature::new(vec![Type::I64, Type::F64], vec![Type::I32, Type::F64]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let p = b.block_params(entry).to_vec();
        let bail = b.create_block();
        let zero = b.iconst(Type::I64, 0);
        let kind = b.iconst(Type::I32, i64::from(abi::ELEM_U8_CLAMPED));
        write_element(&mut b, Position::Index(p[0], zero), (kind, ANY_KIND), (p[1], false), bail);
        let v = read_element(&mut b, p[0], (kind, ANY_KIND), zero, bail);
        let ok = b.iconst(Type::I32, 1);
        b.ret(&[ok, v]);
        b.switch_to_block(bail);
        let (no, none) = (b.iconst(Type::I32, 0), b.f64const(0.0));
        b.ret(&[no, none]);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        for (given, held) in [(0.0, 0.0), (-3.0, 0.0), (-0.5, 0.0), (0.5, 0.0), (1.5, 2.0), (2.5, 2.0), (254.5, 254.0), (255.5, 255.0), (300.0, 255.0),
            (f64::NAN, 0.0), (f64::INFINITY, 255.0), (f64::NEG_INFINITY, 0.0), (1e300, 255.0)] {
            let mut env = BufferEnv { mem: vec![0xa5; 8] };
            let out = run(&f, &mut env, &[0, f64::to_bits(given)]).unwrap();
            assert_eq!((out[0], f64::from_bits(out[1])), (1, held), "{given}");
            assert_eq!(env.mem[1..], [0xa5; 7]);
        }
    }

    #[test]
    fn late_index_failure_restores_exact_bytes_and_does_not_overrun_the_private_frame() {
        let mut f = Function::new("write", Signature::new(vec![Type::I64; 3], vec![Type::I32]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let args = b.block_params(entry);
        let (view_at, count, frame) = (args[0], args[1], args[2]);
        let undo = Undo::new(&mut b, frame);
        let [head, finish, bail] = std::array::from_fn(|_| b.create_block());
        let index = b.append_block_param(head, Type::I64);
        let zero = b.iconst(Type::I64, 0);
        let one = b.iconst(Type::I64, 1);
        b.jump(head, &[zero]);
        b.switch_to_block(head);
        let more = b.icmp(IntCC::Ult, index, count);
        b.guard(more, finish);
        let n = b.convert(ConvOp::FromUint, Type::F64, index);
        // Repeatedly replace the very same element. Only reverse
        // traversal recovers its original value.
        write_number(&mut b, view_at, (zero, Kind::Int), n, undo, bail);
        let next = b.binary(BinaryOp::Iadd, index, one);
        b.jump(head, &[next]);
        b.switch_to_block(finish);
        let x = b.f64const(7.0);
        write_number(&mut b, view_at, (count, Kind::Int), x, undo, bail);
        let ok = b.iconst(Type::I32, 0);
        b.ret(&[ok]);
        b.switch_to_block(bail);
        undo.restore(&mut b);
        let failed = b.iconst(Type::I32, 1);
        b.ret(&[failed]);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        for (code, mem) in ELEMENTS {
            for n in [2, 3, 5, 129] {
                let mut env = view(code);
                let frame = env.mem.len();
                env.mem.resize(frame + Undo::BYTES as usize + 8, 0xa5);
                env.store(offset_of!(abi::PackedView, flags) as u64, 4, u64::from(abi::TYPED_LENIENT));
                env.store(DATA + 8, 8, 0x7ff000007f80005b);
                let before = env.mem.clone();
                let result = run(&f, &mut env, &[0, n, frame as u64]).unwrap();
                if n == 2 {
                    assert_eq!(result, [0]);
                    let bits = match mem { MemKind::F64 => 1.0f64.to_bits(), MemKind::F32 => u64::from(1.0f32.to_bits()), _ => 1 };
                    assert_eq!(env.load(DATA + 8, mem.bytes()), bits);
                } else {
                    assert_eq!(result, [1]);
                    assert_eq!(&env.mem[..frame], &before[..frame]);
                }
                assert_eq!(&env.mem[frame + Undo::BYTES as usize..], &[0xa5; 8]);
            }
        }
    }

    #[test]
    fn a_packed_read_lets_go_of_a_shared_object_and_leaves_a_last_owner() {
        const OBJECT: u64 = 320;
        for mode in [Access::ReadTagged, Access::ReadDouble] {
            let f = helper(mode);
            for (owners, taken) in [(3u64, true), (1, false)] {
                let mut env = view(abi::ELEM_F64);
                env.store(OBJECT, 4, owners);
                env.store(SLOT, 4, u64::from(abi::REF));
                env.store(SLOT + u64::from(abi::BITS_OFFSET), 8, OBJECT);
                let before = env.mem.clone();
                assert_eq!(hit(&f, &mut env, 0), taken);
                if taken {
                    assert_eq!(env.load(OBJECT, 4), owners - 1);
                    assert_eq!(env.load(SLOT, 4), u64::from(abi::NUM));
                } else {
                    assert_eq!(env.mem, before);
                }
                assert!(!hit(&f, &mut env, 3), "past the end");
            }
        }
    }

    #[test]
    fn dynamic_packed_reads_use_the_current_backing_and_result_policy() {
        let read = helper(Access::ReadTagged);
        let double = helper(Access::ReadDouble);
        for (code, size, number) in [
            (abi::ELEM_I8, 1, -1i64), (abi::ELEM_U8, 1, 255), (abi::ELEM_I16, 2, -1),
            (abi::ELEM_U16, 2, 65535), (abi::ELEM_I32, 4, -1), (abi::ELEM_U32, 4, 4294967295),
        ] {
            let mut env = view(code);
            env.store(DATA + 8 + size, size as u32, u64::MAX);
            env.store(SLOT + 4, 4, 17);
            assert!(hit(&read, &mut env, 1));
            assert_eq!(env.load(SLOT, 8), u64::from(abi::INT));
            assert_eq!(env.load(SLOT + 8, 8), number as u64);
            assert!(hit(&double, &mut env, 1));
            assert_eq!(env.load(SLOT, 8), u64::from(abi::NUM));
            assert_eq!(env.load(SLOT + 8, 8), (number as f64).to_bits());
            env.store(160, 8, DATA + 64);
            assert!(hit(&read, &mut env, 1));
            assert_eq!(env.load(SLOT + 8, 8), 0);
            for i in [3, u64::MAX] { assert!(!hit(&read, &mut env, i)); }
            env.store(168, 8, 8 + size * 2 - 1);
            assert!(!hit(&read, &mut env, 1));
            env.store(168, 8, 0);
            assert!(!hit(&read, &mut env, 0));
        }
    }

    #[test]
    fn numeric_view_parameters_check_indices_and_reread_the_buffer() {
        use lumen_codegen::InstData;
        let mut f = Function::new("gather", Signature::new(vec![Type::I64, Type::F64], vec![Type::I32, Type::F64]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let args = b.block_params(entry);
        let (address, index) = (args[0], args[1]);
        let miss = b.create_block();
        let x = read_number(&mut b, address, (index, Kind::Num), miss);
        let ok = b.iconst(Type::I32, 0);
        b.ret(&[ok, x]);
        b.switch_to_block(miss);
        let retry = b.iconst(Type::I32, 1);
        let zero = b.f64const(0.0);
        b.ret(&[retry, zero]);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        assert!(super::super::super::super::regions::length_loads(&f).is_empty());
        let limit = offset_of!(abi::PackedView, limit) as i32;
        let limits = f.layout.iter().flat_map(|b| &f.blocks[b.index()].insts).filter(|&&i| {
            matches!(*f.inst(i), InstData::Load { kind: MemKind::I64U32, addr, offset } if addr == address && offset == limit)
        });
        assert_eq!(limits.count(), 1);
        let mut env = view(abi::ELEM_U8);
        env.store(DATA + 9, 1, 197);
        env.store(DATA + 41, 1, 39);
        let access = |e: &mut BufferEnv, key: f64| run(&f, e, &[0, key.to_bits()]).unwrap();
        assert_eq!(access(&mut env, 1.0), [0, 197.0_f64.to_bits()]);
        env.store(160, 8, DATA + 32);
        assert_eq!(access(&mut env, 1.0), [0, 39.0_f64.to_bits()]);
        for bad in [-1.0, 1.5, 3.0, f64::NAN, f64::INFINITY] { assert_eq!(access(&mut env, bad)[0], 1); }
        env.store(168, 8, 8);
        assert_eq!(access(&mut env, 0.0)[0], 1);
        // Only read the first bytes of a synthetic large view. The whole
        // fixed view must still fit, even at the unsigned ABI limit.
        let max = u64::from(u32::MAX);
        env.store(limit as u64, 4, max);
        env.store(168, 8, 8 + max - 1);
        assert_eq!(access(&mut env, 1.0)[0], 1);
        env.store(168, 8, 8 + max);
        assert_eq!(access(&mut env, 1.0), [0, 39.0_f64.to_bits()]);
        env.store(offset_of!(abi::PackedView, flags) as u64, 4, u64::from(abi::TYPED_TRACKING));
        env.store(168, 8, MemFlags::MAX_LENGTH + 1);
        assert_eq!(access(&mut env, max as f64)[0], 1);
    }

    /// The object whose view is at 0.
    const OBJECT: u64 = 216;

    /// Give it `count` elements at `data`: as a list has them itself, or in its view.
    fn show(env: &mut BufferEnv, own: bool, data: u64, count: u64) {
        let items = OBJECT + u64::from(abi::LIST_ITEMS);
        env.store(OBJECT + u64::from(abi::RECORD_SHAPE), 8, if own { abi::PLAIN_LIST } else { 0 });
        env.store(items, 8, if own { data } else { 0 });
        env.store(items + abi::LIST_LENGTH_OFFSET as u64, 8, if own { count } else { 0 });
        env.store(offset_of!(abi::Direct, readable) as u64, 4, if own { 0 } else { count });
        env.store(offset_of!(abi::Direct, data) as u64, 8, if own { 0 } else { data });
    }

    #[test]
    fn borrowed_truth_handles_both_containers_and_retries_for_a_hole() {
        let mut f = Function::new("test", Signature::new(vec![Type::I64], vec![Type::I32]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let address = b.block_params(entry)[0];
        let index = b.f64const(1.0);
        let miss = b.create_block();
        let rules = abi::Rules::FALSY_ZERO.with(abi::Rules::FALSY_NAN);
        let library = crate::ir::Library::default();
        let v = borrowed_scalar(&mut b, Elements::Of(address), (index, Kind::Num), Some((&library, rules)), miss);
        b.ret(&[v]);
        b.switch_to_block(miss);
        let retry = b.iconst(Type::I32, 2);
        b.ret(&[retry]);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let mut env = view(abi::ELEM_U8);
        let marker = offset_of!(abi::Direct, length) as u64;
        env.store(marker, 8, abi::PACKED_VIEW);
        for (byte, want) in [(0, 0), (211, 1)] {
            env.store(DATA + 9, 1, byte);
            assert_eq!(run(&f, &mut env, &[OBJECT]).unwrap(), [want]);
        }
        env.store(marker, 8, 0);
        let item = DATA + u64::from(abi::WORD_BYTES);
        for own in [false, true] {
            show(&mut env, own, DATA, 2);
            for (tag, bits, want) in [
                (abi::NUM, f64::NAN.to_bits(), 0), (abi::NUM, (-0.0f64).to_bits(), 0),
                (abi::BOOL, 1, 1), (abi::NIL, 0, 0), (abi::HOLE, 0, 2),
            ] {
                env.store(item, 4, u64::from(tag));
                env.store(item + 8, 8, bits);
                assert_eq!(run(&f, &mut env, &[OBJECT]).unwrap(), [want]);
            }
        }
    }

    #[test]
    fn a_kept_container_has_elements_only_of_the_kinds_that_were_expected() {
        const WORD: u64 = 200;
        const LIST: u64 = 320;
        let (bytes, floats) = (1 << abi::ELEM_U8, 1 << abi::ELEM_F64);
        for (kinds, list, view_of_bytes) in [
            (ANY_KIND, true, true), (EXPECTED_WORDS, true, false), (bytes, false, true), (floats, false, false),
            (bytes | floats, false, true), (EXPECTED_WORDS | floats, true, false), (EXPECTED_WORDS | bytes, true, true),
        ] {
            let mut f = Function::new("kept", Signature::new(vec![Type::I64, Type::F64], vec![Type::I32, Type::F64]));
            let mut b = FunctionBuilder::new(&mut f);
            let entry = b.create_entry_block();
            let args = b.block_params(entry);
            let (word, index) = (args[0], args[1]);
            let miss = b.create_block();
            let span = Span::kept(&mut b, word, false, kinds);
            let x = borrowed_scalar(&mut b, Elements::Kept(span), (index, Kind::Num), None, miss);
            let ok = b.iconst(Type::I32, 0);
            b.ret(&[ok, x]);
            b.switch_to_block(miss);
            let retry = b.iconst(Type::I32, 1);
            let zero = b.f64const(0.0);
            b.ret(&[retry, zero]);
            b.finish();
            lumen_codegen::verify::verify(&f).unwrap();
            let read = |env: &mut BufferEnv, key: f64| run(&f, env, &[WORD, key.to_bits()]).unwrap();
            let given = |there: bool, value: f64| if there { [0, value.to_bits()] } else { [1, 0] };

            let mut env = view(abi::ELEM_U8);
            env.store(WORD, 4, u64::from(abi::REF));
            env.store(WORD + u64::from(abi::BITS_OFFSET), 8, OBJECT);
            let marker = offset_of!(abi::Direct, length) as u64;
            env.store(marker, 8, abi::PACKED_VIEW);
            env.store(DATA + 9, 1, 197);
            assert_eq!(read(&mut env, 1.0), given(view_of_bytes, 197.0), "{kinds:x}");
            assert_eq!(read(&mut env, 3.0), [1, 0]);

            env.store(marker, 8, 0);
            env.store(LIST + 16, 4, u64::from(abi::NUM));
            env.store(LIST + 16 + u64::from(abi::BITS_OFFSET), 8, (-2.5_f64).to_bits());
            for own in [false, true] {
                show(&mut env, own, LIST, 2);
                assert_eq!(read(&mut env, 1.0), given(list, -2.5), "{kinds:x}");
                assert_eq!(read(&mut env, 0.0), [1, 0]);
                assert_eq!(read(&mut env, 2.0), [1, 0]);
            }

            env.store(WORD, 4, u64::from(abi::NIL));
            assert_eq!(read(&mut env, 1.0), [1, 0]);
        }
    }

    #[test]
    fn integers_of_a_view_lie_in_the_range_of_its_kinds() {
        let one = |code: u32| integers(1 << code);
        assert_eq!(one(abi::ELEM_U8), Some(Range::new(0, 255)));
        assert_eq!(one(abi::ELEM_I16), Some(Range::new(-32768, 32767)));
        assert_eq!(integers(1 << abi::ELEM_I32 | 1 << abi::ELEM_U32), Some(Range::WORD));
        assert_eq!((one(abi::ELEM_F32), integers(ANY_KIND), integers(EXPECTED_WORDS), integers(0)), (None, None, None, None));
    }

    #[test]
    fn borrowed_number_accepts_a_live_view_or_a_checked_numeric_list_item() {
        let mut f = Function::new("borrow", Signature::new(vec![Type::I64, Type::F64], vec![Type::I32, Type::F64]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let args = b.block_params(entry);
        let (address, index) = (args[0], args[1]);
        let miss = b.create_block();
        let x = borrowed_scalar(&mut b, Elements::Of(address), (index, Kind::Num), None, miss);
        let ok = b.iconst(Type::I32, 0);
        b.ret(&[ok, x]);
        b.switch_to_block(miss);
        let retry = b.iconst(Type::I32, 1);
        let zero = b.f64const(0.0);
        b.ret(&[retry, zero]);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let access = |e: &mut BufferEnv, key: f64| {
            let before = e.mem.clone();
            let result = run(&f, e, &[OBJECT, key.to_bits()]).unwrap();
            assert_eq!(before, e.mem);
            result
        };
        let mut env = view(abi::ELEM_U8);
        let marker = offset_of!(abi::Direct, length) as u64;
        env.store(marker, 8, abi::PACKED_VIEW);
        env.store(DATA + 9, 1, 197);
        assert_eq!(access(&mut env, 1.0), [0, 197.0_f64.to_bits()]);
        env.store(168, 8, 8);
        assert_eq!(access(&mut env, 1.0)[0], 1);
        env.store(marker, 8, 0);
        let item = DATA + u64::from(abi::WORD_BYTES);
        for own in [false, true] {
            show(&mut env, own, DATA, 2);
            env.store(item, 4, u64::from(abi::NUM));
            env.store(item + 8, 8, (-0.0f64).to_bits());
            assert_eq!(access(&mut env, 1.0), [0, (-0.0f64).to_bits()]);
            for i in [2.0, -1.0, 0.1, f64::NAN] { assert_eq!(access(&mut env, i)[0], 1); }
            for kind in [abi::HOLE, abi::NIL, abi::INT, abi::TEXT] {
                env.store(item, 4, u64::from(kind));
                assert_eq!(access(&mut env, 1.0)[0], 1);
            }
        }
    }

    #[test]
    fn unboxed_stores_match_tagged_stores_for_all_formats_and_bounds() {
        let tagged = helper(Access::Write);
        let unboxed = helper(Access::WriteNumber);
        for code in 0..=abi::ELEM_U64 {
            for flags in [0, abi::TYPED_LENIENT] {
                for (i, value) in [(0, -258.5_f64), (2, 1.5), (3, 42.0)] {
                    let mut a = view(code);
                    a.store(offset_of!(abi::PackedView, flags) as u64, 4, u64::from(flags));
                    a.store(SLOT, 4, u64::from(abi::NUM));
                    a.store(SLOT + 8, 8, value.to_bits());
                    let mut b = BufferEnv { mem: a.mem.clone() };
                    let status = run(&unboxed, &mut b, &[0, i, value.to_bits()]).unwrap();
                    assert_eq!(status, run(&tagged, &mut a, &[0, i, SLOT]).unwrap());
                    assert_eq!(a.mem, b.mem, "format {code}, flags {flags}, index {i}");
                }
            }
        }
    }

    #[test]
    fn an_inferred_format_still_checks_the_actual_view_before_writing() {
        let mut f = Function::new("store", signature(Access::WriteNumber));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let p = b.block_params(entry).to_vec();
        let miss = b.create_block();
        let done = packed_access_for(&mut b, (p[0], 1 << abi::ELEM_U8), p[1], Some(p[2]), false, None, miss);
        for (block, status) in [(miss, 0), (done, 1)] {
            b.switch_to_block(block);
            let result = b.iconst(Type::I32, status);
            b.ret(&[result]);
        }
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        for (code, _) in encodings() {
            let mut env = view(code);
            env.store(offset_of!(abi::PackedView, flags) as u64, 4, u64::from(abi::TYPED_LENIENT));
            let mut expected = env.mem.clone();
            let matches = code == abi::ELEM_U8;
            if matches { expected[DATA as usize + 9] = 1; }
            assert_eq!(run(&f, &mut env, &[0, 1, 257.0f64.to_bits()]).unwrap(), [u64::from(matches)]);
            assert_eq!(env.mem, expected);
        }
    }

    #[test]
    fn shortened_fixed_views_decline_even_reads_and_writes_in_the_prefix() {
        let read = helper(Access::ReadDouble);
        let write = helper(Access::Write);
        let mut env = view(abi::ELEM_I32);
        env.store(SLOT, 4, u64::from(abi::NUM));
        env.store(SLOT + 8, 8, 23.0_f64.to_bits());
        let flags = offset_of!(abi::PackedView, flags) as u64;
        env.store(flags, 4, u64::from(abi::TYPED_LENIENT));
        env.store(168, 8, 8 + 4 * 3 - 1);
        assert!(!hit(&write, &mut env, 0));
        assert!(!hit(&read, &mut env, 0));
        env.store(flags, 4, u64::from(abi::TYPED_LENIENT | abi::TYPED_TRACKING));
        env.store(offset_of!(abi::PackedView, limit) as u64, 4, u64::from(u32::MAX));
        assert!(hit(&write, &mut env, 1));
        assert!(hit(&read, &mut env, 1));
        assert_eq!(env.load(SLOT + 8, 8), 23.0_f64.to_bits());
        assert!(!hit(&read, &mut env, 2));
    }

    #[test]
    fn dynamic_packed_values_bail_before_conversion_or_release() {
        let read = helper(Access::ReadTagged);
        let write = helper(Access::Write);
        let mut env = view(abi::ELEM_U8);
        env.store(SLOT, 4, u64::from(abi::NUM));
        env.store(SLOT + 8, 8, (-257.7_f64).to_bits());
        assert!(!hit(&write, &mut env, 1));
        env.store(offset_of!(abi::PackedView, flags) as u64, 4, u64::from(abi::TYPED_LENIENT));
        assert!(hit(&write, &mut env, 1));
        assert_eq!(env.load(DATA + 9, 1), 255);
        assert!(!hit(&write, &mut env, 3));
        env.store(SLOT, 4, u64::from(abi::REF));
        env.store(SLOT + 8, 8, 320);
        env.store(320, 4, 1);
        assert!(!hit(&read, &mut env, 1));
        assert!(!hit(&write, &mut env, 1));
        env.store(SLOT, 4, u64::from(abi::INT));
        env.store(SLOT + 8, 8, i64::MAX as u64);
        assert!(!hit(&write, &mut env, 1));
        let mut env = view(abi::ELEM_F64);
        env.store(SLOT, 4, u64::from(abi::NUM));
        env.store(SLOT + 8, 8, (-0.0_f64).to_bits());
        assert!(hit(&write, &mut env, 2));
        assert_eq!(env.load(DATA + 24, 8), (-0.0_f64).to_bits());
        env.store(SLOT, 8, 0);
        assert!(hit(&read, &mut env, 2));
        assert_eq!(env.load(SLOT, 8), u64::from(abi::NUM));
        assert_eq!(env.load(SLOT + 8, 8), (-0.0_f64).to_bits());
    }
}
