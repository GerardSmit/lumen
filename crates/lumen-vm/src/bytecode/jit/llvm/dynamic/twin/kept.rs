//! What stays the same while a numeric twin runs, and is worth reading once at its start. A twin changes nothing but
//! numbers in typed views, so a container that it was given keeps its elements where they are, and the record of a
//! field its layouts.
use super::{ir, BTreeMap, BTreeSet, Kind, Known, Op, Unit};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Source { Parameter(u32), Input(usize) }

#[derive(Default)]
pub(super) struct Kept {
    /// The container that an instruction reads an element of, and whether it is known to be a view of numbers.
    pub elements: BTreeMap<usize, (Source, bool)>,
    /// The kinds of elements that each of those is expected to have.
    pub kinds: BTreeMap<(Source, bool), u32>,
    /// The instructions in loops that read a field of an object.
    pub fields: BTreeSet<usize>,
}

impl Kept {
    /// `ways` are the steps between the instructions of `flow`, and `kinds` tells which elements the container in a
    /// register is expected to have.
    pub fn of(f: &Unit, flow: &Known, ways: &[(usize, usize)], kinds: impl Fn(usize, usize) -> u32) -> Self {
        let mut kept = Self::default();
        let loops: Vec<_> = ways.iter().filter(|(from, to)| to <= from).collect();
        let inside = |pc: usize| loops.iter().any(|&&(from, to)| (to..=from).contains(&pc));
        let mut reads = vec![];
        for (&pc, regs) in &flow.states {
            let kind = |r: usize| regs.get(&(r as u32)).copied();
            match f.code[pc].op {
                Op::GetIndex { on, key, .. } if kind(key) != Some(Kind::KeyWord) => match kind(on) {
                    Some(Kind::Borrowed) => reads.push((pc, on, false)),
                    Some(Kind::Packed) => reads.push((pc, on, true)),
                    _ => {}
                },
                Op::GetField { on, called: false, .. } if kind(on).is_some_and(Kind::borrowed) && inside(pc) => { kept.fields.insert(pc); }
                _ => {}
            }
        }
        if reads.is_empty() { return kept; }
        let input = |pc: usize, r: usize| flow.inputs.at.get(&pc).filter(|(dst, _)| *dst as usize == r).map(|&(_, i)| Source::Input(i));
        // What a register holds where everything that writes it gives it the same.
        let mut always: BTreeMap<usize, Option<Source>> = (0..f.params).map(|r| (r, Some(Source::Parameter(r as u32)))).collect();
        for &pc in flow.states.keys() {
            f.code[pc].op.visit(&mut |r, writes| if writes {
                let source = input(pc, r);
                always.entry(r).and_modify(|held| if *held != source { *held = None; }).or_insert(source);
            });
        }
        let straight = ir::splice::Straight::of(f);
        let mut accesses = BTreeMap::<_, usize>::new();
        for (pc, on, view) in reads {
            let source = always.get(&on).copied().flatten().or_else(|| straight.origin(f, pc, on).and_then(|(at, r)| input(at, r)));
            let Some(source) = source else { continue };
            kept.elements.insert(pc, (source, view));
            *kept.kinds.entry((source, view)).or_default() |= kinds(pc, on);
            *accesses.entry((source, view)).or_default() += if inside(pc) { 2 } else { 1 };
        }
        kept.elements.retain(|_, held| accesses[held] > 1);
        kept
    }
}
