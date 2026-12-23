//! Objects that get the fields of others.

use super::*;
use std::sync::Arc;
use crate::bytecode::jit::{CopySpec, CopyUse, MOST_VALUES};
use crate::bytecode::Insn;

/// The most code behind an instruction that is evaluated for each kind of object it saw.
const MOST_AGAIN: usize = 64;

/// The most of those.
const MOST_KINDS: usize = 3;

/// What gets the fields.
struct Target {
    of: Arc<dyn RecordKind>,
    fields: Vec<Iv>,
    /// It is there already, not made yet.
    on: Option<usize>,
    dst: usize,
}

impl<L: Lang> Tr<'_, '_, L> {
    /// Evaluate the instruction `i` at `at` of `body`, which copies fields as `x` says, when what gets them
    /// is not made and those are known: the inner `None`, nothing being done, when they are not.
    pub(super) fn copy_fields(&mut self, body: &Body<'_, L>, s: &mut State, at: usize, i: &Insn, x: CopyUse) -> Option<Option<Flow>> {
        let (Some(spec), Some(host), true) = (L::JIT_COPY, self.host, self.stretch.on && !self.aot) else { return Some(None) };
        let host = std::ptr::from_ref(host).cast();
        let (from, without) = match x {
            CopyUse::New { from, .. } => (from, 0..0),
            CopyUse::Into { from, without, .. } => (from, from as usize + 1..from as usize + 1 + without as usize),
        };
        let from = self.read(body, s, from.into())?;
        let mut left = Vec::with_capacity(without.len());
        for r in without {
            let Iv::Word(w, words) = self.read(body, s, r)? else { return Some(None) };
            let Some(bits) = self.fb.func.const_bits(w) else { return Some(None) };
            left.push((bits & words.layout.payload_mask) as usize);
        }
        let to = match x {
            CopyUse::New { dst, .. } => {
                let Some(of) = (spec.empty)(host) else { return Some(None) };
                Target { of, fields: Vec::new(), on: None, dst: dst.into() }
            }
            CopyUse::Into { dst, on, .. } => {
                let Iv::Rec(r) = self.read(body, s, on.into())? else { return Some(None) };
                let rec = &self.stretch.records[r];
                Target { of: rec.of.clone(), fields: rec.fields.clone(), on: Some(r), dst: dst.into() }
            }
        };
        if let Iv::Rec(r) = from {
            let rec = &self.stretch.records[r];
            let (kind, values) = (rec.of.clone(), rec.fields.clone());
            let Some((of, places)) = to.of.joined(host, &*kind, &left).filter(|(_, places)| places.len() == values.len()) else { return Some(None) };
            return Some(self.copied(s, &to, of, &places, &values).map(|()| Flow::Next));
        }
        if from.unmade() {
            return Some(None);
        }
        let seen = (spec.seen)(host, body.q.at().cast(), i);
        let kinds: Option<Vec<_>> = seen.iter().map(|kind| Some((kind, to.of.joined(host, &*kind.of, &left)?))).collect();
        let Some(kinds) = kinds.filter(|kinds| !kinds.is_empty() && kinds.len() <= MOST_KINDS) else { return Some(None) };
        let again = body.q.code.len() - at <= MOST_AGAIN && body.own.is_none();
        if kinds.len() > 1 && !again || kinds.iter().any(|(_, (_, places))| places.iter().flatten().any(|&k| k >= MOST_VALUES)) {
            return Some(None);
        }
        Some(self.copy_ways(body, s, at, from, &to, spec, kinds))
    }

    /// The ways of [`Tr::copy_fields`] on from here, one for each of the `kinds` of objects that `from`
    /// may be.
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    fn copy_ways(
        &mut self, body: &Body<'_, L>, s: &mut State, at: usize, from: Iv, to: &Target, spec: CopySpec,
        kinds: Vec<(&crate::bytecode::jit::CopiedFrom, (Arc<dyn RecordKind>, Vec<Option<usize>>))>,
    ) -> Option<Flow> {
        let fs = L::JIT_FIELD.filter(|f| f.words.layout.word_size == 8)?;
        // It may read what was written.
        if s.writes.iter().any(|w| matches!(w, Write::Field { .. })) {
            self.flush(body, s, at)?;
        }
        let bail = body.bail.get();
        let on = self.value_addr(from, fs.tags, bail)?;
        let last = kinds.len() - 1;
        let mut ways = Vec::with_capacity(kinds.len());
        for (k, (kind, (of, places))) in kinds.into_iter().enumerate() {
            let miss = if k == last { bail } else { self.fb.create_block() };
            let words = (spec.words)(&mut self.fb, kind, on, miss).filter(|words| words.len() == places.len())?;
            let values: Vec<Iv> = words.into_iter().map(|w| Iv::Word(w, fs.words)).collect();
            if last == 0 {
                self.copied(s, to, of, &places, &values)?;
                return Some(Flow::Next);
            }
            let mut way = s.clone();
            self.copied(&mut way, to, of, &places, &values)?;
            let b = self.fb.create_block();
            self.fb.jump(b, &[]);
            ways.push((b, way));
            if k != last {
                self.fb.switch_to_block(miss);
            }
        }
        Some(Flow::Ways(ways))
    }

    /// Have what gets them have the `values`, each in its place of `places` if it has one, as an object of
    /// `of`.
    fn copied(&mut self, s: &mut State, to: &Target, of: Arc<dyn RecordKind>, places: &[Option<usize>], values: &[Iv]) -> Option<()> {
        let mut fields = to.fields.clone();
        for (&place, &v) in places.iter().zip(values) {
            let Some(place) = place else { continue };
            if to.on.is_some_and(|r| self.holds_record(s, v, r)) {
                return None;
            }
            if place >= fields.len() {
                fields.resize(place + 1, Iv::Nil);
            }
            fields[place] = v;
        }
        let Some(r) = to.on else {
            let v = self.record(of, fields);
            return Self::set(s, to.dst, v);
        };
        let now = self.stretch.instead(r, of, fields);
        s.made.push((Iv::Rec(r), Some(now)));
        Self::set(s, to.dst, Iv::Nil)
    }
}
