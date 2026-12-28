//! Lists, typed arrays and texts that a loop reads or writes by position, looked at once: where the elements
//! are and how many there are stays in machine registers while nothing in the loop can change that. A read is
//! then one test of the position, and the length needs no load.
//!
//! A look never fails. What is no such container has no elements in its span, so each use of it goes the way it
//! went without one. So a span can be looked for again wherever that is needed: where control comes into the loop, on
//! the way out of an operation that can run anything, and after one that grew the very same list. A loop in
//! which each turn does such an operation has no spans. The calls that an [`Op::Attempt`] or a numeric twin
//! makes unnecessary do not count, as they seldom run, and neither of the two changes another container.
//!
//! The container is one that a register holds, which nothing in the loop writes, one that the running
//! function captured by value, or a constant. All of them own it, so that it stays alive. No release runs code of a program.
use super::*;
use super::super::borrowed;
use crate::aot_abi;
use super::packed::{index_word, read_element, write_element, ANY_KIND};
use crate::ir::Op;
use std::mem::offset_of;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Root {
    Register(u32),
    Capture(u32),
    /// The text that the first instruction with that constant has.
    Constant(usize),
}

struct Span {
    root: Root,
    /// Where its length is read by name.
    length: Option<usize>,
    /// The loop asks for units of a text.
    text: bool,
    /// The kinds that its elements are expected to be of, see [`EXPECTED_WORDS`]. Others go the long way.
    kinds: u32,
}

#[derive(Default)]
pub(super) struct Spans {
    all: Vec<Span>,
    uses: BTreeMap<usize, usize>,
    /// The spans that are right before and after each instruction.
    active: BTreeMap<usize, BTreeSet<usize>>,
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
const EXPECTED_WORDS: u32 = 1 << 31;

/// The SSA variables of a span, apart from the numbers and loans in registers.
const FIRST: u32 = 1 << 28;
const DATA: usize = 0;
const COUNT: usize = 1;
/// How many elements can be written.
const WRITES: usize = 2;
const KIND: usize = 3;
/// The length as the program reads it, or -1 when only a lookup tells.
const LENGTH: usize = 4;
const OBJECT: usize = 5;
const TYPES: [Type; 6] = [Type::I64, Type::I64, Type::I64, Type::I32, Type::I64, Type::I64];

fn variable(span: usize, field: usize) -> u32 { FIRST + (span * 8 + field) as u32 }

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
            _ => {}
        }
        let mut written = false;
        op.visit(&mut |x, writes| written |= writes && x == r);
        if written { break; }
    }
    Root::Register(r as u32)
}

/// The instructions that a call makes only where a shorter way to do the same missed.
fn seldom(f: &ir::Function, windows: &dyn Fn(usize) -> Vec<usize>) -> Vec<bool> {
    let n = f.code.len();
    let mut out = vec![false; n];
    // The way around the elements of a plain list, which only other containers take.
    let mut plain: BTreeMap<usize, bool> = BTreeMap::new();
    for i in &f.code {
        let tests = matches!(i.op, Op::StepsPlainly { .. } | Op::Intact { steps: true, .. });
        i.op.visit(&mut |r, writes| if writes { plain.entry(r).and_modify(|all| *all &= tests).or_insert(tests); });
    }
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

/// The instructions of a loop after which another turn can follow. The others run once, on the way out.
fn turning(f: &ir::Function, head: usize, end: usize) -> Vec<bool> {
    let mut out = vec![false; end - head + 1];
    loop {
        let mut changed = false;
        for pc in (head..=end).rev() {
            if out[pc - head] { continue; }
            let again = successors(pc, &f.code[pc].op).any(|to| to == head || (head..=end).contains(&to) && out[to - head]);
            if again { out[pc - head] = true; changed = true; }
        }
        if !changed { return out; }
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
                Op::Attempt { id: ir::Intrinsic::TextUnitAt, on, .. } => Some((on as u32, true, false)),
                _ => None,
            },
            [Act::Effect { .. }] => match f.code[pc].op {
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
            | Act::Leave(_) | Act::Attempt { .. } | Act::SetCell(..) | Act::SetUpvalue(..) => true,
            Act::Lookup { .. } => self.spanned(f, pc).is_some(),
            Act::If { .. } | Act::Truth { .. } => truth,
            Act::Cmp(CmpOp::Eq | CmpOp::Ne, _, x, y) | Act::IfCmp { op: CmpOp::Eq | CmpOp::Ne, x, y, .. }
                if equal && [x, y].into_iter().any(|r| before.get(r) == Some(&Kind::Nil)) => true,
            Act::Cmp(..) | Act::IfCmp { .. } => matches!(op,
                Op::Compare { op: ir::Compare::Strict | ir::Compare::Same, .. } | Op::BranchCompare { op: ir::Compare::Strict | ir::Compare::Same, .. }),
            Act::Effect { .. } => match op {
                Op::GetCapture { .. } | Op::IsKind { .. } | Op::RunsNative { .. } | Op::IsClosure { .. } | Op::StepsPlainly { .. } | Op::CaptureOf { .. }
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
        loops.retain(|head, end| *end - *head <= MOST_CODE && (*head..=*end).any(|pc| self.spanned(f, pc).is_some()));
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
        for (head, end) in loops {
            let turning = turning(f, head, end);
            let often: Vec<usize> = (head..=end).filter(|&pc| !seldom[pc] && turning[pc - head]).collect();
            if often.iter().any(|pc| spans.ends.contains(pc) && !units.contains(pc)) { continue; }
            let mut written = BTreeSet::new();
            for pc in (head..=end).filter(|pc| turning[pc - head]) {
                f.code[pc].op.visit(&mut |r, writes| if writes { written.insert(r as u32); });
            }
            let grown: Vec<Root> = often.iter().filter_map(|&pc| Some(root(f, &enters, pc, *spans.grows.get(&pc)?))).collect();
            let mut here = BTreeSet::new();
            for pc in often {
                let Some((on, text, length)) = self.spanned(f, pc) else { continue };
                let from = root(f, &enters, pc, on);
                if matches!(from, Root::Register(r) if written.contains(&r)) || grown.contains(&from) { continue; }
                let n = spans.all.iter().position(|s| s.root == from).unwrap_or(spans.all.len());
                // A span knows one length: the one by the name that its first read has.
                let read = |pc: usize| match &f.code[pc].op { Op::GetField { name, .. } => Some(name), _ => None };
                let kept = spans.all.get(n).and_then(|s| s.length);
                if length && kept.is_some_and(|at| read(at).is_some() && read(pc).is_some() && read(at) != read(pc)) { continue; }
                if !here.contains(&n) && here.len() == MOST_SPANS { continue; }
                if n == spans.all.len() { spans.all.push(Span { root: from, length: None, text: false, kinds: 0 }); }
                here.insert(n);
                let span = &mut spans.all[n];
                span.kinds |= match (around.elements)(pc, on) {
                    Some(ir::infer::Elements::Words) => EXPECTED_WORDS,
                    Some(ir::infer::Elements::Numbers(kinds)) => kinds,
                    None => ANY_KIND,
                };
                span.text |= text;
                if length && kept.is_none_or(|at| read(at).is_none()) { span.length = Some(pc); }
                spans.uses.insert(pc, n);
            }
            if here.is_empty() { continue; }
            for pc in head..=end { spans.active.entry(pc).or_default().extend(&here); }
        }
        self.spans = spans;
    }
}

impl Spans {
    fn at(&self, pc: usize) -> impl Iterator<Item = usize> + '_ { self.active.get(&pc).into_iter().flatten().copied() }

    /// The span that the instruction uses.
    pub(super) fn used(&self, pc: usize) -> Option<usize> { self.uses.get(&pc).copied().filter(|n| self.at(pc).any(|m| m == *n)) }

    /// What its elements are expected to be.
    pub(super) fn kinds_at(&self, pc: usize) -> u32 { self.used(pc).map_or(ANY_KIND, |n| self.all[n].kinds) }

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
    fn span(&mut self, n: usize, field: usize) -> Result<Value, String> {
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
            Root::Register(r) => t.live[&node.1].contains(&r) && t.loans.get(&node).is_none_or(|lent| !lent.contains(&r)) && t.states.get(&node).is_some_and(|regs| regs.get(&r).is_none_or(|k| k.ty().is_none())),
            Root::Capture(_) | Root::Constant(_) => true,
        };
        if there {
            let at = match span.root {
                Root::Register(r) => borrowed::word(&mut self.b, self.base, r),
                Root::Capture(index) => self.capture(index, none),
                Root::Constant(pc) => {
                    let ir::Op::Const { value, .. } = &self.f.code[pc].op else { return Err("a span of no constant".into()) };
                    let k = self.build.pool.add(value);
                    borrowed::constant_at(&mut self.b, self.ctx, k)
                }
            };
            self.look(t, span, at, none, done);
        } else {
            self.b.jump(none, &[]);
        }
        self.b.switch_to_block(none);
        let (zero, unknown, kind) = (self.b.iconst(Type::I64, 0), self.b.iconst(Type::I64, -1), self.int(WORDS));
        self.b.jump(done, &[zero, zero, zero, kind, unknown, zero]);
        self.b.switch_to_block(done);
        let values = self.b.block_params(done).to_vec();
        let mut vars = self.numbers(done)?;
        for (field, v) in values.into_iter().enumerate() { vars.set(variable(n, field), v, TYPES[field]); }
        Ok(())
    }

    /// Hand what the word at `at` shows of its elements to `done`, or go to `none`.
    fn look(&mut self, t: &Typed, span: &Span, at: Value, none: Block, done: Block) {
        let tag = self.b.load(MemKind::I32, at, abi::TAG_OFFSET as i32);
        let bits = self.b.load(MemKind::I64, at, abi::BITS_OFFSET as i32);
        let named = |l: &Self, kind: u8| span.length.is_some_and(|pc| match &l.f.code[pc].op {
            Op::Length { .. } => kind == abi::ON_LIST,
            Op::GetField { name: Const::Text(key), .. } => l.build.ir.library.properties.iter()
                .any(|(on, name, id)| *on == kind && *id == ir::Intrinsic::Length && name.as_bytes() == key.as_slice()),
            _ => false,
        });
        let unknown = self.b.iconst(Type::I64, -1);
        let rules = t.policy.rules;
        if span.text || named(self, abi::ON_TEXT) {
            use crate::string::{ASCII_HINT, CAP_OFFSET, CONS, DATA_OFFSET, LEN_OFFSET, VIEW};
            let [text, other] = std::array::from_fn(|_| self.b.create_block());
            let expected = self.int(abi::TEXT);
            let is_text = self.b.icmp(IntCC::Eq, tag, expected);
            self.b.brif(is_text, text, &[], other, &[]);
            self.b.switch_to_block(text);
            // Each byte is a unit, and the buffer is not built when somebody asks for it.
            let aux = self.b.load(MemKind::I32, at, abi::AUX_OFFSET as i32);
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
            self.b.jump(done, &[data, count, zero, kind, length, bits]);
            self.b.switch_to_block(other);
        }
        let reference = self.int(abi::REF);
        let is_object = self.b.icmp(IntCC::Eq, tag, reference);
        self.check(is_object, none);
        let view = self.b.load(MemKind::I64, bits, abi::VIEW_OFFSET as i32);
        self.even(view, true, none);
        let shape = self.b.load(MemKind::I64, view, offset_of!(abi::Direct, shape) as i32);
        let bare = self.b.iconst(Type::I64, abi::library_shape(abi::LIST, true, false) as i64);
        let is_list = self.b.icmp(IntCC::Eq, shape, bare);
        let (list, other) = (self.b.create_block(), if t.policy.packed { self.b.create_block() } else { none });
        self.b.brif(is_list, list, &[], other, &[]);
        self.b.switch_to_block(list);
        let count = borrowed::complete_count(&mut self.b, view, none);
        let writes = self.b.load(MemKind::I64U32, view, offset_of!(abi::Direct, writable) as i32);
        let data = self.b.load(MemKind::I64, view, offset_of!(abi::Direct, data) as i32);
        let kind = self.int(WORDS);
        let length = if named(self, abi::ON_LIST) { count } else { unknown };
        self.b.jump(done, &[data, count, writes, kind, length, bits]);
        if !t.policy.packed { return; }
        self.b.switch_to_block(other);
        self.check_packed(view, none);
        let (data, count, kind) = self.scan_span(view, none);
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
        self.b.jump(done, &[data, count, writes, kind, length, bits]);
    }

    /// The list whose length the instruction is about to change, where there are spans.
    pub(super) fn growing(&mut self, t: &Typed, pc: usize) -> Option<Value> {
        let on = *t.spans.grows.get(&pc).filter(|_| !t.spans.ends.contains(&pc) && t.spans.at(pc).next().is_some())?;
        Some(self.bits(MemKind::I64, on))
    }

    /// The length of the list `changed` can be another one now, and that can be the list of any span.
    pub(super) fn grown(&mut self, t: &Typed, changed: Value, node: Node) -> Result<(), String> {
        for n in t.spans.at(node.1).collect::<Vec<_>>() {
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
        let all = t.spans.at(node.1).collect();
        self.find_spans(t, all, node)
    }

    /// The address of the element at `index`, counted from zero, of the list in `on`.
    pub(super) fn element_address(&mut self, on: u32, index: Value, bail: Block) -> Result<Value, String> {
        let slowly = |l: &mut Self| {
            let view = l.view(on, bail);
            l.even(view, true, bail);
            l.word_element(view, index, false, bail)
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

    /// The element at `index` of the container in `on`, as [`Self::present_word`] gives it. Containers that keep
    /// numbers without a tag have them read, too. Where any value will do, that is NIL past the end or for a hole,
    /// when nothing else answers for that.
    pub(super) fn element_word(&mut self, on: u32, index: Value, number: bool, bail: Block) -> Result<(Value, Value), String> {
        if !self.rules.has(Rules::DOUBLE_NUMBERS) || self.rules.has(Rules::FIELD_ROLES) {
            let at = self.element_address(on, index, bail)?;
            return Ok(self.present_word(at, number, bail));
        }
        let answers = !number && !self.rules.has(Rules::MISSING_THROWS) && self.rules.index() == aot_abi::ZERO_BASED;
        let absent = if answers { self.b.create_block() } else { bail };
        let done = self.b.create_block();
        let ty = if number { Type::F64 } else { Type::I64 };
        let (first, second) = (self.b.append_block_param(done, ty), self.b.append_block_param(done, ty));
        let give = |l: &mut Self, v: Value| {
            if number { return l.b.jump(done, &[v, v]); }
            let (head, bits) = (l.b.iconst(Type::I64, i64::from(abi::NUM)), l.b.convert(ConvOp::Bitcast, Type::I64, v));
            l.b.jump(done, &[head, bits]);
        };
        if let Some(n) = self.overlay()?.span {
            let [words, others, slow] = std::array::from_fn(|_| self.b.create_block());
            let (count, kind, data) = (self.span(n, COUNT)?, self.span(n, KIND)?, self.span(n, DATA)?);
            self.b.guard_in_bounds(index, count, slow);
            let kinds = self.overlay()?.kinds;
            self.split_words(kind, kinds, words, others, slow);
            self.b.switch_to_block(words);
            let at = self.b.scaled_addr(data, index, i64::from(abi::WORD_BYTES));
            let (head, bits) = self.present_word(at, number, absent);
            self.b.jump(done, &[head, bits]);
            self.b.switch_to_block(others);
            let v = read_element(&mut self.b, data, (kind, kinds), index, slow);
            give(self, v);
            self.b.switch_to_block(slow);
            self.b.mark_cold();
        }
        let packed = self.b.create_block();
        let view = self.view(on, bail);
        self.even(view, true, bail);
        let at = self.word_element(view, index, false, packed);
        let (head, bits) = self.present_word(at, number, absent);
        self.b.jump(done, &[head, bits]);
        self.b.switch_to_block(packed);
        self.check_packed(view, absent);
        let (start, count, kind) = self.scan_span(view, bail);
        let outside = if absent == bail { bail } else { self.b.create_block() };
        self.b.guard_in_bounds(index, count, outside);
        let v = self.scan_number(start, kind, index, bail);
        give(self, v);
        if absent != bail {
            // A view of this kind has nothing else at any whole number.
            self.b.switch_to_block(outside);
            let flags = self.b.load(MemKind::I32, view, offset_of!(abi::PackedView, flags) as i32);
            let (mask, zero) = (self.int(abi::TYPED_LENIENT), self.int(0));
            let lenient = self.b.binary(Bin::Band, flags, mask);
            let lenient = self.b.icmp(IntCC::Ne, lenient, zero);
            self.check(lenient, bail);
            let nothing = [self.b.iconst(Type::I64, i64::from(abi::NIL)), self.b.iconst(Type::I64, 0)];
            self.b.jump(done, &nothing);
            // The runtime tells for a list, and finds the field of an object that the number spells.
            self.b.switch_to_block(absent);
            self.record_rules()?;
            let object = self.object(on, bail);
            let ask = self.build.host(&mut self.b, &mut self.refs, super::super::Host::ItemGet)?;
            let at = self.b.call_fn(ask, &[self.ctx, object, index])[0];
            let zero = self.b.iconst(Type::I64, 0);
            let found = self.b.icmp(IntCC::Ne, at, zero);
            self.check(found, bail);
            let (head, bits) = self.present_word(at, false, bail);
            self.b.jump(done, &[head, bits]);
        }
        self.b.switch_to_block(done);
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
        let count = self.span(n, limit)?;
        self.b.guard_in_bounds(index, count, slow);
        let (kind, words) = (self.span(n, KIND)?, self.int(WORDS));
        let fits = self.b.icmp(IntCC::Eq, kind, words);
        self.check(fits, slow);
        let data = self.span(n, DATA)?;
        Ok(self.b.scaled_addr(data, index, i64::from(abi::WORD_BYTES)))
    }

    /// `indexed_number` with the span of the instruction, when it has one.
    pub(super) fn spanned_number(
        &mut self, on: u32, key: (Value, Kind), src: Option<(Value, Kind)>, policy: Policy, bail: Block,
    ) -> Result<Option<(Value, Option<Value>)>, String> {
        let expected = policy.element_kind();
        let Some((n, ty)) = self.overlay()?.span.zip(expected.and_then(Kind::ty)) else {
            let out = self.indexed_number(on, key, src, policy, bail);
            if src.is_some() { self.forget_elements(true)?; }
            return Ok(out);
        };
        let index = index_word(&mut self.b, key, bail);
        let index = self.element_position(index, policy.rules.index(), bail);
        let [slow, done] = std::array::from_fn(|_| self.b.create_block());
        if src.is_none() { self.b.append_block_param(done, ty); }
        let limit = if src.is_some() { WRITES } else { COUNT };
        if policy.packed && expected == Some(Kind::Num) {
            let count = self.span(n, limit)?;
            self.b.guard_in_bounds(index, count, slow);
            let (kind, data, kinds) = (self.span(n, KIND)?, self.span(n, DATA)?, self.overlay()?.kinds);
            let [list, typed] = std::array::from_fn(|_| self.b.create_block());
            self.split_words(kind, kinds, list, typed, slow);
            self.b.switch_to_block(typed);
            match src {
                Some((v, k)) => {
                    let v = match k {
                        Kind::Num => v,
                        _ => self.b.convert(ConvOp::FromSint, Type::F64, v),
                    };
                    write_element(&mut self.b, data, (kind, kinds), index, v, slow);
                    self.forget_elements(false)?;
                    self.b.jump(done, &[]);
                }
                None => {
                    let v = read_element(&mut self.b, data, (kind, kinds), index, slow);
                    self.b.jump(done, &[v]);
                }
            }
            self.b.switch_to_block(list);
        }
        let at = self.span_word(n, index, limit, slow)?;
        match self.dense_at(at, src, expected, bail) {
            Some((v, _)) => self.b.jump(done, &[v]),
            None => {
                self.forget_elements(true)?;
                self.b.jump(done, &[]);
            }
        }
        self.b.switch_to_block(slow);
        self.b.mark_cold();
        match self.indexed_number(on, key, src, policy, bail) {
            Some((v, _)) => self.b.jump(done, &[v]),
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
        let v = self.b.convert(ConvOp::FromSint, Type::F64, length);
        self.deliver(dst, Kind::Num, v, Some(length))?;
        self.b.jump(slow, &[]);
        self.b.switch_to_block(slow);
        self.known.clear();
        Ok(())
    }

    /// The unit at `index` of the text that the instruction reads, and where to go on for one that the span does
    /// not have.
    pub(in super::super) fn spanned_unit(&mut self, index: Value) -> Result<Option<(Value, Block)>, String> {
        let Some(n) = self.overlay.as_ref().and_then(|o| o.span) else { return Ok(None) };
        let slow = self.b.create_block();
        let count = self.span(n, COUNT)?;
        self.b.guard_in_bounds(index, count, slow);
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
        let policy = Policy { rules: RULES, guess: Kind::Num, suspends: false, packed: false, expects: false, converts: None };
        let mut t = Typed::of(f, &flow, &acts, policy, &Default::default(), &|name| *name == Const::text("length"), &super::super::fields::tests::hinted(f)).unwrap();
        t.find_spans(f, &m, &Around { windows: &|_| vec![], made: &|_| None, fields: &|_| true, warm: &|_| true, elements: &|_, _| None });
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
        // Another list grows, and the call instead of that can do anything.
        assert_eq!(spans(|_| 0, |b, _| push(b, 1)), (1, vec![1, 7]));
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
        assert_eq!(spans(|_| 0, |b, on| push(b, on)).0, 0);
        // The one that is copied stays the same, unless the loop writes that, too.
        assert_eq!(spans(|_| 0, |b, on| b.copy(on, 1)).0, 1);
        assert_eq!(spans(|_| 0, |b, on| { b.copy(on, 1); b.copy(1, on); }).0, 0);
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
