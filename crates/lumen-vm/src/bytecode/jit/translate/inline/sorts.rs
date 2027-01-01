//! Reads by what tells values apart ([`Lang::JIT_SORT`]), and the calls of what they give. Where that is one
//! of a few functions, each has a way of its own from the call to the instruction behind it.

use super::*;
use crate::bytecode::Insn;
use crate::bytecode::jit::frozen::MOST_WAYS;

/// A word that is one of a few constants, by the sort of what it was read from.
#[derive(Clone)]
pub(super) struct Choice {
    word: V,
    sort: V,
    /// Each with the sorts it is for.
    of: Rc<[(u64, Vec<u32>)]>,
}

/// What reads give of values of the sorts `all`, each with the sorts that give it.
fn by_known(all: &[(u32, Known)]) -> Vec<(Known, Vec<u32>)> {
    let mut known: Vec<(Known, Vec<u32>)> = Vec::new();
    for &(sort, what) in all {
        match known.iter_mut().find(|k| k.0 == what) {
            Some((_, sorts)) => sorts.push(sort),
            None => known.push((what, vec![sort])),
        }
    }
    known
}

impl<L: Lang> Tr<'_, '_, L> {
    /// What the `GetField` at `at` of `q` was found to give by the sorts of what it reads from, unless values
    /// of other sorts kept coming.
    fn seen_sorts(&self, q: &Frozen<L>, at: usize, obj: Iv) -> Vec<(Known, Vec<u32>)> {
        if !self.stretch.on || self.aot || self.stretch.wider() || obj.unmade() {
            return Vec::new();
        }
        let (all, spec) = (q.sorts(at), L::JIT_SORT);
        let early = |s: &(u32, Known)| spec.is_some_and(|spec| all.iter().any(|usual| (spec.is_early)(s.0, usual.0)));
        // The first retry can add the early sorts we left out. With no
        // such alternatives, avoid installing the same guard again.
        let has_early = all.iter().any(early);
        if self.stretch.wide() {
            if !has_early {
                return Vec::new();
            }
        } else if has_early {
            let usual: Vec<_> = all.iter().filter(|s| !early(s)).copied().collect();
            return by_known(&usual);
        }
        by_known(all)
    }

    /// Whether `sort` is one of `sorts`.
    fn is_among(&mut self, sort: V, sorts: &[u32]) -> V {
        let is = |t: &mut Self, of: u32| {
            let of = t.i32c(i64::from(of as i32));
            t.fb.icmp(IntCC::Eq, sort, of)
        };
        let first = is(self, sorts[0]);
        sorts[1..].iter().fold(first, |any, &of| {
            let one = is(self, of);
            self.fb.binary(BinaryOp::Bor, any, one)
        })
    }

    /// Read the sort once. The caller must test it before using what it implies.
    fn read_sort(&mut self, v: Iv, bail: Block) -> Option<V> {
        let spec = L::JIT_SORT?;
        let has = self.iv_tag_is(v, spec.tag)?;
        self.guard_or(has, bail);
        let handle = self.value_handle(v)?;
        let at = if PTR == Type::I64 { handle } else { self.fb.convert(ConvOp::Wrap, PTR, handle) };
        (spec.of)(&mut self.fb, at)
    }

    fn sort_of(&mut self, v: Iv, sorts: &[u32], bail: Block) -> Option<V> {
        let sort = self.read_sort(v, bail)?;
        let ok = self.is_among(sort, sorts);
        self.guard_or(ok, bail);
        Some(sort)
    }

    fn getter_sorts(&self, q: &Frozen<L>, at: usize, obj: Iv) -> Vec<(Known, Vec<u32>)> {
        if !self.stretch.on && !self.aot && matches!(obj, Iv::Reg(_)) {
            // An isolated read has no surrounding stretch to retry with more sorts.
            by_known(q.sorts(at))
        } else {
            self.seen_sorts(q, at, obj)
        }
    }

    /// The getter when the same function serves every observed sort.
    pub(super) fn sorted_getter(&mut self, q: &Frozen<L>, at: usize, obj: Iv, bail: Block) -> Option<(u64, Steady)> {
        let known = self.getter_sorts(q, at, obj);
        let [(what @ Known::Getter(word), sorts)] = &known[..] else { return None };
        self.sort_of(obj, sorts, bail)?;
        Some((*word, self.unit.given.steady(*what)))
    }

    /// A different getter per sort. Each way checks the prototype dependencies
    /// before entering its body, just as a read with one getter does.
    pub(super) fn split_getters(
        &mut self, body: &Body<'_, L>, s: &State, (at, i): (usize, Insn), obj: Iv, budget: &mut usize,
    ) -> Option<Flow> {
        if body.q.sorts(at).len() < 2 { return None; }
        let getters = self.getter_sorts(body.q, at, obj);
        if !(2..=MOST_WAYS).contains(&getters.len()) { return None; }
        let mut of = Vec::with_capacity(getters.len());
        for (what, sorts) in getters {
            let Known::Getter(word) = what else { return None };
            body.q.settled(at, word)?;
            of.push((word, sorts));
        }
        self.by_sort(body, budget, &of, |tr, bail| tr.read_sort(obj, bail), |tr, word, budget| {
            let mut way = s.clone();
            let known = (word, tr.unit.given.steady(Known::Getter(word)));
            let Flow::Next = tr.computed_field(body, &mut way, at, &i, obj, Some(known), budget)? else { return None };
            Some(way)
        })
    }

    /// What the `GetField` at `at` of `q` reads from `obj`, when that is known by the sort of `obj`.
    pub(super) fn sorted_field(&mut self, s: &State, q: &Frozen<L>, at: usize, obj: Iv, bail: Block) -> Option<Iv> {
        let known = self.seen_sorts(q, at, obj);
        if known.is_empty() || known.iter().any(|k| matches!(k.0, Known::Getter(_))) {
            return None;
        }
        let sorts: Vec<u32> = known.iter().flat_map(|k| &k.1).copied().collect();
        let sort = self.sort_of(obj, &sorts, bail)?;
        self.guard_given(bail);
        if let [(what, _)] = known[..] {
            return self.known_value(s, what, bail);
        }
        let mut word = None;
        for &(what, ref sorts) in known.iter().rev() {
            let w = match what {
                Known::Word(w) => self.i64c(w as i64),
                what => {
                    let Iv::Word(w, _) = self.known_value(s, what, bail)? else { return None };
                    w
                }
            };
            word = Some(match word {
                None => w,
                Some(other) => {
                    let is = self.is_among(sort, sorts);
                    self.fb.select(is, w, other)
                }
            });
        }
        let word = word?;
        let of: Option<Rc<[_]>> = known.into_iter().map(|(what, sorts)| Some((what.word()?, sorts))).collect();
        self.stretch.choices.extend(of.map(|of| Choice { word, sort, of }));
        Some(Iv::Word(word, L::JIT_FIELD?.words))
    }

    /// Evaluate the call `i` at `at` of `body` on a way of its own for each function that `callee` may be, when
    /// it is one of a few. `None`, with nothing done, when it is not or that does not do.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn split_call(
        &mut self, body: &Body<'_, L>, s: &State, (at, i): (usize, Insn), callee: Iv, recv: Option<Iv>, args: &[Iv], budget: &mut usize,
    ) -> Option<Flow> {
        let Iv::Word(w, _) = callee else { return None };
        let Choice { sort, of, .. } = self.stretch.choices.iter().rev().find(|c| c.word == w).filter(|c| c.of.len() <= MOST_WAYS)?.clone();
        self.by_sort(body, budget, &of, |_, _| Some(sort), |tr, word, budget| {
            tr.one_call(body, s, (at, i), word, recv, args, budget)
        })
    }

    /// Try all arms as one change. A missing arm leaves the original call intact.
    fn by_sort(
        &mut self, body: &Body<'_, L>, budget: &mut usize, of: &[(u64, Vec<u32>)],
        select: impl FnOnce(&mut Self, Block) -> Option<V>, mut emit: impl FnMut(&mut Self, u64, &mut usize) -> Option<State>,
    ) -> Option<Flow> {
        let (mark, kept, left, bail) = (self.fb.mark(), self.stretch.kept(), *budget, body.bail.get());
        let Some(sort) = select(self, bail) else {
            self.fb.abandon(mark);
            self.stretch.back_to(kept);
            return None;
        };
        let mut ways = Vec::with_capacity(of.len());
        for (k, (word, sorts)) in of.iter().enumerate() {
            let here = self.fb.create_block();
            let next = if k + 1 == of.len() { bail } else { self.fb.create_block() };
            let is = self.is_among(sort, sorts);
            self.fb.brif(is, here, &[], next, &[]);
            self.fb.switch_to_block(here);
            let Some(way) = emit(self, *word, budget) else {
                self.fb.abandon(mark);
                self.stretch.back_to(kept);
                self.stretch.unstick();
                body.bail.set(bail);
                *budget = left;
                return None;
            };
            let b = self.fb.create_block();
            self.fb.jump(b, &[]);
            ways.push((b, way));
            body.bail.set(bail);
            if next != bail {
                self.fb.switch_to_block(next);
            }
        }
        Some(Flow::Meet(ways))
    }

    /// The end of the way with the state `s` on which the call `i` at `at` of `body` is that of the function of
    /// the word `word`.
    #[allow(clippy::too_many_arguments)]
    fn one_call(
        &mut self, body: &Body<'_, L>, s: &State, (at, i): (usize, Insn), word: u64, recv: Option<Iv>, args: &[Iv], budget: &mut usize,
    ) -> Option<State> {
        let unit = self.unit;
        let callee = self.constant(unit.value(word)?, Some(word))?;
        let (mark, kept, left, bail) = (self.fb.mark(), self.stretch.kept(), *budget, body.bail.get());
        let mut way = s.clone();
        let flow = self.call_of(body, &mut way, (at, i), callee, recv, args.to_vec(), budget);
        if !matches!(flow, Some(Flow::Next)) {
            self.fb.abandon(mark);
            self.stretch.back_to(kept);
            self.stretch.unstick();
            body.bail.set(bail);
            *budget = left;
            if args.len() > crate::bytecode::jit::words::MOST_ARGS || !self.may_call(body) || !self.takes() {
                return None;
            }
            way = s.clone();
            let call = words::Call { at, i, to: None, callee, sure: false, passes: false, recv, args: args.to_vec() };
            self.call_words(body, &mut way, call)?;
        }
        Some(way)
    }
}
