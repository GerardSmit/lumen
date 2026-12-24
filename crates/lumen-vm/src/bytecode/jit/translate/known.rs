//! What the way here tells of packed words: past a guard that a word is of a value with some tag, that
//! is known of it (`FunctionBuilder::learn`). It is not tested again then, and a value that holds no
//! handle takes no part in counting references.
use super::super::{FieldValues, MayWrite};
use super::inline::Iv;
use super::{Tr, V};
use crate::bytecode::Lang;
use crate::value::PackLayoutInfo;
use crate::value::VmValue;
use lumen_codegen::{BinaryOp, Block, ConvOp, InstData, IntCC, MemFlags, MemKind, Type, UnaryOp};

/// Beside the tag: it is a number other than NaN.
const ORDERED: u64 = 1 << 8;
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
        let is = self.has_tag(v, may.tags)?;
        if self.fb.func.const_bits(is).is_some_and(|k| k != 0) {
            return Some(());
        }
        if may.now.is_empty() {
            self.guard_or(is, miss);
            if let Iv::Word(w, words) = v {
                let known = self.fb.current_block().and_then(|b| self.word_tags_at(&words.layout, w, b));
                self.learn_tags(w, known.map_or(may.tags, |known| known & may.tags));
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
        self.guard_noted(tag, may, miss);
        self.fb.jump(on, &[]);
        self.fb.switch_to_block(on);
        Some(())
    }

    /// Guard that a value of `tag` may be written by what is noted now.
    pub(super) fn guard_noted(&mut self, tag: V, may: &MayWrite, miss: Block) {
        let mut all = self.i32c(1);
        for &at in &may.now {
            let at = self.ptrc(at as i64);
            let noted = self.fb.load_with(MemKind::I32U16, at, 0, MemFlags::DEFAULT.notrap());
            let has = self.fb.binary(BinaryOp::Ushr, noted, tag);
            all = self.fb.binary(BinaryOp::Band, all, has);
        }
        self.guard_or(all, miss);
    }

    /// Guard that `v` has one of `tags`.
    pub(super) fn guard_tags(&mut self, v: Iv, tags: u64, miss: Block) -> Option<()> {
        self.guard_write(v, &MayWrite { tags, now: Vec::new() }, miss)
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
        let tags = self.field_values(cells).reads.filter(|_| self.guard_given(miss));
        let tags = tags.map(|tags| if number { tags | 1 << self.spec.num_tag } else { tags });
        let w = read(self)?;
        if let Some(tags) = tags {
            self.learn_tags(w, tags);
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
        match self.fb.func.def_of(n)? {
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
