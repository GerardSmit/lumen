//! Texts that a stretch joins. They stay parts, which further joins add to, until something needs the
//! text.
use super::*;
use crate::bytecode::jit::{JoinSpec, MOST_VALUES};

/// What a value is worth in a join.
struct Part {
    parts: Vec<Iv>,
    /// Whether it is a text, as an `I32` truth value; none when that is known.
    text: Option<V>,
}

impl<L: Lang> Tr<'_, '_, L> {
    pub(super) fn joins(&self) -> Option<JoinSpec> {
        L::JIT_JOIN.filter(|_| self.stretch.on && !self.aot)
    }

    /// Whether `v` is a text that was not made.
    pub(super) fn unmade_text(&self, v: Iv) -> bool {
        matches!(v, Iv::Rec(r) if L::JIT_JOIN.is_some_and(|j| j.tag == self.stretch.records[r].tag()))
    }

    /// Whether `v` is known to be a text.
    fn known_text(&self, v: Iv) -> bool {
        let Iv::Word(w, words) = v else { return self.unmade_text(v) };
        let (Some(join), Some(bits)) = (L::JIT_JOIN, self.fb.func.const_bits(w)) else { return false };
        let lay = words.layout;
        lay.by_tag.get(join.tag as usize) == Some(&(bits & !lay.payload_mask))
    }

    /// Whether the addition of `x` and `y` that ends before `after` in `q` joins texts, by what is known
    /// of them or by what it gave so far.
    pub(super) fn adds_text(&self, q: &Frozen<L>, after: usize, x: Iv, y: Iv) -> bool {
        let seen = self.known_text(x) || self.known_text(y) || q.jit.gave_other(after - 1);
        seen && self.joins().is_some_and(|j| (j.adds)(q.at().cast(), after))
    }

    /// `v` as a part; to `bail` for a value that does not join as it is.
    fn part(&mut self, join: &JoinSpec, s: &State, v: Iv, bail: Block) -> Option<Part> {
        let v = s.now(v)?;
        let other = |t: u8| join.others >> t & 1 != 0;
        let plain = match v {
            Iv::Rec(r) if self.unmade_text(v) => {
                return Some(Part { parts: self.stretch.records[r].fields.clone(), text: None });
            }
            Iv::Num(_) => other(self.spec.num_tag),
            Iv::Bool(_) => other(<L::Value as VmValue>::BOOL_TAG),
            Iv::Nil => other(self.spec.nil_tag),
            Iv::Word(..) | Iv::Reg(_) | Iv::Mem(..) => {
                let words = Self::words()?;
                let w = self.word_of(v, words, bail)?;
                let part = Iv::Word(w, words);
                if self.known_text(part) {
                    return Some(Part { parts: vec![part], text: None });
                }
                let is = self.iv_tag_is(part, join.tag)?;
                let (text, rest, on) = (self.fb.create_block(), self.fb.create_block(), self.fb.create_block());
                self.fb.brif(is, text, &[], rest, &[]);
                self.fb.switch_to_block(text);
                let handle = self.value_handle(part)?;
                let at = self.i64_to_ptr(handle);
                (join.short)(&mut self.fb, at, bail);
                self.fb.jump(on, &[]);
                self.fb.switch_to_block(rest);
                let (_, _, tag) = self.unpack(words.layout, w, bail)?;
                let tag = self.fb.convert(ConvOp::Wrap, Type::I32, tag);
                let ok = self.in_mask(join.others, tag);
                self.guard_or(ok, bail);
                self.fb.jump(on, &[]);
                self.fb.switch_to_block(on);
                return Some(Part { parts: vec![part], text: Some(is) });
            }
            _ => false,
        };
        plain.then(|| Part { parts: vec![v], text: Some(self.i32c(0)) })
    }

    /// The text `v`, made now, for the instruction at `at` of `body`.
    pub(super) fn made_text(&mut self, body: &Body<'_, L>, s: &mut State, at: usize, v: Iv, words: PackFns) -> Option<Iv> {
        if !body.resumes() && s.now(v)?.unmade() {
            return None;
        }
        self.exists_now(body, s, at, v, words)
    }

    /// Field `k` of the prototype at `q` of the text `v`, which was not made, if that is its length: what
    /// its parts have together.
    pub(super) fn unmade_length(&mut self, v: Iv, (q, k): (*const u8, usize), bail: Block) -> Option<V> {
        let (join, num) = (self.joins()?, L::JIT_FIELD?.num.filter(|n| (n.key)(q, k))?);
        let Iv::Rec(r) = v else { return None };
        let mut all = None;
        for part in self.stretch.records[r].fields.clone() {
            let n = self.part_length(&join, num.get_here, part, bail)?;
            all = Some(match all {
                Some(before) => self.fb.binary(BinaryOp::Fadd, before, n),
                None => n,
            });
        }
        all
    }

    fn part_length(&mut self, join: &JoinSpec, get: crate::bytecode::jit::FieldNumFn, part: Iv, bail: Block) -> Option<V> {
        if self.known_text(part) {
            let at = self.value_addr(part, 1 << join.tag, bail)?;
            return Some(get(&mut self.fb, at, bail));
        }
        let words = Self::words()?;
        let (rest, on) = (self.fb.create_block(), self.fb.create_block());
        let n = self.fb.append_block_param(on, Type::F64);
        if let Iv::Word(..) = part {
            let is = self.iv_tag_is(part, join.tag)?;
            let text = self.fb.create_block();
            self.fb.brif(is, text, &[], rest, &[]);
            self.fb.switch_to_block(text);
            let at = self.value_addr(part, 1 << join.tag, bail)?;
            let got = get(&mut self.fb, at, bail);
            self.fb.jump(on, &[got]);
        } else {
            self.fb.jump(rest, &[]);
        }
        self.fb.switch_to_block(rest);
        let w = self.word_of(part, words, bail)?;
        let f = self.helper(join.length as *const () as usize, &[PTR, Type::I64], Some(Type::F64));
        let got = self.fb.call_fn_with(f, &[self.lang, w], CallEffects::READONLY)[0];
        self.fb.jump(on, &[got]);
        self.fb.switch_to_block(on);
        Some(n)
    }

    /// The text of the values `of`. With `needs`, one of them is a text, else to `bail`.
    pub(super) fn join_texts(&mut self, s: &State, of: &[Iv], needs: bool, bail: Block) -> Option<Iv> {
        let join = self.joins()?;
        let (mut parts, mut any, mut known) = (Vec::new(), None, !needs);
        for &v in of {
            let part = self.part(&join, s, v, bail)?;
            parts.extend(part.parts);
            match (part.text, any) {
                (None, _) => known = true,
                (Some(t), None) => any = Some(t),
                (Some(t), Some(u)) => any = Some(self.fb.binary(BinaryOp::Bor, t, u)),
            }
        }
        if let Some(any) = any.filter(|_| !known) {
            self.guard_or(any, bail);
        }
        (parts.len() <= MOST_VALUES).then(|| self.record((join.of)(), parts))
    }
}
