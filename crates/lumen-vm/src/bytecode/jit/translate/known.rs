//! What the way here tells of packed words: past a guard that a word is of a value with some tag, that
//! is known of it (`FunctionBuilder::learn`). It is not tested again then, and a value that holds no
//! handle takes no part in counting references.
use super::{Tr, V};
use crate::bytecode::Lang;
use crate::value::PackLayoutInfo;
use lumen_codegen::{BinaryOp, Block, ConvOp, InstData, Type, UnaryOp};

/// Beside the tag: it is a number other than NaN.
const ORDERED: u64 = 1 << 8;
/// How deep an expression of numbers is looked into.
const DEPTH: u32 = 6;

impl<L: Lang> Tr<'_, '_, L> {
    /// Where `cond` holds, the word `w` is of a value with the tag `tag`: an `ordered` one is no NaN.
    pub(super) fn tells(&mut self, cond: V, w: V, tag: u8, ordered: bool) {
        self.proofs.insert(cond.0, (w, u64::from(tag) | if ordered { ORDERED } else { 0 }));
    }

    /// `cond` holds from here on.
    pub(super) fn holds(&mut self, cond: V) {
        if let Some(&(w, what)) = self.proofs.get(&cond.0) {
            self.fb.learn(w, what);
        }
    }

    /// The tag of the value that the word `w` is of, where the way here tells.
    pub(super) fn word_tag(&self, lay: &PackLayoutInfo, w: V) -> Option<u8> {
        self.word_tag_at(lay, w, self.fb.current_block()?)
    }

    /// The same at the end of the block `b`.
    pub(super) fn word_tag_at(&self, lay: &PackLayoutInfo, w: V, b: Block) -> Option<u8> {
        match self.fb.func.const_bits(w) {
            Some(bits) => lay.tag_of(bits),
            None => self.fb.learnt_at(w, b).map(|what| what as u8),
        }
    }

    /// Whether the value of the word `w` is known, at the end of the block `b`, to hold no handle.
    pub(super) fn is_plain_at(&self, lay: &PackLayoutInfo, w: V, b: Block) -> bool {
        self.word_tag_at(lay, w, b).is_some_and(|t| t == lay.num_tag || self.spec.trivial >> t & 1 != 0)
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
