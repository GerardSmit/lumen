//! Lists, typed arrays and texts that a loop reads or writes by position, looked at once: where the elements
//! are and how many there are stays in machine registers while nothing in the loop can change that. A read is
//! then one test of the position, and the length needs no load.
//!
//! A look never fails. What is no such container has no elements in its span, so each use of it goes the way it
//! went without one. So a span can be looked for again wherever that is needed: where control comes into the loop, on
//! the way out of an operation that can run anything, and after one that grew the very same list by another way. That is
//! only done where a use follows before the next operation of that kind. A loop in which each turn does such an operation
//! has no spans. An element that the loop itself puts at the end of the container, or takes from there, moves the end in
//! the span as well as in the list, which others can look at any time.
//! The calls that an [`Op::Attempt`] or a numeric twin makes unnecessary do not count, as they seldom run, and neither of
//! the two changes another container. An attempt that takes the first element away, turns the elements around or lends them
//! to another list counts like a call.
//!
//! The container is one that a register or a variable holds which nothing in the loop writes, one that the running
//! function captured by value, or a constant. All of them own it, so that it stays alive. No release runs code of a program.
use super::*;
use super::super::borrowed;
use crate::aot_abi;
use super::packed::{index_word, read_as, write_element, Position, ANY_KIND};
use crate::ir::Op;
use std::mem::offset_of;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Root {
    Register(u32),
    Capture(u32),
    /// What the variable holds whose cell is in the register, or is that capture or static.
    Cell(u32),
    CapturedCell(u32),
    /// The text that the first instruction with that constant has.
    Constant(usize),
}

struct Span {
    root: Root,
    /// Union of the formats expected by indexed operations, independent of length reads.
    formats: u32,
    /// Where its length is read by name.
    length: Option<usize>,
    /// The loop asks for units of a text.
    text: bool,
    /// The loop adds elements at its end or takes them from there.
    grows: bool,
}

impl Span {
    /// Only numeric spans with a known set of element operations can
    /// exclude unexpected views at entry. Other uses keep their guards.
    fn admitted(&self) -> u32 {
        if self.text || self.grows || self.formats == 0 { ANY_KIND } else { self.formats }
    }

    /// A fixed format can be checked once together with the backing store.
    /// An unexpected container then gets the same empty span as a missing one.
    fn fixed(&self) -> Option<u32> {
        if self.text || self.formats.count_ones() != 1 { return None; }
        if self.formats == EXPECTED_WORDS { return Some(WORDS); }
        (!self.grows).then(|| self.formats.trailing_zeros())
    }
}

#[derive(Default)]
pub(super) struct Spans {
    all: Vec<Span>,
    /// Span and expected formats at each use. A register may hold a
    /// different kind of container in a later loop of the same function.
    uses: BTreeMap<usize, (usize, u32)>,
    /// The spans that have to be right before each instruction, as something uses them from there on.
    active: BTreeMap<usize, BTreeSet<usize>>,
    /// Those that have to be right after it.
    after: BTreeMap<usize, BTreeSet<usize>>,
    /// The instructions that can run anything.
    ends: BTreeSet<usize>,
    /// Those that change the length of the list in a register, and nothing else.
    grows: BTreeMap<usize, u32>,
    /// Those that a numeric twin can take the place of.
    windows: BTreeSet<usize>,
}

/// Loops of more instructions, and more containers in one, are left alone.
const MOST_CODE: usize = 2000;
const MOST_SPANS: usize = 6;

/// The kinds of elements beside those of typed arrays.
pub(super) const WORDS: u32 = 1 << 8;
const UNITS: u32 = 1 << 9;

/// The bit for [`WORDS`] beside those for the codes of numbers, where a set of kinds is expected.
pub(super) const EXPECTED_WORDS: u32 = 1 << 31;

/// The kinds of elements that containers in the program are expected to have: words, and those of the views whose
/// classes it reads by name. Anything else has to come from elsewhere.
pub(in super::super::super) fn expected_kinds(m: &ir::Module) -> u32 {
    let named = |name: &Const| m.library.views.iter().filter(|(_, view)| matches!(name, Const::Text(text) if text == view.as_bytes())).fold(0, |all, (kind, _)| all | 1 << kind);
    let kinds = m.functions.iter().flat_map(|f| &f.code).fold(0, |all, i| all | match &i.op {
        Op::GetGlobal { name, .. } | Op::GetField { name, .. } => named(name),
        _ => 0,
    });
    if kinds == 0 { ANY_KIND } else { kinds | EXPECTED_WORDS }
}

/// The kinds of elements that a container is expected to have. `usual` are those of all the program.
pub(in super::super::super) fn kinds_of(elements: Option<ir::infer::Elements>, usual: u32) -> u32 {
    match elements {
        Some(ir::infer::Elements::Words) => EXPECTED_WORDS,
        Some(ir::infer::Elements::Numbers(kinds)) => kinds,
        None => usual,
    }
}

/// The SSA variables of a span, apart from the numbers and loans in registers.
const FIRST: u32 = 1 << 28;
const DATA: usize = 0;
pub(super) const COUNT: usize = 1;
/// How many elements can be written.
const WRITES: usize = 2;
const KIND: usize = 3;
/// The length as the program reads it, which is [`COUNT`], or -1 when only a lookup tells.
const LENGTH: usize = 4;
const OBJECT: usize = 5;
/// Where a list that grows keeps its length, and how many elements it has room for. Both are zero for any other.
const STORAGE: usize = 6;
const ROOM: usize = 7;
/// Log2 of the size in bytes, determined when the container is checked.
const SHIFT: usize = 8;
const TYPES: [Type; 9] = [Type::I64, Type::I64, Type::I64, Type::I32, Type::I64, Type::I64, Type::I64, Type::I64, Type::I64];

fn variable(span: usize, field: usize) -> u32 { FIRST + (span * TYPES.len() + field) as u32 }

/// What `r` holds before `pc`, followed through copies that led there without a jump.
fn root(f: &ir::Function, enters: &BTreeSet<usize>, pc: usize, r: u32) -> Root {
    let mut r = r as usize;
    for at in (0..pc).rev().take(32) {
        let op = &f.code[at].op;
        if enters.contains(&(at + 1)) || op.ends() { break; }
        if let Op::Const { dst, value: value @ Const::Text(text) } = op {
            // A short one has no elements in memory.
            if *dst == r && text.len() > abi::SHORT_BYTES {
                let first = f.code.iter().position(|i| matches!(&i.op, Op::Const { value: other, .. } if other == value));
                return first.map_or(Root::Register(r as u32), Root::Constant);
            }
        }
        match *op {
            Op::Copy { dst, src } if dst == r => { r = src; continue; }
            Op::GetCapture { dst, index } if dst == r => return Root::Capture(index as u32),
            // Looked at before it has a value, it is no container yet.
            Op::GetStatic { dst, index, once: true, .. } if dst == r => return Root::Capture((index | ir::STATIC) as u32),
            Op::GetStatic { dst, index, .. } if dst == r => return Root::CapturedCell((index | ir::STATIC) as u32),
            Op::GetCapturedCell { dst, index, .. } if dst == r => return Root::CapturedCell(index as u32),
            Op::GetCell { dst, cell, .. } if dst == r => return Root::Cell(cell as u32),
            _ => {}
        }
        let mut written = false;
        op.visit(&mut |x, writes| written |= writes && x == r);
        if written { break; }
    }
    Root::Register(r as u32)
}

/// A successful StepsPlainly test suggests word storage on that edge.
/// Other edges can reach the same header, so every read still checks
/// the actual format and retains its fallback.
fn list_entries(f: &ir::Function) -> BTreeSet<(usize, u32)> {
    let mut tests = BTreeMap::new();
    for i in &f.code {
        let Op::StepsPlainly { dst, src } = i.op else { continue };
        let on = Some(src as u32);
        let held = tests.entry(dst).or_insert(on);
        if *held != on { *held = None; }
    }
    if tests.is_empty() { return BTreeSet::new(); }
    let plain = written_by(f, |op| matches!(op, Op::StepsPlainly { .. }));
    f.code.iter().enumerate().filter_map(|(pc, i)| {
        let Op::Branch { test, when, to } = i.op else { return None };
        if to == pc + 1 || plain.get(&test) != Some(&true) { return None; }
        Some((if when { to } else { pc + 1 }, tests.get(&test).copied().flatten()?))
    }).collect()
}

/// The instructions that a call makes only where a shorter way to do the same missed.
pub(super) fn seldom(f: &ir::Function, windows: &dyn Fn(usize) -> Vec<usize>) -> Vec<bool> {
    let n = f.code.len();
    let mut out = vec![false; n];
    // The way around the elements of a plain list, which only other containers take.
    let plain = written_by(f, |op| matches!(op, Op::StepsPlainly { .. } | Op::Intact { steps: true, .. }));
    let enters = ir::live::entered(f);
    for i in &f.code {
        let Op::Branch { test, when: false, to } = i.op else { continue };
        if plain.get(&test) != Some(&true) { continue; }
        let end = enters.range(to + 1..).next().copied().unwrap_or(n).min(n);
        if to < end { out[to..end].fill(true); }
    }
    for pc in 0..n {
        for next in windows(pc) { if next > pc { out[pc..next.min(n)].fill(true); } }
        // Whether a list has an element there is only asked where a nil was read.
        if matches!(f.code[pc].op, Op::Library { id: ir::Intrinsic::HasAttribute, .. }) { out[pc] = true; }
        let Op::Attempt { other, .. } = f.code[pc].op else { continue };
        let Some(Op::Jump { to }) = other.checked_sub(1).map(|at| &f.code[at].op) else { continue };
        if *to > other { out[other..(*to).min(n)].fill(true); }
    }
    out
}

/// The instructions from `head` to `end` from which `next` leads to `head` again. The others of a loop run once, on the
/// way out.
fn turns(head: usize, end: usize, next: &dyn Fn(usize) -> Vec<usize>) -> Vec<bool> {
    let mut out = vec![false; end - head + 1];
    loop {
        let mut changed = false;
        for pc in (head..=end).rev() {
            if out[pc - head] { continue; }
            let again = next(pc).into_iter().any(|to| to == head || (head..=end).contains(&to) && out[to - head]);
            if again { out[pc - head] = true; changed = true; }
        }
        if !changed { return out; }
    }
}

/// Those of them that such a turn gets to.
fn quiet(head: usize, end: usize, next: &dyn Fn(usize) -> Vec<usize>) -> Vec<bool> {
    let turns = turns(head, end, next);
    let (mut out, mut work) = (vec![false; turns.len()], vec![head]);
    while let Some(pc) = work.pop() {
        if !(head..=end).contains(&pc) || !turns[pc - head] || std::mem::replace(&mut out[pc - head], true) { continue; }
        work.extend(next(pc));
    }
    out
}

/// The stores in variables that a loop does.
struct Stores<'f> { f: &'f ir::Function, at: Vec<usize>, fresh: Vec<bool>, twins: bool }

impl<'f> Stores<'f> {
    fn of(f: &'f ir::Function, turning: impl Iterator<Item = usize>, windows: &BTreeSet<usize>) -> Self {
        let mut fresh = vec![true; f.regs];
        for i in &f.code { i.op.visit(&mut |r, writes| if writes { fresh[r] &= matches!(i.op, Op::NewCell { .. }); }); }
        fresh[..ir::live::inputs(f)].fill(false);
        let (mut at, mut twins) = (vec![], false);
        for pc in turning {
            twins |= windows.contains(&pc);
            if matches!(f.code[pc].op, Op::SetCell { .. } | Op::SetCapturedCell { .. } | Op::SetStatic { .. }) { at.push(pc); }
        }
        Self { f, at, fresh, twins }
    }

    /// Whether one of them can be in the variable. Cells made by different instructions of the function are different
    /// ones, and none of those is one that it captured.
    fn change(&self, root: Root) -> bool {
        let fresh = |r: usize| self.fresh[r];
        let fixed = ir::STATIC as u32;
        match root {
            Root::Register(_) | Root::Capture(_) | Root::Constant(_) => return false,
            Root::Cell(_) | Root::CapturedCell(_) if self.twins => return true,
            _ => {}
        }
        self.at.iter().any(|&pc| match (&self.f.code[pc].op, root) {
            (Op::SetStatic { index, .. }, Root::CapturedCell(i)) => i == *index as u32 | fixed,
            (Op::SetStatic { .. }, _) => false,
            (_, Root::CapturedCell(i)) if i >= fixed => false,
            (Op::SetCell { cell, .. }, Root::Cell(r)) => *cell == r as usize || !fresh(*cell) || !fresh(r as usize),
            (Op::SetCell { cell, .. }, _) => !fresh(*cell),
            (_, Root::Cell(r)) => !fresh(r as usize),
            _ => true,
        })
    }
}

impl Typed {
    /// The container that the instruction reads or writes by position or asks for its length, and whether as a
    /// text and for its length.
    fn spanned(&self, f: &ir::Function, pc: usize) -> Option<(u32, bool, bool)> {
        if self.policy_at(pc).rules != self.policy.rules { return None; }
        match self.acts.get(&pc)?.as_slice() {
            [Act::Index { on, .. }] => Some((*on, false, false)),
            [Act::Lookup { on, receiver: None, .. }] if self.counts.contains(&pc) => Some((*on, false, true)),
            [Act::Attempt { .. }] => match f.code[pc].op {
                Op::Attempt { id: ir::Intrinsic::TextUnitAt | ir::Intrinsic::TextCodePointAt | ir::Intrinsic::TextCharAt, on, .. } => Some((on as u32, true, false)),
                Op::Attempt { id: ir::Intrinsic::ListPush | ir::Intrinsic::ListPop, on, .. } => Some((on as u32, false, false)),
                _ => None,
            },
            [Act::Effect { .. }] => match f.code[pc].op {
                Op::Append { to, ref items } if items.regs.len() == 1 && !items.open => Some((to as u32, false, false)),
                Op::Length { src, .. } if self.counts.contains(&pc) => Some((src as u32, false, true)),
                Op::GetIndex { on, .. } if self.units.contains_key(&pc) => Some((on as u32, true, false)),
                _ => self.elements.get(&pc).map(|&(on, _)| (on, false, false)),
            },
            _ => None,
        }
    }

    /// Whether the operation runs no code of the program and changes the length of no container. No code
    /// answers for the truth of an object when `truth`, or whether it equals something when `equal`.
    fn harmless(&self, f: &ir::Function, pc: usize, act: &Act, before: &Regs, native: bool, (truth, equal): (bool, bool)) -> bool {
        if native || self.reads_straight(pc, before) { return true; }
        let op = &f.code[pc].op;
        if matches!(op, Op::Length { .. }) { return self.spanned(f, pc).is_some(); }
        match act {
            Act::Set(..) | Act::Copy(..) | Act::Clear { .. } | Act::Goto(_) | Act::Nop | Act::Line | Act::IfNil { .. } | Act::Func(..)
            | Act::Itself(_) | Act::NewCell(..) | Act::GetCell(..) | Act::Upvalue(..) | Act::Capture { .. } | Act::Return(_)
            | Act::Leave(_) | Act::SetCell(..) | Act::SetUpvalue(..) => true,
            // A part of a list can share the elements with it, which moves them.
            Act::Attempt { .. } => {
                use ir::Intrinsic as I;
                match op {
                    Op::Attempt { id: I::ListShift | I::ListReverse, .. } => false,
                    Op::Attempt { id: I::TextSlice | I::TextConcat, kinds, .. } => !kinds.has(abi::ON_LIST),
                    _ => true,
                }
            }
            Act::Lookup { .. } => self.spanned(f, pc).is_some(),
            Act::If { .. } | Act::Truth { .. } => truth,
            Act::Cmp(CmpOp::Eq | CmpOp::Ne, _, x, y) | Act::IfCmp { op: CmpOp::Eq | CmpOp::Ne, x, y, .. }
                if equal && [x, y].into_iter().any(|r| before.get(r) == Some(&Kind::Nil)) => true,
            Act::Cmp(..) | Act::IfCmp { .. } => matches!(op,
                Op::Compare { op: ir::Compare::Strict | ir::Compare::Same, .. } | Op::BranchCompare { op: ir::Compare::Strict | ir::Compare::Same, .. }),
            Act::Effect { .. } => match op {
                Op::GetCapture { .. } | Op::IsKind { .. } | Op::RunsNative { .. } | Op::IsClosure { .. } | Op::StepsPlainly { .. } | Op::RunsBound { .. } | Op::CaptureOf { .. }
                | Op::Append { .. } | Op::DefineField { .. } => true,
                Op::New { kind, .. } => matches!(*kind, abi::LIST | abi::TUPLE | abi::OBJECT),
                _ => false,
            },
            _ => false,
        }
    }

    /// Choose the spans of the loops.
    pub(in super::super) fn find_spans(&mut self, f: &ir::Function, m: &ir::Module, around: &Around<'_>) {
        let mut loops: BTreeMap<usize, usize> = BTreeMap::new();
        for (pc, i) in f.code.iter().enumerate() {
            if let Some(head) = i.op.target().filter(|&to| to <= pc) { let end = loops.entry(head).or_default(); *end = pc.max(*end); }
        }
        // Control comes to the first instruction from nowhere.
        loops.remove(&0);
        loops.retain(|head, end| *end - *head <= MOST_CODE
            && (self.fields.range(*head..=*end).next().is_some() || (*head..=*end).any(|pc| self.spanned(f, pc).is_some())));
        if loops.is_empty() { return; }
        let plain = (!m.library.hooks.iter().any(|(h, _)| matches!(h, abi::Hook::Truth | abi::Hook::Len)),
            !m.library.hooks.iter().any(|(h, _)| matches!(h, abi::Hook::Eq)));
        let mut spans = Spans { windows: (0..f.code.len()).filter(|&pc| !(around.windows)(pc).is_empty()).collect(), ..Default::default() };
        // Only their long way can run anything, and is no way of a loop that has spans.
        let mut units = BTreeSet::new();
        for (&(_, pc), entering) in &self.states {
            let (mut regs, mut committed, policy) = (entering.clone(), false, self.policy_at(pc));
            for act in &self.acts[&pc] {
                let before = regs.clone();
                let native = policy.apply(act, &mut regs, &self.live[&pc], &mut committed, &|r| self.clean.at(pc, r as usize)).is_some();
                if !self.harmless(f, pc, act, &before, native, plain) { spans.ends.insert(pc); }
                if self.units.get(&pc).is_some_and(|(_, key)| before.get(key).copied().is_some_and(numeric)) { units.insert(pc); }
            }
        }
        for (pc, i) in f.code.iter().enumerate() {
            match i.op {
                Op::Attempt { id: ir::Intrinsic::ListPush | ir::Intrinsic::ListPop, on, .. } | Op::Append { to: on, .. } => { spans.grows.insert(pc, on as u32); }
                _ => {}
            }
        }
        let (enters, seldom) = (ir::live::entered(f), seldom(f, around.windows));
        let lists = list_entries(f);
        for (head, end) in loops {
            let turning = turns(head, end, &|pc| self.ways(f, pc).collect());
            let quiet = quiet(head, end, &|pc| if !spans.ends.contains(&pc) || units.contains(&pc) || seldom[pc] {
                self.ways(f, pc).chain((around.windows)(pc)).collect()
            } else { (around.windows)(pc) });
            let often: Vec<usize> = (head..=end).filter(|&pc| !seldom[pc] && quiet[pc - head]).collect();
            self.again.extend(&often);
            let stores = Stores::of(f, (head..=end).filter(|pc| turning[pc - head]), &spans.windows);
            let mut written = BTreeSet::new();
            for pc in (head..=end).filter(|pc| turning[pc - head]) {
                f.code[pc].op.visit(&mut |r, writes| if writes { written.insert(r as u32); });
            }
            let grown: Vec<Root> = often.iter().filter(|&&pc| self.spanned(f, pc).is_none())
                .filter_map(|&pc| Some(root(f, &enters, pc, *spans.grows.get(&pc)?))).collect();
            let mut here = BTreeSet::new();
            for pc in often {
                let Some((on, text, length)) = self.spanned(f, pc) else { continue };
                let from = root(f, &enters, pc, on);
                if matches!(from, Root::Register(r) | Root::Cell(r) if written.contains(&r)) || grown.contains(&from) || stores.change(from) { continue; }
                let n = spans.all.iter().position(|s| s.root == from).unwrap_or(spans.all.len());
                // A span knows one length: the one by the name that its first read has.
                let read = |pc: usize| match &f.code[pc].op { Op::GetField { name, .. } => Some(name), _ => None };
                let kept = spans.all.get(n).and_then(|s| s.length);
                if length && kept.is_some_and(|at| read(at).is_some() && read(pc).is_some() && read(at) != read(pc)) { continue; }
                if !here.contains(&n) && here.len() == MOST_SPANS { continue; }
                if n == spans.all.len() { spans.all.push(Span { root: from, formats: 0, length: None, text: false, grows: false }); }
                here.insert(n);
                let span = &mut spans.all[n];
                let grows = spans.grows.contains_key(&pc);
                span.grows |= grows;
                let usual = if matches!(from, Root::Register(r) if lists.contains(&(head, r))) { EXPECTED_WORDS } else { around.usual };
                let kinds = kinds_of((around.elements)(pc, on), usual);
                span.text |= text;
                if length && kept.is_none_or(|at| read(at).is_none()) { span.length = Some(pc); }
                spans.uses.insert(pc, (n, kinds));
            }
            if here.is_empty() { continue; }
            for pc in head..=end { spans.active.entry(pc).or_default().extend(&here); }
        }
        let ends = std::mem::take(&mut spans.ends);
        spans.settle(&|pc| if !ends.contains(&pc) || units.contains(&pc) {
            self.ways(f, pc).chain((around.windows)(pc)).collect()
        } else { (around.windows)(pc) }, &|pc| self.ways(f, pc).collect());
        spans.ends = ends;
        // A nested loop can give a more specific expectation than its enclosing one.
        // Combine the final uses, omitting lengths which admit every representation.
        for (&pc, &(n, kinds)) in &spans.uses {
            if matches!(f.code[pc].op, Op::GetIndex { .. } | Op::SetIndex { .. }) {
                spans.all[n].formats |= kinds;
            }
        }
        self.spans = spans;
    }
}

impl Spans {
    /// Leave each span only where a use follows. `kept` are the instructions after one which find the spans as it did, and
    /// `next` all of them.
    fn settle(&mut self, kept: &dyn Fn(usize) -> Vec<usize>, next: &dyn Fn(usize) -> Vec<usize>) {
        let mut wanted: BTreeMap<usize, BTreeSet<usize>> = BTreeMap::new();
        let behind = |wanted: &BTreeMap<usize, BTreeSet<usize>>, all: Vec<usize>| -> BTreeSet<usize> { all.iter().filter_map(|to| wanted.get(to)).flatten().copied().collect() };
        loop {
            let mut changed = false;
            for (&pc, active) in self.active.iter().rev() {
                let mut set = behind(&wanted, kept(pc));
                set.extend(self.uses.get(&pc).map(|&(n, _)| n));
                set.retain(|n| active.contains(n));
                if set.len() > wanted.get(&pc).map_or(0, BTreeSet::len) { wanted.insert(pc, set); changed = true; }
            }
            if !changed { break; }
        }
        self.after = self.active.keys().map(|&pc| (pc, behind(&wanted, next(pc)))).collect();
        self.active = wanted;
    }

    fn at(&self, pc: usize) -> impl Iterator<Item = usize> + '_ { self.active.get(&pc).into_iter().flatten().copied() }

    /// The span that the instruction uses.
    pub(super) fn used(&self, pc: usize) -> Option<usize> { self.uses.get(&pc).map(|&(n, _)| n).filter(|n| self.at(pc).any(|m| m == *n)) }

    /// What its elements are expected to be.
    pub(super) fn kinds_at(&self, pc: usize) -> u32 { self.uses.get(&pc).map_or(ANY_KIND, |&(_, kinds)| kinds) }

    /// After an in-bounds check, a view has one of the formats admitted
    /// by `look`. Word containers must have been excluded as well.
    pub(super) fn admitted_at(&self, pc: usize) -> u32 {
        let Some(&(n, wanted)) = self.uses.get(&pc) else { return ANY_KIND };
        let span = &self.all[n];
        let admitted = span.admitted();
        if span.text || admitted & EXPECTED_WORDS != 0 && wanted & EXPECTED_WORDS == 0 { return ANY_KIND; }
        admitted & packed::SUPPORTED
    }

    /// The spans to look for on the way from one instruction to another, or from the general body. A numeric twin
    /// ran in place of the first one when `hit`.
    pub(super) fn entering(&self, from: Option<usize>, hit: bool, to: usize) -> Vec<usize> {
        // Nothing uses a span there, and it is looked for behind that anyway.
        if self.ends.contains(&to) && !self.windows.contains(&to) { return vec![]; }
        let kept = |n: usize| from.is_some_and(|pc| (hit || !self.ends.contains(&pc)) && self.at(pc).any(|m| m == n));
        self.at(to).filter(|&n| !kept(n)).collect()
    }
}

impl Lower<'_, '_, '_> {
    pub(super) fn span(&mut self, n: usize, field: usize) -> Result<Value, String> {
        let bail = self.b.current_block().ok_or("no current block")?;
        Ok(self.numbers(bail)?.get(variable(n, field), TYPES[field]))
    }

    /// Look for spans before the instruction of `node`, where their registers are read later.
    pub(super) fn find_spans(&mut self, t: &Typed, all: Vec<usize>, node: Node) -> Result<(), String> {
        for n in all { self.find_span(t, n, node)?; }
        Ok(())
    }

    fn find_span(&mut self, t: &Typed, n: usize, node: Node) -> Result<(), String> {
        let span = &t.spans.all[n];
        let [none, done] = std::array::from_fn(|_| self.b.create_block());
        for ty in TYPES { self.b.append_block_param(done, ty); }
        // A slot that nobody reads, or that a number took the place of, can hold what is long gone.
        let there = match span.root {
            Root::Register(r) | Root::Cell(r) => t.live[&node.1].contains(&r) && t.states.get(&node).is_some_and(|regs| regs.get(&r).is_none_or(|k| k.ty().is_none())),
            Root::Capture(_) | Root::CapturedCell(_) | Root::Constant(_) => true,
        };
        let loan = match span.root { Root::Register(r) if there => self.loan(r), _ => None };
        if let Some((head, bits)) = loan {
            let half = self.b.iconst(Type::I64, 32);
            let aux = self.b.binary(Bin::Ushr, head, half);
            let [tag, aux] = [head, aux].map(|v| self.b.convert(ConvOp::Wrap, Type::I32, v));
            self.look(t, span, (tag, aux, bits), none, done);
        } else if there {
            let at = match span.root {
                Root::Register(r) => borrowed::word(&mut self.b, self.base, r),
                Root::Capture(index) => self.capture(index, none),
                Root::Cell(r) => {
                    let at = borrowed::word(&mut self.b, self.base, r);
                    self.cell_word(at, none)
                }
                Root::CapturedCell(index) => self.captured_cell(index, none),
                Root::Constant(pc) => {
                    let ir::Op::Const { value, .. } = &self.f.code[pc].op else { return Err("a span of no constant".into()) };
                    let k = self.build.pool.add(value);
                    borrowed::constant_at(&mut self.b, self.ctx, k)
                }
            };
            let [tag, aux] = [abi::TAG_OFFSET, abi::AUX_OFFSET].map(|part| self.b.load(MemKind::I32, at, part as i32));
            let bits = self.b.load(MemKind::I64, at, abi::BITS_OFFSET as i32);
            self.look(t, span, (tag, aux, bits), none, done);
        } else {
            self.b.jump(none, &[]);
        }
        self.b.switch_to_block(none);
        let mut nothing = self.no_span();
        if let Some(code) = span.fixed() { nothing[KIND] = self.int(code); }
        self.b.jump(done, &nothing);
        self.b.switch_to_block(done);
        let values = self.b.block_params(done).to_vec();
        let mut vars = self.numbers(done)?;
        for (field, v) in values.into_iter().enumerate() { vars.set(variable(n, field), v, TYPES[field]); }
        self.forget_positions(Some(n))
    }

    /// What a span has for a register without elements that it could show.
    fn no_span(&mut self) -> [Value; TYPES.len()] {
        let (zero, unknown, kind) = (self.b.iconst(Type::I64, 0), self.b.iconst(Type::I64, -1), self.int(WORDS));
        [zero, zero, zero, kind, unknown, zero, zero, zero, zero]
    }

    /// `length`, which goes to `dst`, was found for the container of the span `n` without that. The span has as many
    /// elements after this, or none.
    pub(super) fn measured(&mut self, n: usize, dst: u32, length: Value) -> Result<(), String> {
        let count = self.span(n, COUNT)?;
        let same = self.b.icmp(IntCC::Eq, count, length);
        for (field, nothing) in self.no_span().into_iter().enumerate() {
            let old = self.span(n, field)?;
            let v = self.b.select(same, old, nothing);
            let bail = self.b.current_block().ok_or("no current block")?;
            self.numbers(bail)?.set(variable(n, field), v, TYPES[field]);
        }
        let accessors = self.overlay()?.accessors.clone();
        accessors.forget_positions(&mut self.b, Some(n));
        accessors.measured(&mut self.b, dst, n);
        Ok(())
    }

    /// Nothing is known any more of the positions in the container of `span`, or in any.
    pub(super) fn forget_positions(&mut self, span: Option<usize>) -> Result<(), String> {
        let accessors = self.overlay()?.accessors.clone();
        accessors.forget_positions(&mut self.b, span);
        Ok(())
    }

    /// Go on where the span `n` has an element at `index`, the position that the instruction reads or writes.
    fn in_bounds(&mut self, n: usize, index: Value, limit: usize, slow: Block) -> Result<(), String> {
        let count = self.span(n, limit)?;
        let key = match self.f.code[self.pc].op { ir::Op::GetIndex { key, .. } if limit == COUNT => Some(key as u32), _ => None };
        let known = key.filter(|_| self.rules.index() != aot_abi::ONE_BASED).and_then(|key| self.overlay.as_ref()?.accessors.inside(key, n));
        let Some(known) = known else {
            self.b.guard_in_bounds(index, count, slow);
            return Ok(());
        };
        let [look, next] = std::array::from_fn(|_| self.b.create_block());
        let known = self.b.use_var(known);
        self.b.brif(known, next, &[], look, &[]);
        self.b.switch_to_block(look);
        self.b.guard_in_bounds(index, count, slow);
        self.b.jump(next, &[]);
        self.b.switch_to_block(next);
        Ok(())
    }

    /// Hand what a word shows of its elements to `done`, or go to `none`.
    fn look(&mut self, t: &Typed, span: &Span, (tag, aux, bits): (Value, Value, Value), none: Block, done: Block) {
        let named = |l: &Self, kind: u8| span.length.is_some_and(|pc| match &l.f.code[pc].op {
            Op::Length { .. } => kind == abi::ON_LIST,
            Op::GetField { name: Const::Text(key), .. } => l.build.ir.library.properties.iter()
                .any(|(on, name, id)| *on == kind && *id == ir::Intrinsic::Length && name.as_bytes() == key.as_slice()),
            _ => false,
        });
        let unknown = self.b.iconst(Type::I64, -1);
        let rules = t.policy.rules;
        let fixed = span.fixed();
        if fixed.is_none() && (span.text || named(self, abi::ON_TEXT)) {
            use crate::string::{ASCII_HINT, CAP_OFFSET, CONS, DATA_OFFSET, LEN_OFFSET, VIEW};
            let [text, other] = std::array::from_fn(|_| self.b.create_block());
            let expected = self.int(abi::TEXT);
            let is_text = self.b.icmp(IntCC::Eq, tag, expected);
            self.b.brif(is_text, text, &[], other, &[]);
            self.b.switch_to_block(text);
            // Each byte is a unit, and the buffer is not built when somebody asks for it.
            let mask = self.int(abi::TEXT_MODE | abi::TEXT_SYMBOL);
            let (mode, units) = (self.b.binary(Bin::Band, aux, mask), self.int(rules.units()));
            let needed = if rules.units() == aot_abi::BYTES { 0 } else { ASCII_HINT };
            let cap = self.b.load(MemKind::I32, bits, CAP_OFFSET as i32);
            let (flags, flat) = (self.int(VIEW | CONS | needed), self.int(needed));
            let form = self.b.binary(Bin::Band, cap, flags);
            let tests = [self.b.icmp(IntCC::Eq, mode, units), self.b.icmp(IntCC::Eq, form, flat)];
            let fits = self.all(&tests);
            self.check(fits, none);
            let count = self.b.load(MemKind::I64U32, bits, LEN_OFFSET as i32);
            let header = self.b.iconst(Type::I64, DATA_OFFSET as i64);
            let (data, zero, kind) = (self.b.binary(Bin::Iadd, bits, header), self.b.iconst(Type::I64, 0), self.int(UNITS));
            let length = if named(self, abi::ON_TEXT) { count } else { unknown };
            self.b.jump(done, &[data, count, zero, kind, length, bits, zero, zero, zero]);
            self.b.switch_to_block(other);
        }
        let reference = self.int(abi::REF);
        let is_object = self.b.icmp(IntCC::Eq, tag, reference);
        self.check(is_object, none);
        let shape = self.b.load(MemKind::I64, bits, abi::RECORD_SHAPE as i32);
        let is_list = borrowed::is_list(&mut self.b, shape);
        let packed = t.policy.packed && fixed != Some(WORDS);
        let other = if packed { self.b.create_block() } else { none };
        let list = if fixed.is_some_and(|kind| kind != WORDS) || span.admitted() & EXPECTED_WORDS == 0 { none } else { self.b.create_block() };
        self.b.brif(is_list, list, &[], other, &[]);
        if list != none { self.look_list(span, shape, bits, named(self, abi::ON_LIST), list, done); }
        if !packed { return; }
        self.b.switch_to_block(other);
        let view = borrowed::even_view(&mut self.b, bits, none);
        self.check_packed(view, none);
        let (packed::Span { start: data, count, kind, .. }, shift) = packed::Span::checked_format(&mut self.b, view, span.admitted(), none);
        let flags = self.b.load(MemKind::I32, view, offset_of!(abi::PackedView, flags) as i32);
        let (lenient, zero32, double) = (self.int(abi::TYPED_LENIENT), self.int(0), self.int(abi::ELEM_F64));
        let lenient = self.b.binary(Bin::Band, flags, lenient);
        let lenient = self.b.icmp(IntCC::Ne, lenient, zero32);
        let double = self.b.icmp(IntCC::Eq, kind, double);
        let open = self.b.binary(Bin::Bor, lenient, double);
        let zero = self.b.iconst(Type::I64, 0);
        let writes = self.b.select(open, count, zero);
        let length = match span.length {
            Some(pc) if matches!(self.f.code[pc].op, Op::Length { .. }) => count,
            // Other views have a length of their own by the same name. The cache of the read tells.
            Some(pc) => {
                let site = self.build.field_site(self.unit, pc);
                let [skip, found] = std::array::from_fn(|_| self.b.create_block());
                let length = self.b.append_block_param(found, Type::I64);
                borrowed::check_length(&mut self.b, self.ctx, view, site, skip);
                self.b.jump(found, &[count]);
                self.b.switch_to_block(skip);
                self.b.jump(found, &[unknown]);
                self.b.switch_to_block(found);
                length
            }
            None => unknown,
        };
        self.b.jump(done, &[data, count, writes, kind, length, bits, zero, zero, shift]);
    }

    fn look_list(&mut self, span: &Span, shape: Value, bits: Value, named: bool, list: Block, done: Block) {
        self.b.switch_to_block(list);
        let borrowed::Items { data, count } = borrowed::own_items(&mut self.b, bits);
        // Only the runtime changes one that is frozen or has its elements from another one.
        let (plain, zero) = (self.b.iconst(Type::I64, abi::PLAIN_LIST as i64), self.b.iconst(Type::I64, 0));
        let open = self.b.icmp(IntCC::Eq, shape, plain);
        let writes = self.b.select(open, count, zero);
        let kind = self.int(WORDS);
        let length = if named { count } else { self.b.iconst(Type::I64, -1) };
        let (storage, room) = if span.grows {
            let offset = self.b.iconst(Type::I64, i64::from(abi::LIST_ITEMS));
            let storage = self.b.binary(Bin::Iadd, bits, offset);
            let room = borrowed::list_room(&mut self.b, storage);
            (storage, self.b.select(open, room, zero))
        } else { (zero, zero) };
        let shift = self.b.iconst(Type::I64, i64::from(abi::WORD_BYTES.trailing_zeros()));
        self.b.jump(done, &[data, count, writes, kind, length, bits, storage, room, shift]);
    }

    /// How many elements the list has whose end the instruction moves, and has room for, when a span knows. With no room
    /// for any it is no such list.
    pub(in super::super) fn spanned_end(&mut self) -> Result<Option<(Value, Value)>, String> {
        let Some(n) = self.overlay.as_ref().and_then(|o| o.span) else { return Ok(None) };
        Ok(Some((self.span(n, COUNT)?, self.span(n, ROOM)?)))
    }

    /// The address of the element at `index` of that list, which has room for it.
    pub(in super::super) fn spanned_place(&mut self, index: Value) -> Result<Value, String> {
        let n = self.overlay()?.span.ok_or("no span")?;
        let data = self.span(n, DATA)?;
        Ok(self.b.scaled_addr(data, index, i64::from(abi::WORD_BYTES)))
    }

    /// That list itself.
    pub(in super::super) fn spanned_owner(&mut self, slow: Block) -> Result<Value, String> {
        let n = self.overlay()?.span.ok_or("no span")?;
        let (storage, zero) = (self.span(n, STORAGE)?, self.b.iconst(Type::I64, 0));
        let known = self.b.icmp(IntCC::Ne, storage, zero);
        self.check(known, slow);
        self.span(n, OBJECT)
    }

    /// That list has its elements elsewhere now, and more room for them.
    pub(in super::super) fn move_storage(&mut self) -> Result<(), String> {
        let n = self.overlay()?.span.ok_or("no span")?;
        let storage = self.span(n, STORAGE)?;
        let (data, room) = (self.b.load(MemKind::I64, storage, 0), borrowed::list_room(&mut self.b, storage));
        let bail = self.b.current_block().ok_or("no current block")?;
        let mut vars = self.numbers(bail)?;
        for (field, v) in [(DATA, data), (ROOM, room)] { vars.set(variable(n, field), v, TYPES[field]); }
        Ok(())
    }

    /// That list has `next` elements now.
    pub(in super::super) fn move_end(&mut self, next: Value) -> Result<(), String> {
        let n = self.overlay()?.span.ok_or("no span")?;
        let storage = self.span(n, STORAGE)?;
        super::super::words::set_length(&mut self.b, storage, next);
        let (length, zero) = (self.span(n, LENGTH)?, self.b.iconst(Type::I64, 0));
        let known = self.b.icmp(IntCC::Sge, length, zero);
        let length = self.b.select(known, next, length);
        let bail = self.b.current_block().ok_or("no current block")?;
        let mut vars = self.numbers(bail)?;
        for (field, v) in [(COUNT, next), (WRITES, next), (LENGTH, length)] { vars.set(variable(n, field), v, TYPES[field]); }
        self.forget_positions(Some(n))
    }

    /// Carry out an [`Op::Append`] to the list of a span. The runtime does it where there is no room, and gives it some.
    pub(super) fn spanned_append(&mut self, t: &Typed, node: Node) -> Result<bool, String> {
        let Some(n) = self.overlay()?.span else { return Ok(false) };
        let Op::Append { to, items } = &self.f.code[node.1].op else { return Ok(false) };
        let (to, item) = (*to as u32, items.regs[0] as u32);
        let [slow, done] = std::array::from_fn(|_| self.b.create_block());
        self.append_word(to, item, None, slow)?;
        self.b.jump(done, &[]);
        self.b.switch_to_block(slow);
        self.b.mark_cold();
        self.known.clear();
        self.call(super::super::Service::Append, to, item, 1, 0)?;
        self.find_span(t, n, node)?;
        self.b.jump(done, &[]);
        self.b.switch_to_block(done);
        self.known.clear();
        Ok(true)
    }

    /// The list whose length the instruction is about to change, where there are spans.
    pub(super) fn growing(&mut self, t: &Typed, pc: usize) -> Option<Value> {
        let on = *t.spans.grows.get(&pc).filter(|_| !t.spans.ends.contains(&pc) && t.spans.at(pc).next().is_some())?;
        Some(self.bits(MemKind::I64, on))
    }

    /// The length of the list `changed` can be another one now, and that can be the list of any span but the one that
    /// the instruction used, which has it already.
    pub(super) fn grown(&mut self, t: &Typed, changed: Value, node: Node) -> Result<(), String> {
        let own = t.spans.used(node.1);
        for n in t.spans.at(node.1).filter(|&n| Some(n) != own).collect::<Vec<_>>() {
            let held = self.span(n, OBJECT)?;
            let same = self.b.icmp(IntCC::Eq, changed, held);
            let [again, next] = std::array::from_fn(|_| self.b.create_block());
            self.b.brif(same, again, &[], next, &[]);
            self.b.switch_to_block(again);
            self.find_span(t, n, node)?;
            self.b.jump(next, &[]);
            self.b.switch_to_block(next);
        }
        Ok(())
    }

    /// Everything the span of the instruction knows may be wrong: its slow way ran.
    pub(super) fn find_again(&mut self, t: &Typed, node: Node) -> Result<(), String> {
        let all = t.spans.after.get(&node.1).into_iter().flatten().copied().collect();
        self.find_spans(t, all, node)
    }

    /// The address of the element at `index`, counted from zero, of the list in `on`.
    pub(super) fn element_address(&mut self, on: u32, index: Value, bail: Block) -> Result<Value, String> {
        let slowly = |l: &mut Self| {
            let object = l.object(on, bail);
            l.word_element(object, index, false, bail)
        };
        let Some(n) = self.overlay()?.span else { return Ok(slowly(self)) };
        let [slow, done] = std::array::from_fn(|_| self.b.create_block());
        let address = self.b.append_block_param(done, Type::I64);
        let at = self.span_word(n, index, COUNT, slow)?;
        self.b.jump(done, &[at]);
        self.b.switch_to_block(slow);
        self.b.mark_cold();
        let at = slowly(self);
        self.b.jump(done, &[at]);
        self.b.switch_to_block(done);
        Ok(address)
    }

    /// Scale once for all formats of a polymorphic access. The span's
    /// data, length, format and shift are always refreshed together.
    fn span_position(&mut self, n: usize, index: Value, kinds: u32) -> Result<Position, String> {
        let data = self.span(n, DATA)?;
        if !Position::several_widths(kinds) {
            return Ok(Position::Index(data, index));
        }
        let shift = self.span(n, SHIFT)?;
        Ok(Position::scaled(&mut self.b, data, index, shift))
    }

    /// The element at `index` of the container in `on`, as [`Self::present_word`] gives it. Containers that keep
    /// numbers without a tag have them read, too. Where any value will do, that is NIL past the end or for a hole,
    /// when nothing else answers for that.
    pub(super) fn element_word(&mut self, on: u32, index: Value, number: bool, test: bool, bail: Block) -> Result<(Value, Value), String> {
        if !self.rules.has(Rules::DOUBLE_NUMBERS) || self.rules.has(Rules::FIELD_ROLES) {
            let at = self.element_address(on, index, bail)?;
            return Ok(self.present_word(at, number, bail));
        }
        let answers = !number && !self.rules.has(Rules::MISSING_THROWS) && self.rules.index() == aot_abi::ZERO_BASED;
        let [apart, done] = std::array::from_fn(|_| self.b.create_block());
        let absent = if answers { apart } else { bail };
        let ty = if number { Type::F64 } else { Type::I64 };
        let (first, second) = (self.b.append_block_param(done, ty), self.b.append_block_param(done, ty));
        let truth = (test && self.overlay()?.span.is_some() && self.overlay()?.kinds != EXPECTED_WORDS).then(|| {
            let block = self.b.create_block();
            let answer = self.b.append_block_param(block, Type::I32);
            (block, answer)
        });
        if let Some(n) = self.overlay()?.span {
            let [words, others] = std::array::from_fn(|_| self.b.create_block());
            self.in_bounds(n, index, COUNT, apart)?;
            let kind = self.span(n, KIND)?;
            let kinds = self.overlay()?.kinds;
            let position = self.span_position(n, index, kinds)?;
            let formats = packed::Formats { kind, wanted: kinds, admitted: self.overlay()?.admitted };
            self.split_words(kind, kinds, words, others, apart);
            self.b.switch_to_block(words);
            let at = position.at(&mut self.b, abi::WORD_BYTES);
            let (head, bits) = self.present_word(at, number, absent);
            self.b.jump(done, &[head, bits]);
            self.b.switch_to_block(others);
            if let Some((block, _)) = truth {
                let v = packed::read_truth(&mut self.b, position, formats, self.rules, apart);
                self.b.jump(block, &[v]);
            } else {
                let v = read_as(&mut self.b, position, formats, false, apart);
                if number {
                    self.b.jump(done, &[v, v]);
                } else {
                    let (head, bits) = (self.b.iconst(Type::I64, i64::from(abi::NUM)), self.b.convert(ConvOp::Bitcast, Type::I64, v));
                    self.b.jump(done, &[head, bits]);
                }
            }
            self.b.switch_to_block(apart);
            self.b.mark_cold();
        } else {
            let object = self.object(on, bail);
            let at = self.word_element(object, index, false, apart);
            let (head, bits) = self.present_word(at, number, absent);
            self.b.jump(done, &[head, bits]);
            self.b.switch_to_block(apart);
        }
        let (head, bits) = self.element_apart(on, index, number, answers, bail)?;
        self.b.jump(done, &[head, bits]);
        self.b.switch_to_block(done);
        if let Some((block, answer)) = truth {
            self.word_truth(first, second, block, bail);
            self.b.switch_to_block(block);
            return Ok((self.b.iconst(Type::I64, i64::from(abi::BOOL)), self.b.convert(ConvOp::Uext, Type::I64, answer)));
        }
        Ok((first, second))
    }

    /// Go on at `words` for a span of kind `kind` that has those, and at `others` for one of numbers. `slow` takes what
    /// is not one of the expected `kinds`.
    fn split_words(&mut self, kind: Value, kinds: u32, words: Block, others: Block, slow: Block) {
        if kinds & EXPECTED_WORDS == 0 { return self.b.jump(others, &[]); }
        let tagged = self.int(WORDS);
        let is_word = self.b.icmp(IntCC::Eq, kind, tagged);
        self.b.brif(is_word, words, &[], if kinds == EXPECTED_WORDS { slow } else { others }, &[]);
    }

    /// The address of a word in the span `n`, or `slow` when it has none at `index`.
    fn span_word(&mut self, n: usize, index: Value, limit: usize, slow: Block) -> Result<Value, String> {
        self.in_bounds(n, index, limit, slow)?;
        let (kind, words) = (self.span(n, KIND)?, self.int(WORDS));
        let fits = self.b.icmp(IntCC::Eq, kind, words);
        self.check(fits, slow);
        let data = self.span(n, DATA)?;
        Ok(self.b.scaled_addr(data, index, i64::from(abi::WORD_BYTES)))
    }

    /// The integer that an element is which is expected to come from a view of those.
    fn element_integer(&mut self, v: Value, bail: Block) -> Value {
        // No element of a view is outside of this. That is known behind all ways to the element then.
        self.whole_of(v, Range::WORD, bail)
    }

    /// `indexed_number` with the span of the instruction, when it has one. For `whole` the number read or stored is
    /// an integer.
    pub(super) fn spanned_number(
        &mut self, on: u32, key: (Value, Kind), src: Option<(Value, Kind)>, whole: bool, policy: Policy, bail: Block,
    ) -> Result<Option<(Value, Option<Value>)>, String> {
        let expected = policy.element_kind();
        let double = |l: &mut Self| src.map(|(v, k)| (if whole { l.b.convert(ConvOp::FromSint, Type::F64, v) } else { v }, k));
        let index = index_word(&mut self.b, key, bail);
        let index = self.element_position(index, policy.rules.index(), bail);
        let Some((n, ty)) = self.overlay()?.span.zip(expected.and_then(Kind::ty)) else {
            let double = double(self);
            let out = self.indexed_number(on, index, double, policy, bail)?;
            if src.is_some() { self.forget_elements(true)?; }
            return Ok(out.map(|(v, tag)| (if whole { self.element_integer(v, bail) } else { v }, tag)));
        };
        let [slow, done] = std::array::from_fn(|_| self.b.create_block());
        if src.is_none() { self.b.append_block_param(done, if whole { Type::I64 } else { ty }); }
        let limit = if src.is_some() { WRITES } else { COUNT };
        let at = if policy.packed && expected == Some(Kind::Num) {
            self.in_bounds(n, index, limit, slow)?;
            let (kind, kinds) = (self.span(n, KIND)?, self.overlay()?.kinds);
            let position = self.span_position(n, index, kinds)?;
            let formats = packed::Formats { kind, wanted: kinds, admitted: self.overlay()?.admitted };
            let [list, typed] = std::array::from_fn(|_| self.b.create_block());
            self.split_words(kind, kinds, list, typed, slow);
            self.b.switch_to_block(typed);
            match src {
                Some((v, k)) => {
                    let v = match k {
                        _ if whole => v,
                        Kind::Num => v,
                        _ => self.b.convert(ConvOp::FromSint, Type::F64, v),
                    };
                    write_element(&mut self.b, position, formats, (v, whole), slow);
                    self.forget_elements(false)?;
                    self.b.jump(done, &[]);
                }
                None => {
                    let v = read_as(&mut self.b, position, formats, whole, slow);
                    self.b.jump(done, &[v]);
                }
            }
            self.b.switch_to_block(list);
            // Both bounds and the word format were checked above.
            position.at(&mut self.b, abi::WORD_BYTES)
        } else {
            self.span_word(n, index, limit, slow)?
        };
        let stored = double(self);
        match self.dense_at(at, stored, expected, bail) {
            Some((v, _)) => {
                let v = if whole { self.element_integer(v, bail) } else { v };
                self.b.jump(done, &[v]);
            }
            None => {
                self.forget_elements(true)?;
                self.b.jump(done, &[]);
            }
        }
        self.b.switch_to_block(slow);
        self.b.mark_cold();
        let stored = double(self);
        let apart = src.is_none() && policy.packed && expected == Some(Kind::Num) && policy.rules.has(Rules::DOUBLE_NUMBERS);
        let read = if apart { Some((self.element_apart(on, index, true, false, bail)?.0, None)) } else { self.indexed_number(on, index, stored, policy, bail)? };
        match read {
            Some((v, _)) => {
                let v = if whole { self.element_integer(v, bail) } else { v };
                self.b.jump(done, &[v]);
            }
            None => {
                self.forget_elements(true)?;
                self.b.jump(done, &[]);
            }
        }
        self.b.switch_to_block(done);
        Ok(self.b.block_params(done).first().map(|&v| (v, None)))
    }

    /// Deliver the length that the span knows. What is not known continues here.
    pub(super) fn spanned_length(&mut self, n: usize, dst: u32) -> Result<(), String> {
        let (length, zero) = (self.span(n, LENGTH)?, self.b.iconst(Type::I64, 0));
        let known = self.b.icmp(IntCC::Sge, length, zero);
        let slow = self.b.create_block();
        self.check(known, slow);
        let count = self.span(n, COUNT)?;
        let accessors = self.overlay()?.accessors.clone();
        accessors.measured(&mut self.b, dst, n);
        let v = self.b.convert(ConvOp::FromSint, Type::F64, count);
        self.deliver(dst, Kind::Num, v, Some(count))?;
        self.b.jump(slow, &[]);
        self.b.switch_to_block(slow);
        self.b.mark_cold();
        self.known.clear();
        Ok(())
    }

    /// The unit at `index` of the text that the instruction reads, and where to go on for one that the span does
    /// not have.
    pub(in super::super) fn spanned_unit(&mut self, index: Value) -> Result<Option<(Value, Block)>, String> {
        let Some(n) = self.overlay.as_ref().and_then(|o| o.span) else { return Ok(None) };
        let slow = self.b.create_block();
        self.in_bounds(n, index, COUNT, slow)?;
        let (kind, units) = (self.span(n, KIND)?, self.int(UNITS));
        let fits = self.b.icmp(IntCC::Eq, kind, units);
        self.check(fits, slow);
        let data = self.span(n, DATA)?;
        let at = self.b.binary(Bin::Iadd, data, index);
        Ok(Some((self.b.load(MemKind::I64U8, at, 0), slow)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{Args, Builder, Compare, Const, Operand, Results};

    const RULES: Rules = Rules::DOUBLE_NUMBERS;

    #[test]
    fn only_the_successful_list_edge_suggests_word_storage() {
        for when in [false, true] {
            let mut b = Builder::new("checked", 1);
            let (test, end) = (b.reg(), b.label());
            b.emit(Op::StepsPlainly { dst: test, src: 0 });
            b.branch(test, when, end);
            b.ret([0]);
            b.bind(end);
            b.ret([test]);
            let f = b.finish().unwrap();
            assert_eq!(list_entries(&f), BTreeSet::from([(if when { 3 } else { 2 }, 0)]));
        }
        let mut b = Builder::new("another test", 1);
        let (test, end) = (b.reg(), b.label());
        b.emit(Op::StepsPlainly { dst: test, src: 0 });
        b.constant(test, Const::Bool(true));
        b.branch(test, true, end);
        b.ret([0]);
        b.bind(end);
        b.ret([test]);
        assert!(list_entries(&b.finish().unwrap()).is_empty());
    }

    /// `for (i = 0; i < on.length; i++) sum += on[i]`, with `also` at the start of each turn. How many spans
    /// the loop has, and the instructions before which one is looked for again.
    fn spans(make: impl FnOnce(&mut Builder) -> usize, also: impl FnOnce(&mut Builder, usize)) -> (usize, Vec<usize>) {
        let mut b = Builder::new("loop", 2);
        b.function().captures = 1;
        let (i, sum, n, v) = (b.reg(), b.reg(), b.reg(), b.reg());
        b.constant(i, Const::Num(0.0));
        b.constant(sum, Const::Num(0.0));
        let on = make(&mut b);
        let end = b.label();
        let head = b.here();
        b.get_field(n, on, "length");
        b.emit(Op::BranchCompare { op: Compare::Lt, lhs: i, rhs: n, when: false, to: end });
        also(&mut b, on);
        b.emit(Op::GetIndex { dst: v, on, key: i });
        b.emit(Op::Binary { dst: sum, op: ir::Arith::Sub, lhs: sum, rhs: Operand::Reg(v), in_place: false });
        b.emit(Op::Increment { dst: i, src: i, by: 1 });
        b.jump(head);
        b.bind(end);
        b.ret([sum]);
        let m = ir::Module { init: vec![], functions: vec![b.finish().unwrap()], rules: RULES, ..Default::default() };
        let f = &m.functions[0];
        let flow = Flow::of(f).unwrap();
        let acts = super::super::super::super::twin::acts_of(&m, 0);
        let policy = Policy { rules: RULES, guess: Kind::Num, suspends: false, packed: false, expects: false, converts: None, texts: false };
        let hint = |pc: usize, r: Option<u32>| match f.code[pc].op {
            Op::GetCapture { .. } | Op::GetCell { .. } | Op::GetCapturedCell { .. } | Op::GetStatic { .. } if r.is_none() => ir::Type::Any,
            _ => ir::Type::Num,
        };
        let mut t = Typed::of(f, &flow, &acts, policy, &Default::default(), &|name| *name == Const::text("length"), &hint, &|_, _| None).unwrap();
        t.find_spans(f, &m, &Around { windows: &|_| vec![], made: &|_| None, fields: &|_| true, literals: &|_, _| None, warm: &|_| true, given: &|_| false, elements: &|_, _| None, usual: ANY_KIND });
        let again = (0..f.code.len() - 1).filter(|&pc| !t.spans.entering(Some(pc), false, pc + 1).is_empty()).collect();
        (t.spans.all.len(), again)
    }

    fn push(b: &mut Builder, on: usize) {
        let made = b.reg();
        let (other, end) = (b.label(), b.label());
        let kinds = ir::Kinds::of(&[abi::ON_LIST]);
        b.emit(Op::Attempt { dst: made, id: ir::Intrinsic::ListPush, on, kinds, callee: None, args: vec![on], other });
        b.jump(end);
        b.bind(other);
        let callee = b.reg();
        b.emit(Op::GetField { dst: callee, on, name: Const::text("push"), called: true });
        b.emit(Op::Call { callee, receiver: Some(on), args: Args::one(on), results: Results::NONE });
        b.bind(end);
    }

    #[test]
    fn a_container_that_the_loop_leaves_alone_is_looked_at_once() {
        // The parameter, before the head of the loop.
        assert_eq!(spans(|_| 0, |_, _| {}), (1, vec![1]));
        // Another list grows, which has a span, too, and the call instead of that can do anything.
        assert_eq!(spans(|_| 0, |b, _| push(b, 1)), (2, vec![1, 7]));
        // One that the function captured stays the same, however often it is read.
        assert_eq!(spans(|b| b.reg(), |b, on| b.emit(Op::GetCapture { dst: on, index: 0 })).0, 1);
    }

    #[test]
    fn what_only_a_way_out_of_the_loop_writes_leaves_the_span() {
        // The list goes when the loop is over, inside of what is between its first and last instruction.
        let leave = |b: &mut Builder, on: usize| {
            let next = b.label();
            b.branch(1, true, next);
            b.constant(on, Const::Nil);
            b.ret([on]);
            b.bind(next);
        };
        assert_eq!(spans(|_| 0, leave).0, 1);
        assert_eq!(spans(|_| 0, |b, on| { let next = b.label(); b.branch(1, true, next); b.constant(on, Const::Nil); b.bind(next); }).0, 0);
    }

    #[test]
    fn the_length_of_a_list_by_itself_needs_no_name() {
        let made = |b: &mut Builder, on: usize| { let n = b.reg(); b.emit(Op::Length { dst: n, src: on }); };
        assert_eq!(spans(|_| 0, made), (1, vec![1]));
    }

    #[test]
    fn a_long_text_of_the_program_is_the_same_each_turn() {
        let constant = |text: &'static str| spans(|b| b.reg(), move |b, on| b.constant(on, Const::text(text))).0;
        assert_eq!((constant("a text that needs a buffer"), constant("short")), (1, 0));
    }

    #[test]
    fn what_each_turn_can_change_has_no_span() {
        assert_eq!(spans(|_| 0, |b, _| b.set_field(1, "x", 1)).0, 0);
        // The one that is copied stays the same, unless the loop writes that, too.
        assert_eq!(spans(|_| 0, |b, on| b.copy(on, 1)).0, 1);
        assert_eq!(spans(|_| 0, |b, on| { b.copy(on, 1); b.copy(1, on); }).0, 0);
    }

    #[test]
    fn a_program_that_names_no_view_can_have_any() {
        let of = |name: &str| {
            let mut b = Builder::new("main", 0);
            let r = b.reg();
            b.emit(Op::GetGlobal { dst: r, name: Const::text(name), optional: false });
            b.ret([r]);
            let mut m = ir::Module { functions: vec![b.finish().unwrap()], ..Default::default() };
            m.library.views = vec![(abi::ELEM_U8, "Bytes".into()), (abi::ELEM_I32, "Ints".into())];
            expected_kinds(&m)
        };
        assert_eq!((of("Ints"), of("Other")), (1 << abi::ELEM_I32 | EXPECTED_WORDS, ANY_KIND));
    }

    #[test]
    fn the_end_of_a_list_moves_with_the_span() {
        assert_eq!(spans(|_| 0, |b, on| push(b, on)), (1, vec![1, 7]));
        let append = |items: Vec<usize>| move |b: &mut Builder, on: usize| b.emit(Op::Append { to: on, items: Args::from(items) });
        assert_eq!(spans(|_| 0, append(vec![1])), (1, vec![1]));
        // Only the runtime adds several at once.
        assert_eq!(spans(|_| 0, append(vec![1, 1])).0, 0);
    }

    #[test]
    fn what_only_some_turns_can_change_is_looked_at_after_those() {
        // `if (other) other.x = 1` and the same where each turn does it.
        let some = |b: &mut Builder, _: usize| { let next = b.label(); b.branch(1, true, next); b.set_field(1, "x", 1); b.bind(next); };
        assert_eq!(spans(|_| 0, some), (1, vec![1, 5]));
        // Nothing follows the second one that uses the span before the third.
        let more = |b: &mut Builder, _: usize| {
            let next = b.label();
            b.branch(1, true, next);
            for name in ["x", "y", "z"] { b.set_field(1, name, 1); }
            b.bind(next);
        };
        assert_eq!(spans(|_| 0, more), (1, vec![1, 7]));
    }

    #[test]
    fn a_container_in_a_variable_is_the_same_until_something_is_stored_there() {
        let cell = |also: fn(&mut Builder, usize, usize)| {
            let mut cells = (0, 0);
            let cells = &mut cells;
            let made = std::cell::Cell::new((0, 0));
            let make = |b: &mut Builder| {
                *cells = (b.reg(), b.reg());
                made.set(*cells);
                b.emit(Op::NewCell { dst: cells.0, src: 0 });
                b.emit(Op::NewCell { dst: cells.1, src: 1 });
                b.reg()
            };
            spans(make, |b, on| { also(b, made.get().0, made.get().1); b.emit(Op::GetCell { dst: on, cell: made.get().0, unset: false }); }).0
        };
        assert_eq!(cell(|_, _, _| {}), 1);
        assert_eq!(cell(|b, _, other| b.emit(Op::SetCell { cell: other, src: 1 })), 1);
        assert_eq!(cell(|b, own, _| b.emit(Op::SetCell { cell: own, src: 1 })), 0);
        assert_eq!(cell(|b, _, _| b.emit(Op::SetCapturedCell { index: 0, src: 1 })), 1);
        let captured = |also: fn(&mut Builder)| spans(|b| b.reg(), move |b, on| { also(b); b.emit(Op::GetCapturedCell { dst: on, index: 0 }); }).0;
        assert_eq!(captured(|_| {}), 1);
        assert_eq!(captured(|b| b.emit(Op::SetCapturedCell { index: 0, src: 1 })), 0);
        let fixed = |stored: usize| spans(|b| b.reg(), move |b, on| {
            b.emit(Op::SetStatic { index: stored, src: 1 });
            b.emit(Op::GetStatic { dst: on, index: 3, unset: false, once: false });
        }).0;
        assert_eq!((fixed(4), fixed(3)), (1, 0));
    }

    #[test]
    fn a_span_is_kept_where_a_twin_ran_but_not_behind_the_call_itself() {
        let all = Spans { active: (1..5).map(|pc| (pc, BTreeSet::from([0]))).collect(), ends: BTreeSet::from([2]), ..Default::default() };
        assert_eq!(all.entering(Some(0), false, 1), [0]);
        assert!(all.entering(Some(1), false, 2).is_empty());
        assert_eq!(all.entering(Some(2), false, 3), [0]);
        assert_eq!(all.entering(None, false, 3), [0]);
        let all = Spans { windows: BTreeSet::from([2]), ..all };
        assert_eq!(all.entering(Some(0), false, 2), [0]);
        assert!(all.entering(Some(2), true, 3).is_empty());
    }
}
