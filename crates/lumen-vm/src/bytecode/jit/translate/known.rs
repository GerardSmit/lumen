//! What the way here tells of packed words: past a guard that a word is of a value with some tag, that
//! is known of it (`FunctionBuilder::learn`). It is not tested again then, and a value that holds no
//! handle takes no part in counting references.
use super::super::{emit, FieldValues, MayWrite};
use super::inline::Iv;
use super::{Tr, PAYLOAD, V};
use crate::bytecode::Lang;
use crate::exec::native::PTR;
use crate::value::PackLayoutInfo;
use crate::value::VmValue;
use lumen_codegen::{BinaryOp, Block, ConvOp, InstData, IntCC, MemFlags, MemKind, Type, UnaryOp};

/// Beside the tag: it is a number other than NaN.
const ORDERED: u64 = 1 << 8;
/// Beside the tags: where it is a number, that is an integer of 32 bits and not negative zero.
const WHOLE: u64 = 1 << 10;
/// In place of the tag: the value has one of those whose bits are from [`TAGS`] on.
const SOME: u64 = 1 << 9;
const TAGS: u32 = 16;
/// Every tag that [`SOME`] can name.
const ALL: u64 = (1 << (64 - TAGS)) - 1;

/// What a condition tells of the word `of`: where it holds, and where it does not. It is so wherever the
/// condition is, whatever else is known there.
#[derive(Clone, Copy)]
pub(super) struct Proof {
    of: V,
    yes: Option<u64>,
    no: Option<u64>,
}

/// What is learnt of a word with one of `tags`.
fn one_of(tags: u64) -> Option<u64> {
    if tags.is_power_of_two() {
        Some(tags.trailing_zeros().into())
    } else {
        (tags & !ALL == 0 && tags != 0).then_some(SOME | tags << TAGS)
    }
}

/// The tags that a word has of which `what` was learnt.
fn tags_of(what: u64) -> u64 {
    if what & SOME != 0 { what >> TAGS } else { 1 << (what as u8) }
}

/// How deep an expression of numbers is looked into.
const DEPTH: u32 = 6;

impl<L: Lang> Tr<'_, '_, L> {
    /// Where `cond` holds, the word `w` is of a value with the tag `tag`: an `ordered` one is no NaN.
    pub(super) fn tells(&mut self, cond: V, w: V, tag: u8, ordered: bool) {
        let yes = Some(u64::from(tag) | if ordered { ORDERED } else { 0 });
        self.proofs.insert(cond.0, Proof { of: w, yes, no: None });
    }

    /// `cond` is whether the tag of the word `w` is in `tags`.
    pub(super) fn decides(&mut self, cond: V, w: V, tags: u64) {
        if self.fb.func.const_bits(cond).is_none() {
            self.proofs.insert(cond.0, Proof { of: w, yes: one_of(tags), no: one_of(ALL & !tags) });
        }
    }

    /// `not` is whether `cond` does not hold.
    pub(super) fn negates(&mut self, not: V, cond: V) {
        if let Some(&Proof { of, yes, no }) = self.proofs.get(&cond.0) {
            self.proofs.insert(not.0, Proof { of, yes: no, no: yes });
        }
    }

    /// `cond` holds from here on.
    pub(super) fn holds(&mut self, cond: V) {
        self.went(cond, true);
    }

    /// `cond` holds from here on, or it does not.
    pub(super) fn went(&mut self, cond: V, holds: bool) {
        let Some(&Proof { of, yes, no }) = self.proofs.get(&cond.0) else { return };
        let Some(what) = (if holds { yes } else { no }) else { return };
        let whole = self.is_whole_word(of);
        let both = self.fb.learnt(of).map(|before| (before, tags_of(before) & tags_of(what)));
        match both {
            // It was known to be one of fewer.
            Some((before, tags)) if what & ORDERED == 0 && tags != 0 => {
                if tags != tags_of(before) {
                    self.learn_tags(of, tags);
                }
            }
            _ => self.fb.learn(of, what),
        }
        if whole {
            self.learn_whole(of);
        }
    }

    /// The tags that `v` may have at the end of the block `b`, where that is known.
    pub(super) fn tags_at(&self, v: Iv, b: Block) -> Option<u64> {
        let tag = match v {
            Iv::Word(w, words) => return self.word_tags_at(&words.layout, w, b),
            Iv::Nil => self.spec.nil_tag,
            Iv::Num(_) => self.spec.num_tag,
            Iv::Bool(_) => <L::Value as VmValue>::BOOL_TAG,
            v => self.unmade_tag(v)?,
        };
        Some(1 << tag)
    }

    /// The value of the word `w` has one of `tags` from here on.
    pub(super) fn learn_tags(&mut self, w: V, tags: u64) {
        if let Some(what) = one_of(tags) {
            self.fb.learn(w, what);
        }
    }

    /// The word `w`, of which the tags are known, is of an integer of 32 bits and not negative zero from here
    /// on, where it is of a number.
    pub(super) fn learn_whole(&mut self, w: V) {
        if let Some(what) = self.fb.learnt(w) {
            self.fb.learn(w, what | WHOLE | ORDERED);
        }
    }

    fn is_whole_word(&self, w: V) -> bool {
        self.fb.learnt(w).is_some_and(|what| what & WHOLE != 0)
    }

    /// The handle in the word `w`, which is only used where `w` holds one.
    pub(super) fn handle_of_word(&mut self, lay: &PackLayoutInfo, w: V) -> V {
        let mask = self.i64c(lay.payload_mask as i64);
        // Loads and stores take the bits above the handle off themselves where it is known what they are.
        let may = self.fb.current_block().and_then(|b| self.word_tags_at(lay, w, b)).map(|tags| tags & self.inline_handles_of(*lay));
        let bits = lay.top().map(|(shift, top)| top << shift).filter(|_| PTR == Type::I64 && !self.aot);
        let sure = may.filter(|tags| tags.is_power_of_two()).and_then(|tags| lay.by_tag.get(tags.trailing_zeros() as usize).copied());
        let Some(bits) = bits.filter(|&bits| sure == Some(bits)) else { return self.fb.binary(BinaryOp::Band, w, mask) };
        match self.fb.func.def_of(w) {
            // A word made of a handle.
            Some(&InstData::Binary { op: BinaryOp::Bor, args: [handle, top] }) if self.fb.func.const_bits(top) == Some(bits) => {
                self.fb.binary(BinaryOp::Band, handle, mask)
            }
            _ => {
                let less = self.i64c(bits.wrapping_neg() as i64);
                self.fb.binary(BinaryOp::Iadd, w, less)
            }
        }
    }

    /// The number that the word `w` of one is.
    pub(super) fn number_of(&mut self, w: V) -> V {
        let n = self.fb.convert(ConvOp::Bitcast, Type::F64, w);
        if !self.is_whole_word(w) {
            return n;
        }
        let int = self.fb.convert(ConvOp::ToSintWhole, Type::I32, n);
        self.fb.convert(ConvOp::FromSint, Type::F64, int)
    }

    /// Whether the number `n` is known to be an integer of 32 bits and not negative zero.
    fn is_whole(&self, n: V) -> bool {
        let f = &*self.fb.func;
        match f.const_bits(n) {
            Some(bits) => crate::table::f64_exact_i32(f64::from_bits(bits)),
            None => f.exact_i32_source(n).is_some(),
        }
    }

    /// Whether the number `n` is one. No word of another value looks like one either.
    pub(super) fn whole_test(&mut self, n: V) -> V {
        if self.is_whole(n) {
            return self.i32c(1);
        }
        let int = self.fb.convert(ConvOp::ToSintAny, Type::I32, n);
        let back = self.fb.convert(ConvOp::FromSint, Type::F64, int);
        let (back, bits) = (self.fb.convert(ConvOp::Bitcast, Type::I64, back), self.fb.convert(ConvOp::Bitcast, Type::I64, n));
        self.fb.icmp(IntCC::Eq, back, bits)
    }

    /// Whether `v` is one of the values that `may` be written whatever is noted.
    fn allowed(&mut self, v: Iv, may: &MayWrite) -> Option<V> {
        let num = 1 << self.spec.num_tag;
        let others = may.tags & !num;
        if !may.whole || may.tags & num == 0 {
            return self.has_tag(v, may.tags);
        }
        match v {
            Iv::Num(n) => Some(self.whole_test(n)),
            Iv::Word(w, words) => {
                let b = self.fb.current_block()?;
                if self.is_whole_word(w) || self.word_tags_at(&words.layout, w, b).is_some_and(|tags| tags & num == 0) {
                    return self.has_tag(v, may.tags);
                }
                let n = self.fb.convert(ConvOp::Bitcast, Type::F64, w);
                let whole = self.whole_test(n);
                if others == 0 {
                    return Some(whole);
                }
                let other = self.in_tags(v, others)?;
                Some(self.fb.binary(BinaryOp::Bor, whole, other))
            }
            Iv::Reg(_) | Iv::Mem(..) => {
                let (tag, n) = self.tag_and_number(v)?;
                let broken = self.broken(tag, n);
                let is = self.has_tag(v, may.tags)?;
                let whole = emit::not(&mut self.fb, broken);
                Some(self.fb.binary(BinaryOp::Band, is, whole))
            }
            _ => self.has_tag(v, may.tags),
        }
    }

    /// The tag in memory of `v`, and its number if it is one.
    fn tag_and_number(&mut self, v: Iv) -> Option<(V, V)> {
        Some(match v {
            Iv::Reg(r) => (self.tag(r), self.payload_f64(r)),
            Iv::Mem(p, o) => (self.fb.load(MemKind::I32U8, p, o), self.fb.load(MemKind::F64, p, o + PAYLOAD)),
            _ => return None,
        })
    }

    /// Whether a value of `tag` is a number, `n` then, that [`MayWrite::whole`] leaves out.
    pub(super) fn broken(&mut self, tag: V, n: V) -> V {
        let (number, whole) = (self.is_tag(tag, self.spec.num_tag), self.whole_test(n));
        let not = emit::not(&mut self.fb, whole);
        self.fb.binary(BinaryOp::Band, number, not)
    }

    /// The tags that the value of the word `w` may have at the end of the block `b`, where that is known.
    fn word_tags_at(&self, lay: &PackLayoutInfo, w: V, b: Block) -> Option<u64> {
        match self.fb.func.const_bits(w) {
            Some(bits) => lay.tag_of(bits).filter(|&t| t < 64).map(|t| 1 << t),
            None => self.fb.learnt_at(w, b).map(tags_of),
        }
    }

    /// Whether the tag of the word `w` is in `tags`, where the ones it may have leave at most one word to
    /// compare it with.
    pub(super) fn among(&mut self, lay: &PackLayoutInfo, w: V, tags: u64) -> Option<V> {
        let may = self.word_tags_at(lay, w, self.fb.current_block()?)?;
        let (yes, no) = (may & tags, may & !tags);
        if yes == 0 || no == 0 {
            return Some(self.i32c((no == 0).into()));
        }
        // Such a value is all that its tag tells.
        let units = 1 << self.spec.nil_tag | self.spec.null_tag.map_or(0, |t| 1 << t);
        let (one, cc) = match () {
            () if yes & units != 0 && yes.is_power_of_two() => (yes, IntCC::Eq),
            () if no & units != 0 && no.is_power_of_two() => (no, IntCC::Ne),
            () => return None,
        };
        let unit = self.i64c(*lay.by_tag.get(one.trailing_zeros() as usize)? as i64);
        let is = self.fb.icmp(cc, w, unit);
        self.decides(is, w, if cc == IntCC::Eq { one } else { ALL & !one });
        Some(is)
    }

    /// Whether the tag of `v` is in `tags`, that of numbers maybe.
    fn has_tag(&mut self, v: Iv, tags: u64) -> Option<V> {
        let Iv::Word(w, words) = v else { return self.in_tags(v, tags) };
        let lay = words.layout;
        if let Some(is) = self.among(&lay, w, tags) {
            return Some(is);
        }
        let num = 1 << lay.num_tag;
        if tags & num == 0 {
            return self.in_tags(v, tags);
        }
        let is = self.word_is_num(lay, w);
        if tags == num {
            return Some(is);
        }
        let other = self.in_tags(v, tags & !num)?;
        Some(self.fb.binary(BinaryOp::Bor, is, other))
    }

    /// Guard that code may write `v` where it `may` write such values.
    pub(super) fn guard_write(&mut self, v: Iv, may: &MayWrite, miss: Block) -> Option<()> {
        if may.is_any() {
            return Some(());
        }
        let is = self.allowed(v, may)?;
        if self.fb.func.const_bits(is).is_some_and(|k| k != 0) {
            return Some(());
        }
        if may.now.is_empty() {
            self.guard_or(is, miss);
            if let Iv::Word(w, words) = v {
                let known = self.fb.current_block().and_then(|b| self.word_tags_at(&words.layout, w, b));
                let whole = may.whole || self.is_whole_word(w);
                self.learn_tags(w, known.map_or(may.tags, |known| known & may.tags));
                if whole {
                    self.learn_whole(w);
                }
            }
            return Some(());
        }
        let (other, on) = (self.fb.create_block(), self.fb.create_block());
        self.fb.brif(is, on, &[], other, &[]);
        self.fb.switch_to_block(other);
        self.fb.mark_cold();
        let tag = match v {
            Iv::Word(w, words) => {
                let tag = self.unpack(words.layout, w, miss)?.2;
                self.fb.convert(ConvOp::Wrap, Type::I32, tag)
            }
            Iv::Reg(r) => self.tag(r),
            Iv::Mem(p, o) => self.fb.load(MemKind::I32U8, p, o),
            v => {
                let of = (0..64).find(|&t| self.has_tag(v, 1 << t).and_then(|is| self.fb.func.const_bits(is)).is_some_and(|k| k != 0))?;
                self.i32c(of)
            }
        };
        let number = match v {
            Iv::Num(n) => Some(n),
            Iv::Word(w, _) => Some(self.fb.convert(ConvOp::Bitcast, Type::F64, w)),
            v => self.tag_and_number(v).map(|(_, n)| n),
        };
        self.guard_noted(tag, number, may, miss);
        self.fb.jump(on, &[]);
        self.fb.switch_to_block(on);
        Some(())
    }

    /// Guard that a value of `tag`, which is `number` if it is one, may be written by what is noted now.
    pub(super) fn guard_noted(&mut self, tag: V, number: Option<V>, may: &MayWrite, miss: Block) {
        let tag = match number.filter(|_| may.whole) {
            Some(n) => {
                let (broken, bit) = (self.broken(tag, n), self.i32c(MayWrite::BROKEN.into()));
                self.fb.select(broken, bit, tag)
            }
            None => tag,
        };
        let mut all = self.i32c(1);
        for &at in &may.now {
            let at = self.ptrc(at as i64);
            let noted = self.fb.load_with(MemKind::I32U16, at, 0, MemFlags::DEFAULT.notrap());
            let has = self.fb.binary(BinaryOp::Ushr, noted, tag);
            all = self.fb.binary(BinaryOp::Band, all, has);
        }
        self.guard_or(all, miss);
    }

    /// What there is to know of the values of the field that `cells` find.
    pub(super) fn field_values(&self, cells: *const std::cell::Cell<L::Ic>) -> FieldValues {
        let Some(values) = L::JIT_FIELD.and_then(|f| f.values) else { return FieldValues::FREE };
        match self.host.filter(|_| !self.aot) {
            Some(host) => values(std::ptr::from_ref(host).cast(), cells),
            None => FieldValues::UNKNOWN,
        }
    }

    /// The word that `read` finds in the field that `cells` tell of, or a number that it computes with `number`,
    /// and the tags of its value where they are known. Both go to `miss`.
    pub(super) fn field_word(
        &mut self, cells: *const std::cell::Cell<L::Ic>, number: bool, miss: Block, read: impl FnOnce(&mut Self) -> Option<V>,
    ) -> Option<(V, Option<u64>)> {
        let values = self.field_values(cells);
        let tags = values.reads.filter(|_| self.guard_given(miss));
        let tags = tags.map(|tags| if number { tags | 1 << self.spec.num_tag } else { tags });
        let w = read(self)?;
        if let Some(tags) = tags {
            self.learn_tags(w, tags);
            if values.whole && !number {
                self.learn_whole(w);
            }
        }
        Some((w, tags))
    }

    /// The tag of the value that the word `w` is of, where the way here tells.
    pub(super) fn word_tag(&self, lay: &PackLayoutInfo, w: V) -> Option<u8> {
        self.word_tag_at(lay, w, self.fb.current_block()?)
    }

    /// The same at the end of the block `b`.
    pub(super) fn word_tag_at(&self, lay: &PackLayoutInfo, w: V, b: Block) -> Option<u8> {
        self.word_tags_at(lay, w, b).filter(|tags| tags.is_power_of_two()).map(|tags| tags.trailing_zeros() as u8)
    }

    /// Whether the value of the word `w` is known, at the end of the block `b`, to hold no handle.
    pub(super) fn is_plain_at(&self, lay: &PackLayoutInfo, w: V, b: Block) -> bool {
        self.word_tags_at(lay, w, b).is_some_and(|tags| tags & !(self.spec.trivial | 1 << lay.num_tag) == 0)
    }

    pub(super) fn is_plain(&self, lay: &PackLayoutInfo, w: V) -> bool {
        self.fb.current_block().is_some_and(|b| self.is_plain_at(lay, w, b))
    }

    /// The word that the number `n` was taken from.
    pub(super) fn word_of_number(&self, lay: &PackLayoutInfo, n: V) -> Option<V> {
        match self.fb.func.def_of(self.fb.func.whole_source(n).unwrap_or(n))? {
            &InstData::Convert { op: ConvOp::Bitcast, to: Type::F64, arg } => (self.word_tag(lay, arg) == Some(lay.num_tag)).then_some(arg),
            _ => None,
        }
    }

    /// Whether the way here tells that the number `n` is no NaN.
    pub(super) fn is_ordered(&self, n: V) -> bool {
        self.ordered_within(n, DEPTH)
    }

    fn ordered_within(&self, n: V, depth: u32) -> bool {
        let f = &*self.fb.func;
        if let Some(bits) = f.const_bits(n) {
            return !f64::from_bits(bits).is_nan();
        }
        if f.is_int_to_float(n) {
            return true;
        }
        let of = |v: V| depth != 0 && self.ordered_within(v, depth - 1);
        let finite = |v: V| f.const_bits(v).map(f64::from_bits).filter(|x| x.is_finite());
        match f.def_of(n) {
            Some(&InstData::Convert { op: ConvOp::Bitcast, arg, .. }) => self.fb.learnt(arg).is_some_and(|what| what & ORDERED != 0),
            // Only an infinity less another one, or none of it, is no number.
            Some(&InstData::Binary { op: BinaryOp::Fadd | BinaryOp::Fsub, args: [a, b] }) => {
                finite(b).is_some() && of(a) || finite(a).is_some() && of(b)
            }
            Some(&InstData::Binary { op: BinaryOp::Fmul, args: [a, b] }) => {
                finite(b).is_some_and(|x| x != 0.0) && of(a) || finite(a).is_some_and(|x| x != 0.0) && of(b)
            }
            Some(&InstData::Binary { op: BinaryOp::Fdiv, args: [a, b] }) => finite(b).is_some_and(|x| x != 0.0) && of(a),
            Some(&InstData::Unary { op: UnaryOp::Fneg | UnaryOp::Fabs | UnaryOp::Floor | UnaryOp::Ceil | UnaryOp::Trunc | UnaryOp::Nearest, arg }) => of(arg),
            Some(&InstData::Select { if_true, if_false, .. }) => of(if_true) && of(if_false),
            _ => false,
        }
    }
}
