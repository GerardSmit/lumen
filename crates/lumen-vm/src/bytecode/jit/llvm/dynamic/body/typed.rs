//! Typed bodies: a second lowering of a function with loops that keeps numbers in machine
//! registers. A value of unknown type is expected to be a number where arithmetic reads it.
//! When it is not, or a result does not fit, the numbers return to the activation and the
//! general body continues at the same instruction.
//!
//! A register that holds a number here is out of date in the activation, but its slot there
//! never holds a reference, so writing it back is a plain store.
use super::{Lower, twin::Input};
use super::super::native;
use super::super::whole::{self, Range, Whole};
use super::super::twin::{arith_kind, comparable, const_kind, converts, counter_kind, invert_kind, join, put, rhs_kind, Act, Acts, Kind, Numbers, Regs, Rhs, Vars};
use crate::aot_abi::dynamic::{self as abi, Intrinsic, Rules};
use crate::bytecode::jit::emit;
use crate::bytecode::{ArithOp, CmpOp};
use crate::ir::{self, successors, Const, Flow, Node};
use lumen_codegen::{BinaryOp as Bin, Block, ConvOp, FunctionBuilder, IntCC, MemKind, Type, UnaryOp, Value};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

mod apart;
mod calls;
pub(super) use calls::Passing;
mod expected;
pub(in super::super) use expected::result as written;
mod fields;
pub(super) use fields::Kept;
mod loans;
pub(super) use loans::Around;
mod packed;
mod paths;
mod spans;
mod straight;
mod used;
pub(super) use packed::read_element;
pub(in super::super) use packed::ANY_KIND;
pub(in super::super) use spans::{expected_kinds, kinds_of};
pub(in super::super) use packed::{borrowed_scalar, index_word, integers, Elements, read_number, write_number, Span, Undo};

/// Larger functions only get the general body.
const MAX_INSTRUCTIONS: usize = 4000;
const MAX_ROUNDS: usize = 32;

#[derive(Clone, Copy)]
pub(in super::super) struct Policy {
    pub rules: Rules,
    /// What an unknown operand is expected to be.
    pub guess: Kind,
    /// Calls may leave and resume the activation.
    pub suspends: bool,
    pub packed: bool,
    /// The result of this instruction is expected to be what `guess` says, see `expected.rs`.
    pub expects: bool,
    /// What this instruction, when it converts something to a number, is expected to find.
    pub converts: Option<Kind>,
    /// This instruction is expected to need the order of texts.
    pub texts: bool,
}

/// An operand to read from the activation first.
#[derive(Clone, Copy)]
struct Need {
    reg: u32,
    kind: Kind,
    /// Accept an integer too, as the float `kind`. The register stays unknown.
    widen: bool,
}

/// Read a double or a compatible integer. Mixed numeric comparison must
/// never round an integer to the adjacent double. Leave the original word
/// in the activation for the general comparison and all subsequent users.
pub(super) fn widen_number(b: &mut FunctionBuilder<'_>, tag: Value, bits: Value, exact: bool, bail: Block) -> Value {
    let num = b.iconst(Type::I32, i64::from(abi::NUM));
    let int = b.iconst(Type::I32, i64::from(abi::INT));
    let float = b.icmp(IntCC::Eq, tag, num);
    let mut integer = b.icmp(IntCC::Eq, tag, int);
    let mut value = bits;
    if exact {
        let safe = emit::exact_range(b, bits);
        integer = b.binary(Bin::Band, integer, safe);
        let int32 = b.iconst(Type::I32, i64::from(abi::INT32));
        let narrow = b.icmp(IntCC::Eq, tag, int32);
        let low = b.convert(ConvOp::Wrap, Type::I32, bits);
        let signed = b.convert(ConvOp::Sext, Type::I64, low);
        value = b.select(narrow, signed, bits);
        integer = b.binary(Bin::Bor, integer, narrow);
    }
    let fits = b.binary(Bin::Bor, float, integer);
    b.guard(fits, bail);
    let as_float = b.convert(ConvOp::Bitcast, Type::F64, bits);
    let converted = b.convert(ConvOp::FromSint, Type::F64, value);
    b.select(float, as_float, converted)
}

pub(in super::super) struct Typed {
    acts: Acts,
    /// The handler state after each node, and the handlers active before it.
    nodes: BTreeMap<Node, (usize, Vec<usize>)>,
    first: usize,
    /// Where ordinary control falls into the frame handler, which the general body does.
    end: Option<Node>,
    /// What is known before each instruction. A number is in a machine register.
    states: BTreeMap<Node, Regs>,
    /// Physical slots that can still own a reference. Unlike register values, ownership
    /// survives the last read. A missing row means we have no proof.
    held: BTreeMap<Node, Vec<bool>>,
    live: BTreeMap<usize, BTreeSet<u32>>,
    /// Nodes at which the general body may take over.
    falls_back: BTreeSet<Node>,
    /// The ways that leave for the general body, see [`declined`].
    declined: BTreeSet<(usize, usize)>,
    /// The rules of the function.
    policy: Policy,
    /// The instructions that follow rules of their own.
    special: BTreeMap<usize, Rules>,
    /// Elements of any type that are read at a number: the register of the list and that of the number.
    elements: BTreeMap<usize, (u32, u32)>,
    /// Those that read what is expected to be a text.
    units: BTreeMap<usize, (u32, u32)>,
    /// The instructions whose result is expected to be a number.
    expected: BTreeSet<usize>,
    /// Those of them that give the length of something.
    counts: BTreeSet<usize>,
    /// The element reads that are expected to find integers of a view.
    integers: BTreeSet<usize>,
    /// What conversions to a number are expected to find.
    converts: BTreeMap<usize, Kind>,
    /// Comparisons that are expected to need the order of texts.
    texts: BTreeSet<usize>,
    /// The numbers before each instruction that are integers, see `whole.rs`.
    whole: BTreeMap<Node, Whole>,
    /// The loans before each instruction, the reads with one way only, and the instructions where a window can
    /// take over, once these are solved. See `loans.rs`.
    loans: BTreeMap<Node, loans::Loans>,
    straight: BTreeSet<usize>,
    /// Copies whose source keeps its physical owner.
    copies: BTreeSet<usize>,
    /// The copies that are the last use of their source, which hand a loan on.
    moves: BTreeSet<usize>,
    /// The instructions that end no loan although the general lowering does them, and the lengths that leave for the
    /// general body when they are not found at once.
    quiet: BTreeSet<usize>,
    /// The attempts that release nothing and run no code of the program, and whether they add to a list.
    tries: BTreeMap<usize, bool>,
    /// The reads of a map by the library, with the registers of the map and of the key. With a number for a key one is
    /// [`Self::straight`].
    gets: BTreeMap<usize, (u32, u32)>,
    lengths: BTreeSet<usize>,
    /// The literals that take their values out of machine registers.
    literals: BTreeMap<usize, super::records::Literal>,
    /// The guards that only look at things and put a prototype in a register.
    guards: BTreeSet<usize>,
    busy: BTreeSet<usize>,
    lends: bool,
    /// The registers that go on the way from an instruction to a join, where nothing reads them any more.
    leaving: BTreeMap<(usize, Node), BTreeSet<u32>>,
    /// The fields among them, and the registers whose object is known before each instruction. See `fields.rs`.
    fields: BTreeMap<usize, (u32, Option<u32>)>,
    /// By instruction, the number of its register and name together, and the registers by that number.
    places: BTreeMap<usize, u32>,
    placed: Vec<u32>,
    /// Deepest loop using each field with its receiver live at the header.
    carried: BTreeMap<u32, usize>,
    /// Places whose numeric value can survive a loop backedge.
    scalars: BTreeSet<u32>,
    shapes: BTreeMap<Node, loans::Loans>,
    /// The paths that fields are read by, and what is known of them before each instruction. See `paths.rs`.
    paths: std::cell::RefCell<Vec<paths::Path>>,
    sums: std::cell::RefCell<paths::Sums>,
    facts: BTreeMap<Node, paths::Facts>,
    /// The containers that loops look at once, see `spans.rs`, and the instructions that a loop gets to again with nothing
    /// in between that can run anything.
    spans: spans::Spans,
    again: BTreeSet<usize>,
    /// The registers whose slot in the activation holds no reference.
    clean: ir::live::Clean,
}

/// The registers an operation writes. None means all.
pub(in super::super) fn writes(act: &Act) -> Option<Vec<u32>> { uses(act, &Regs::new(), false).map(|u| u.writes) }

/// The registers an operation uses when the general lowering runs it. None means all.
struct Uses { reads: Vec<u32>, writes: Vec<u32>, result: Option<Kind> }

fn uses(act: &Act, regs: &Regs, suspends: bool) -> Option<Uses> {
    let of = |reads: Vec<u32>, writes: Vec<u32>| Some(Uses { reads, writes, result: None });
    let holds = |reads: Vec<u32>, to: u32, result| Some(Uses { reads, writes: vec![to], result });
    match act {
        Act::Set(r, Const::Nil) => holds(vec![], *r, Some(Kind::Nil)),
        Act::Clear { first, count } => Some(Uses {
            reads: vec![], writes: (*first..first + count).collect(), result: Some(Kind::Nil),
        }),
        Act::Set(r, _) => holds(vec![], *r, Some(Kind::Object)),
        Act::Copy(a, b) => holds(vec![*b], *a, regs.get(b).copied().filter(|k| k.ty().is_none())),
        Act::Func(a, _) | Act::Itself(a) => holds(vec![], *a, Some(Kind::Object)),
        Act::Arith(op, a, x, y) => {
            let mut reads = vec![*x];
            if let Rhs::Reg(y) = y { reads.push(*y); }
            let text = matches!(y, Rhs::Const(k) if const_kind(k).is_none())
                || reads.iter().any(|r| regs.get(r) == Some(&Kind::Object));
            holds(reads, *a, (*op == ir::Arith::Add && text).then_some(Kind::Object))
        }
        Act::Cmp(_, a, x, y) => holds(vec![*x, *y], *a, Some(Kind::Bool)),
        Act::Index { on, key, value, store: true } => of(vec![*on, *key, *value], vec![]),
        Act::Index { on, key, value, store: false } => of(vec![*on, *key], vec![*value]),
        Act::Truth { dst, src, .. } => holds(vec![*src], *dst, Some(Kind::Bool)),
        Act::Neg(a, b) | Act::Step(a, b, _) | Act::Invert(a, b)
        | Act::GetCell(a, b) | Act::Convert(a, b, ..) => of(vec![*b], vec![*a]),
        Act::Args { first, count } => of(vec![], (*first..first + count).collect()),
        Act::Extras(a, k) => holds(vec![], *a, Some(*k)),
        Act::Intact(a) => holds(vec![], *a, Some(Kind::Bool)),
        Act::Global(a, _) | Act::Upvalue(a, _) => of(vec![], vec![*a]),
        Act::Call { .. } if suspends => None,
        Act::Call { at, args, receiver, want } =>
            of(args.iter().chain(receiver).copied().chain([*at]).collect(), (*at..at + want.max(&2) - 1).collect()),
        Act::Library { dst, id, args } => holds(args.clone(), *dst, native::asks(*id).then_some(Kind::Bool)),
        Act::Attempt { dst, reads, result, .. } => holds(reads.clone(), *dst, *result),
        Act::Goto(_) | Act::Nop | Act::Line => of(vec![], vec![]),
        Act::If { test, .. } | Act::IfNil { test, .. } => of(vec![*test], vec![]),
        Act::IfCmp { x, y, .. } => of(vec![*x, *y], vec![]),
        Act::ForPrep(a, _) | Act::ForLoop(a, _) => of((*a..a + 3).collect(), (*a..a + 3).collect()),
        Act::Return(src) => of(src.iter().copied().collect(), vec![]),
        Act::Leave(reads) => of(reads.clone(), vec![]),
        Act::NewCell(a, b) => holds(vec![*b], *a, Some(Kind::Object)),
        Act::SetCell(a, b) => of(vec![*a, *b], vec![]),
        Act::SetUpvalue(_, a) | Act::StoreGlobal(_, a) => of(vec![*a], vec![]),
        Act::Capture { closure, from, outer, .. } =>
            of(if *outer { vec![*closure] } else { vec![*closure, *from] }, vec![]),
        Act::Lookup { dst, on, receiver, .. } => of(vec![*on], std::iter::once(*dst).chain(*receiver).collect()),
        Act::Effect { reads, writes, result, .. } =>
            Some(Uses { reads: reads.clone(), writes: writes.clone(), result: *result }),
        Act::Unknown => None,
    }
}

/// The registers an operation reads and writes, or None when it can touch any.
pub(in super::super) fn touched(act: &Act, regs: &Regs) -> Option<(Vec<u32>, Vec<u32>)> {
    uses(act, regs, false).map(|u| (u.reads, u.writes))
}

fn numeric(k: Kind) -> bool { matches!(k, Kind::Num | Kind::Int | Kind::Int32) }

impl Policy {
    /// What two operands must be read as so that `fits` holds. None leaves the operation to
    /// the general lowering. With `apart` the kind of one says nothing of the other.
    fn pair(&self, (x, kx): (u32, Option<Kind>), (y, ky): (Option<u32>, Option<Kind>), apart: bool) -> Option<Vec<Need>> {
        let need = |reg, other: Option<Kind>| {
            let kind = other.unwrap_or(self.guess);
            let widen = other == Some(Kind::Num) && (apart || self.guess != Kind::Num);
            (numeric(kind) || kind == Kind::Big && self.rules.has(Rules::DISTINCT_BIGINTS)).then_some(Need { reg, kind, widen })
        };
        let mut needs = Vec::new();
        if kx.is_none() { needs.push(need(x, ky)?); }
        if ky.is_none() { if y != Some(x) { needs.push(need(y?, kx)?); } }
        Some(needs)
    }

    /// How registers carry out an operation after `needs` are read. None when they do not.
    fn native(&self, act: &Act, regs: &Regs) -> Option<Vec<Need>> {
        let known = |r: &u32| regs.get(r).copied();
        let typed = |r: &u32| known(r).is_some_and(|k| k.ty().is_some()).then(Vec::new);
        match act {
            Act::Set(_, value) => const_kind(value)?.ty().map(|_| vec![]),
            Act::Copy(_, b) => typed(b),
            Act::Index { on, key, value, store } if typed(on).is_none() => {
                // A polymorphic packed load leaves its exact INT or NUM
                // word in the frame. It can still index a second array
                // without guessing the tag or changing later uses.
                if *on == *key || !known(key).map_or(self.packed, numeric) { return None; }
                (!store || known(value).is_some_and(numeric)).then(Vec::new)
            }
            Act::Arith(op, dst, x, y) => {
                let (kx, ky) = (known(x), rhs_kind(regs, y));
                let from = match y { Rhs::Reg(r) => Some(*r), Rhs::Const(_) => None };
                let mut needs = self.pair((*x, kx), (from, ky), false)?;
                if op.number().is_some() && (kx == Some(Kind::Num) || ky == Some(Kind::Num)) {
                    // With a real double operand, INT arithmetic also yields a
                    // double. When the unknown source is overwritten here, its
                    // original tag need not be promoted around the loop.
                    for need in &mut needs {
                        if need.reg == *dst { need.widen = true; }
                    }
                }
                if op.number().is_none() && self.rules.number_bits() && kx != Some(Kind::Big) && ky != Some(Kind::Big) {
                    // Unknown operands may have different integer tags. Borrow
                    // each as a double without changing the source slot.
                    for need in &mut needs { need.kind = Kind::Num; need.widen = true; }
                }
                let read = |k: Option<Kind>, r: Option<u32>| k.or_else(|| needs.iter().find(|n| Some(n.reg) == r).map(|n| n.kind));
                arith_kind(self.rules, *op, read(kx, Some(*x))?, read(ky, from)?).map(|_| needs)
            }
            Act::Cmp(op, _, x, y) | Act::IfCmp { op, x, y, .. } => {
                let (kx, ky) = (known(x), known(y));
                if self.texts || kx.is_none() && ky.is_none() && matches!(op, CmpOp::Eq | CmpOp::Ne) { return None; }
                let apart = matches!(op, CmpOp::Eq | CmpOp::Ne) || !self.rules.has(Rules::DOUBLE_NUMBERS);
                let needs = self.pair((*x, kx), (Some(*y), ky), apart)?;
                let kind = kx.or(ky).unwrap_or(self.guess);
                comparable(*op, kx.or(Some(kind)), ky.or(Some(kind))).then_some(needs)
            }
            Act::Truth { src: r, .. } | Act::If { test: r, .. } | Act::IfNil { test: r, .. } => typed(r),
            Act::Neg(_, b) => known(b).filter(|&k| k == Kind::Num || k == Kind::Int).map(|_| vec![]),
            Act::Invert(_, b) => {
                let widen = self.rules.has(Rules::COERCES_TO_NUMBER);
                let k = known(b).unwrap_or(if widen { Kind::Num } else { self.guess });
                invert_kind(self.rules, k)?;
                Some(if known(b).is_some() { vec![] } else { vec![Need { reg: *b, kind: k, widen }] })
            }
            Act::Step(_, b, _) => match known(b) {
                Some(k) => (numeric(k) || k == Kind::Big && self.rules.has(Rules::DISTINCT_BIGINTS)).then(Vec::new),
                None => Some(vec![Need { reg: *b, kind: self.guess, widen: false }]),
            },
            Act::ForPrep(a, _) | Act::ForLoop(a, _) => {
                let mut needs = Vec::new();
                let kind = (*a..a + 3).find_map(|r| known(&r)).unwrap_or(self.guess);
                if !matches!(kind, Kind::Num | Kind::Int) { return None; }
                for reg in *a..a + 3 {
                    match known(&reg) {
                        Some(k) if k == kind => {}
                        None => needs.push(Need { reg, kind, widen: false }),
                        Some(_) => return None,
                    }
                }
                Some(needs)
            }
            Act::Convert(_, b, to, _) => match known(b) {
                Some(k) => converts(k, *to).then(Vec::new),
                None => converts(self.guess, *to).then(|| vec![Need { reg: *b, kind: self.guess, widen: false }]),
            },
            Act::Library { id, args, .. } => {
                // A question can be about anything, and its answer needs no number.
                let guess = match id {
                    Intrinsic::NumberOf | Intrinsic::ToNumber => self.converts,
                    _ => (!native::asks(*id)).then_some(self.guess),
                };
                let mut needs: Vec<Need> = Vec::new();
                let mut kinds = Vec::with_capacity(args.len());
                for r in args {
                    let k = known(r).or(guess)?;
                    if known(r).is_none() && !needs.iter().any(|n| n.reg == *r) { needs.push(Need { reg: *r, kind: k, widen: false }); }
                    kinds.push(k);
                }
                native::computed(*id, self.rules, &kinds).map(|_| needs)
            }
            Act::Goto(_) | Act::Nop | Act::Intact(_) => Some(vec![]),
            _ => None,
        }
    }

    /// Apply an operation to what is known. Returns what it reads first, or None when the
    /// general lowering runs it. After an effect nothing may fall back, as the instruction
    /// would repeat.
    /// `clean` tells which slots of the activation hold no reference here.
    fn apply(&self, act: &Act, regs: &mut Regs, live: &BTreeSet<u32>, committed: &mut bool, clean: &dyn Fn(u32) -> bool) -> Option<Vec<Need>> {
        let risky = risky(act);
        let Some(needs) = self.native(act, regs).filter(|needs| !*committed || needs.is_empty() && !risky) else {
            // An instruction can repeat what only fills registers that it does not read itself.
            let repeats = matches!(act, Act::Set(..) | Act::Copy(..) | Act::Effect { pure: true, .. });
            match uses(act, regs, self.suspends) {
                None => regs.clear(),
                Some(u) => {
                    *committed |= !matches!(act, Act::Line) && !(repeats && u.writes.iter().all(|r| !live.contains(r)));
                    let expected = (self.expects && u.result.is_none() && u.writes.len() == 1).then_some(self.guess);
                    for r in u.writes { put(regs, r, u.result.or(expected)); }
                    return None;
                }
            }
            *committed = true;
            return None;
        };
        for n in &needs { if !n.widen { regs.insert(n.reg, n.kind); } }
        let read = |r: &u32| needs.iter().find(|n| n.reg == *r).map(|n| n.kind).or_else(|| regs.get(r).copied());
        let result = match act {
            Act::Set(r, value) => Some((*r, const_kind(value))),
            Act::Copy(a, b) | Act::Neg(a, b) | Act::Step(a, b, _) => Some((*a, read(b))),
            Act::Invert(a, b) => Some((*a, read(b).and_then(|k| invert_kind(self.rules, k)))),
            Act::Arith(op, a, x, y) => {
                let y = match y { Rhs::Reg(r) => read(r), Rhs::Const(k) => const_kind(k) };
                Some((*a, read(x).zip(y).and_then(|(x, y)| arith_kind(self.rules, *op, x, y))))
            }
            Act::Convert(a, _, to, _) => Some((*a, Some(*to))),
            Act::Library { dst, id, args } => {
                let kinds: Option<Vec<Kind>> = args.iter().map(read).collect();
                Some((*dst, kinds.and_then(|kinds| native::computed(*id, self.rules, &kinds))))
            }
            // A dense word load guards the expected kind. A polymorphic
            // packed load can produce either an INT word or a double.
            Act::Index { value, store: false, .. } => Some((*value, self.element_kind())),
            Act::Cmp(_, a, ..) | Act::Truth { dst: a, .. } | Act::Intact(a) => Some((*a, Some(Kind::Bool))),
            _ => None,
        };
        if let Some((r, kind)) = result {
            // The activation may hold a reference there, which is released first.
            *committed |= live.contains(&r) && regs.get(&r).is_none_or(|k| k.ty().is_none()) && !clean(r);
            put(regs, r, kind);
        }
        Some(needs)
    }

    fn element_kind(&self) -> Option<Kind> {
        if self.packed { self.rules.has(Rules::DOUBLE_NUMBERS).then_some(Kind::Num) }
        else { Some(self.guess) }
    }
}

/// Whether registers may give up on an operation.
fn risky(act: &Act) -> bool {
    matches!(act, Act::Arith(..) | Act::Neg(..) | Act::Step(..) | Act::Index { .. } | Act::ForPrep(..) | Act::ForLoop(..) | Act::Convert(..))
}

fn target(act: &Act) -> Option<usize> {
    match *act {
        Act::Goto(to) | Act::If { to, .. } | Act::IfNil { to, .. } | Act::IfCmp { to, .. }
        | Act::ForPrep(_, to) | Act::ForLoop(_, to) | Act::Attempt { to, .. } => Some(to),
        _ => None,
    }
}

/// Whether the element read at `pc` is only stored elsewhere, where it can be a number as well as anything else.
fn moved(f: &ir::Function, pc: usize, dst: u32) -> bool {
    for i in f.code.iter().skip(pc + 1).take(8) {
        if let ir::Op::SetIndex { src, .. } = i.op { if src as u32 == dst { return true; } }
        let mut touches = false;
        i.op.visit(&mut |r, _| touches |= r as u32 == dst);
        if touches || i.op.ends() || i.op.target().is_some() { break; }
    }
    false
}

/// Whether nothing of this type is a number.
fn no_number(ty: ir::Type) -> bool { matches!(ty, ir::Type::Text | ir::Type::Bool | ir::Type::Object(_)) }

/// Prefer a tagged load when the consumer needs an arbitrary value or
/// a loop supplies its keys by iteration. This is a cost choice only.
/// The ordinary load still guards the container, key, presence and bounds.
/// An independent numeric accumulator can remain promoted across the load.
fn tagged_read(f: &ir::Function, pc: usize, key: u32, dst: u32, rules: Rules, expected: bool) -> bool {
    if used::tagged(f, pc, dst as usize, rules, expected) { return true; }
    // A Next result can be a string key even in otherwise numeric code.
    for i in f.code[..pc].iter().rev().take(8) {
        if matches!(i.op, ir::Op::Next { dst, .. } if dst as u32 == key) { return true; }
        let mut writes = false;
        i.op.visit(&mut |r, write| writes |= write && r as u32 == key);
        if writes || i.op.ends() { break; }
    }
    false
}

/// The registers that something writes, and whether only operations do for which `what` holds.
fn written_by(f: &ir::Function, what: impl Fn(&ir::Op) -> bool) -> BTreeMap<usize, bool> {
    let mut out = BTreeMap::new();
    for i in &f.code {
        let fits = what(&i.op);
        i.op.visit(&mut |r, writes| if writes { out.entry(r).and_modify(|all| *all &= fits).or_insert(fits); });
    }
    out
}

/// Where an integer lies that an instruction counts.
fn counted(f: &ir::Function, pc: usize) -> Range {
    match f.code[pc].op {
        ir::Op::Attempt { id: Intrinsic::TextUnitAt | Intrinsic::TextCodePointAt, .. } => Range::new(0, char::MAX as i64),
        ir::Op::Attempt { id: Intrinsic::ListPush, .. } | ir::Op::Length { .. } | ir::Op::GetField { .. } => Range::new(0, u32::MAX as i64),
        _ => Range::ALL,
    }
}

/// The ways, by the instructions at both ends, that a program takes only after it changed what it relies on in the
/// library, see [`ir::Op::Intact`]. What a loop knows is not worth forgetting for the sake of those.
fn declined(f: &ir::Function) -> BTreeSet<(usize, usize)> {
    let answers = written_by(f, |op| matches!(op, ir::Op::Intact { steps: false, .. }));
    let heads: BTreeSet<usize> = f.code.iter().enumerate().filter_map(|(pc, i)| i.op.target().filter(|&to| to <= pc)).collect();
    f.code.iter().enumerate().filter_map(|(pc, i)| {
        let ir::Op::Branch { test, when, to } = i.op else { return None };
        let no = if when { pc + 1 } else { to };
        (answers.get(&test) == Some(&true) && !heads.contains(&no) && to != pc + 1).then_some((pc, no))
    }).collect()
}

impl Typed {
    fn empty(policy: Policy) -> Self {
        Self {
            policy, acts: BTreeMap::new(), nodes: BTreeMap::new(), first: 0, end: None, special: BTreeMap::new(),
            states: BTreeMap::new(), held: BTreeMap::new(), live: BTreeMap::new(), falls_back: BTreeSet::new(), declined: BTreeSet::new(),
            elements: BTreeMap::new(), units: BTreeMap::new(), expected: BTreeSet::new(), counts: BTreeSet::new(), integers: BTreeSet::new(), converts: BTreeMap::new(), texts: BTreeSet::new(), whole: BTreeMap::new(),
            loans: BTreeMap::new(), straight: BTreeSet::new(), copies: BTreeSet::new(), moves: BTreeSet::new(), quiet: BTreeSet::new(), tries: BTreeMap::new(), gets: BTreeMap::new(), lengths: BTreeSet::new(), literals: BTreeMap::new(),
            guards: BTreeSet::new(), busy: BTreeSet::new(), lends: false, leaving: BTreeMap::new(), fields: BTreeMap::new(), places: BTreeMap::new(), placed: vec![],
            carried: BTreeMap::new(), scalars: BTreeSet::new(),
            shapes: BTreeMap::new(), paths: Default::default(), sums: Default::default(), facts: BTreeMap::new(), spans: Default::default(), again: BTreeSet::new(),
            clean: Default::default(),
        }
    }

    /// `length` tells whether a field of this name is the length of lists, and `hint` what an instruction is expected
    /// to find in a register that it reads, or to leave where it writes without one. `kinds` tells what elements it is
    /// expected to find in a register.
    pub fn of(
        f: &ir::Function, flow: &Flow, acts: &Acts, policy: Policy, clean: &ir::live::Clean, length: &dyn Fn(&Const) -> bool,
        hint: &dyn Fn(usize, Option<u32>) -> ir::Type, kinds: &dyn Fn(usize, u32) -> Option<ir::infer::Elements>,
    ) -> Option<Self> {
        if acts.len() > MAX_INSTRUCTIONS { return None; }
        let nodes = flow.nodes.iter().map(|&((state, pc), out)| {
            ((state, pc), (out, flow.handlers(state).iter().map(|h| h.at).collect()))
        }).collect();
        let first = flow.start();
        let end = f.frame_handler.map(|h| (first, h.at));
        let mut acts = acts.clone();
        let (mut elements, mut units) = (BTreeMap::new(), BTreeMap::new());
        let doubles = policy.guess == Kind::Num && policy.rules.has(Rules::DOUBLE_NUMBERS);
        let mut expected = expected::numbers(f, policy.rules);
        expected.retain(|&pc| !no_number(hint(pc, None)));
        if doubles {
            expected.extend(f.code.iter().enumerate().filter(|(pc, i)| match &i.op {
                // Whatever has a length by that name has a number there.
                ir::Op::GetField { name, called: false, .. } => length(name),
                ir::Op::Length { .. } => true,
                // What the whole program only has numbers for needs no use nearby that says so. A field or a key that is
                // absent gives none either, which this does not tell.
                ir::Op::Call { .. } | ir::Op::GetCell { .. } | ir::Op::GetCapturedCell { .. } | ir::Op::GetCapture { .. } | ir::Op::CaptureOf { .. }
                | ir::Op::GetStatic { .. } | ir::Op::GetGlobal { .. } => hint(*pc, None) == ir::Type::Num,
                _ => false,
            }).map(|(pc, _)| pc));
        }
        let is_number = |ty: ir::Type| matches!(ty, ir::Type::Num | ir::Type::Int | ir::Type::Int32 | ir::Type::Float32);
        let converts = f.code.iter().enumerate().filter_map(|(pc, i)| match &i.op {
            ir::Op::Library { id: Intrinsic::NumberOf | Intrinsic::ToNumber, args, .. } if args.len() == 1 => match hint(pc, Some(args[0] as u32)) {
                ir::Type::Bool => Some((pc, Kind::Bool)),
                ir::Type::Num => Some((pc, Kind::Num)),
                _ => None,
            },
            _ => None,
        }).collect();
        let texts = f.code.iter().enumerate().filter(|(pc, i)| match i.op {
            ir::Op::Compare { op, lhs, rhs, .. } | ir::Op::BranchCompare { op, lhs, rhs, .. } =>
                matches!(op, ir::Compare::Lt | ir::Compare::Le | ir::Compare::Gt | ir::Compare::Ge)
                    && [lhs, rhs].into_iter().any(|r| hint(*pc, Some(r as u32)) == ir::Type::Text),
            _ => false,
        }).map(|(pc, _)| pc).collect();
        for (&pc, acts) in &mut acts {
            if let [Act::Index { on, key, value, store: true }] = acts.as_slice() {
                // A name is no position.
                if doubles && no_number(hint(pc, Some(*key))) {
                    acts[0] = Act::Effect { reads: vec![*on, *key, *value], writes: vec![], result: None, pure: false };
                }
            }
            if let [Act::Index { on, key, value, store: false }] = acts.as_slice() {
                // Only what is known to be used as a number, at what is known to be a position, is read as one. Else
                // each read of anything else would leave for the general body.
                let ty = hint(pc, None);
                let numeric_view = doubles && policy.packed && matches!(kinds(pc, *on), Some(ir::infer::Elements::Numbers(_)));
                let likely = doubles && (is_number(ty) || ty == ir::Type::Any && (expected.contains(&pc) || numeric_view));
                let number = !doubles || is_number(hint(pc, Some(*key)))
                    && (likely || ty == ir::Type::Any && moved(f, pc, *value));
                if !number || tagged_read(f, pc, *key, *value, policy.rules, likely) {
                    // A unit of a text is no word that lies somewhere.
                    let text = hint(pc, Some(*on)) == ir::Type::Text;
                    if !doubles || !text { elements.insert(pc, (*on, *key)); }
                    if text && policy.rules.index() == crate::aot_abi::ZERO_BASED { units.insert(pc, (*on, *key)); }
                    acts[0] = Act::Effect {
                        reads: vec![*on, *key], writes: vec![*value], result: None, pure: false,
                    };
                }
            }
            // One lowering builds a closure with all it captures.
            if acts.len() < 2 { continue; }
            if let Act::Func(a, _) = acts[0] {
                let reads = acts.iter().filter_map(|act| match act { Act::Capture { from, outer: false, .. } => Some(*from), _ => None });
                *acts = vec![Act::Effect { reads: reads.collect(), writes: vec![a], result: Some(Kind::Object), pure: false }];
            }
        }
        // Control the operations do not describe needs the general body.
        for (&pc, acts) in &acts {
            let mut to: BTreeSet<usize> = acts.iter().filter_map(target).collect();
            to.insert(pc + 1);
            if successors(pc, &f.code[pc].op).any(|n| !to.contains(&n)) { return None; }
        }
        let special = f.code.iter().enumerate().filter_map(|(pc, i)| i.rules.map(|rules| (pc, rules))).collect();
        expected.retain(|pc| match acts.get(pc).map(Vec::as_slice) {
            Some([act]) => uses(act, &Regs::new(), false).is_some_and(|u| matches!(u.writes[..], [r] if Some(r as usize) == expected::result(&f.code[*pc].op))),
            _ => false,
        });
        let counts = expected.iter().copied()
            .filter(|&pc| doubles && match &f.code[pc].op {
                ir::Op::GetField { name, .. } => length(name),
                ir::Op::Length { .. } => true,
                ir::Op::Attempt { id, .. } => matches!(id, Intrinsic::TextUnitAt | Intrinsic::TextCodePointAt),
                _ => false,
            }).collect();
        let integers = acts.iter().filter(|(pc, acts)| doubles && policy.packed && match acts[..] {
            [Act::Index { on, store: false, .. }] => matches!(kinds(**pc, on), Some(ir::infer::Elements::Numbers(kinds)) if kinds & !packed::INTEGERS == 0),
            _ => false,
        }).map(|(&pc, _)| pc).collect();
        let mut t = Self { declined: declined(f), elements, units, expected, counts, integers, converts, texts, acts, nodes, first, end, special, clean: clean.clone(), ..Self::empty(policy) };
        t.liveness(f);
        t.solve(f)?;
        Some(t)
    }

    /// Where control can go on after an instruction in the typed body.
    fn ways<'a>(&'a self, f: &'a ir::Function, pc: usize) -> impl Iterator<Item = usize> + 'a {
        successors(pc, &f.code[pc].op).filter(move |&to| !self.declined.contains(&(pc, to)))
    }

    /// The policy of the instruction at `pc`.
    fn policy_at(&self, pc: usize) -> Policy {
        Policy {
            rules: self.special.get(&pc).copied().unwrap_or(self.policy.rules),
            expects: self.expected.contains(&pc),
            converts: self.converts.get(&pc).copied(),
            texts: self.texts.contains(&pc),
            ..self.policy
        }
    }

    /// The instructions at which control can enter when the numbers known there are present. What nobody reads any
    /// more can be anything.
    pub fn entries(&self) -> impl Iterator<Item = Node> + '_ {
        let checked = |k: &Kind| matches!(k, Kind::Nil | Kind::Object) || k.ty().is_some();
        self.states.iter().filter(move |(node, regs)| regs.iter().all(|(r, k)| checked(k) || !self.live[&node.1].contains(r))).map(|(&node, _)| node)
    }

    pub fn fallbacks(&self) -> impl Iterator<Item = Node> + '_ { self.falls_back.iter().copied() }

    fn liveness(&mut self, f: &ir::Function) {
        let all: BTreeSet<u32> = self.acts.values().flatten().filter_map(|a| uses(a, &Regs::new(), false))
            .flat_map(|u| u.reads.into_iter().chain(u.writes)).collect();
        let mut pads: BTreeMap<usize, BTreeSet<usize>> = BTreeMap::new();
        for ((_, pc), (_, handlers)) in &self.nodes { pads.entry(*pc).or_default().extend(handlers); }
        loop {
            let mut changed = false;
            for (&pc, acts) in self.acts.iter().rev() {
                let at = |live: &BTreeMap<usize, BTreeSet<u32>>, pc| live.get(&pc).cloned().unwrap_or_default();
                let falls = successors(pc, &f.code[pc].op).any(|to| to == pc + 1);
                let mut live = if falls { at(&self.live, pc + 1) } else { BTreeSet::new() };
                for act in acts.iter().rev() {
                    if let Act::Goto(to) = act { live = at(&self.live, *to); continue; }
                    if matches!(act, Act::Return(_) | Act::Leave(_)) { live.clear(); }
                    if let Some(to) = target(act) { live.extend(at(&self.live, to)); }
                    match uses(act, &Regs::new(), false) {
                        None => live.clone_from(&all),
                        Some(u) => {
                            for r in &u.writes { live.remove(r); }
                            live.extend(u.reads);
                        }
                    }
                }
                for pad in &pads[&pc] { live.extend(at(&self.live, *pad)); }
                if self.live.get(&pc) != Some(&live) { self.live.insert(pc, live); changed = true; }
            }
            if !changed { return; }
        }
    }

    /// What every path into an instruction knows, where `promoted` values are read on entry
    /// to a loop because the loop itself keeps them in registers.
    fn solve(&mut self, f: &ir::Function) -> Option<()> {
        let mut promoted: BTreeMap<Node, Regs> = BTreeMap::new();
        let mut banned: BTreeSet<(Node, u32)> = BTreeSet::new();
        let used = expected::Used::of(f, self.policy.rules);
        for _ in 0..MAX_ROUNDS {
            self.falls_back.clear();
            let edges = self.flow(f, &promoted)?;
            let mut into: BTreeMap<Node, Vec<(bool, &Regs)>> = BTreeMap::new();
            for (from, to, regs) in &edges { into.entry(*to).or_default().push((to.1 <= from.1, regs)); }
            let mut changed = false;
            for (to, edges) in into {
                let mut backs = edges.iter().filter(|e| e.0).map(|e| e.1);
                let mut stays: Regs = match backs.next() {
                    Some(first) => first.iter().filter(|(_, k)| k.ty().is_some()).map(|(&r, &k)| (r, k)).collect(),
                    // What is a number on some of the ways here and used as one is checked on the others.
                    None if self.policy.guess == Kind::Num => {
                        let some = edges.iter().flat_map(|(_, regs)| regs.iter()).filter(|(_, k)| **k == Kind::Num).map(|(&r, _)| r);
                        let some: BTreeSet<u32> = some.filter(|r| edges.iter().any(|(_, regs)| !regs.contains_key(r))).collect();
                        some.into_iter().filter(|&r| used.as_number(f, to.1, r as usize)).map(|r| (r, Kind::Num)).collect()
                    }
                    None => continue,
                };
                for regs in backs { join(&mut stays, regs); }
                stays.retain(|r, k| !banned.contains(&(to, *r)) && self.live[&to.1].contains(r)
                    && edges.iter().all(|(_, regs)| regs.get(r).is_none_or(|found| found == k)));
                let held = promoted.entry(to).or_default();
                held.retain(|r, k| {
                    let keep = stays.get(r) == Some(k);
                    if !keep { banned.insert((to, *r)); changed = true; }
                    keep
                });
                for (r, k) in stays {
                    if self.states[&to].contains_key(&r) || held.contains_key(&r) || banned.contains(&(to, r)) { continue; }
                    held.insert(r, k);
                    changed = true;
                }
            }
            if !changed {
                let edges: Vec<(Node, Node)> = edges.iter().map(|&(from, to, _)| (from, to)).collect();
                if self.policy.guess == Kind::Num { self.find_whole(f, &edges); }
                self.falls_back.extend(promoted.iter().filter(|(_, regs)| !regs.is_empty()).map(|(&node, _)| node));
                return Some(());
            }
        }
        None
    }

    /// Solve which numbers before each instruction are integers on every path, and where they lie.
    fn find_whole(&mut self, f: &ir::Function, edges: &[(Node, Node)]) {
        let numbers = |node: Node, whole: &mut Whole| whole.retain(|r| self.states[&node].get(r) == Some(&Kind::Num));
        let back = |from: Node, to: Node| to.1 <= from.1;
        let heads: BTreeSet<Node> = edges.iter().filter(|(from, to)| back(*from, *to)).map(|&(_, to)| to).collect();
        let seldom = spans::seldom(f, &|_| vec![]);
        // What a loop makes an integer in every turn was nearly always one before, unless a constant says otherwise.
        let usual = |from: Node, to: Node| if heads.contains(&to) { back(from, to) } else { !seldom[from.1] || seldom[to.1] };
        let odd = whole::odd(&f.code);
        let may = |to: Node, r: u32| self.live[&to.1].contains(&r) && self.states[&to].get(&r) == Some(&Kind::Num) && !(heads.contains(&to) && odd.contains(&r));
        let found = whole::solve_checking((self.first, 0), edges, back, usual, may, |from, to, before| {
            let (mut whole, pc) = (before.clone(), from.1);
            for act in &self.acts[&pc] {
                let result = match act {
                    _ if self.counts.contains(&pc) => writes(act).and_then(|w| Some((*w.first()?, counted(f, pc)))),
                    Act::Index { value, store: false, .. } if self.integers.contains(&pc) =>
                        self.policy_at(pc).native(act, &self.states[&from]).map(|_| (*value, Range::WORD)),
                    _ => whole::made(act, &whole).and_then(whole::checked),
                };
                whole.after(act, result);
                if !whole.passes(act, pc + 1, to.1, self.policy_at(pc).rules) { return None; }
            }
            numbers(to, &mut whole);
            Some(whole)
        });
        self.whole = found;
    }

    /// Solve the states and return what is known along every edge.
    fn flow(&mut self, f: &ir::Function, promoted: &BTreeMap<Node, Regs>) -> Option<Vec<(Node, Node, Regs)>> {
        self.states = BTreeMap::from([((self.first, 0), Regs::new())]);
        self.held.clear();
        // Fresh activations start with nil outside the parameters. Bound the extra
        // storage independently of the size of a sparse register file.
        if self.nodes.len().saturating_mul(f.regs) <= 4 * 1024 * 1024 {
            let inputs = ir::live::inputs(f);
            self.held.insert((self.first, 0), (0..f.regs).map(|r| r < inputs).collect());
        }
        let mut work = vec![(self.first, 0usize)];
        let mut out: BTreeMap<Node, Vec<(Node, Regs)>> = BTreeMap::new();
        while let Some(node) = work.pop() {
            let pc = node.1;
            let state = self.nodes.get(&node)?.0;
            let mut regs = self.states[&node].clone();
            let mut held = self.held.get(&node).cloned().unwrap_or_default();
            let (mut edges, mut live, mut committed) = (Vec::new(), true, false);
            let policy = self.policy_at(pc);
            for act in self.acts.get(&pc)? {
                let before = regs.clone();
                let needs = policy.apply(act, &mut regs, &self.live[&pc], &mut committed, &|r| self.clean.at(pc, r as usize));
                // Only a successful path continues here. A native definition
                // releases the previous owner, even if its SSA result dies.
                if !held.is_empty() {
                    if let Some(u) = uses(act, &regs, policy.suspends) {
                        for r in u.writes {
                            if let Some(slot) = held.get_mut(r as usize) {
                                // One that missed left what was there.
                                *slot = matches!(act, Act::Attempt { .. }) && *slot || needs.is_none() && !matches!(regs.get(&r), Some(Kind::Nil))
                                    && regs.get(&r).is_none_or(|k| k.ty().is_none());
                            }
                        }
                    } else {
                        held.fill(true);
                    }
                }
                if self.leaves(node, &before) { self.falls_back.insert(node); }
                if needs.is_none() && policy.expects { self.falls_back.insert((state, pc + 1)); }
                if needs.is_some_and(|n| risky(act) || !n.is_empty()) { self.falls_back.insert(node); }
                edges.extend(target(act).map(|to| ((state, to), regs.clone())));
                if matches!(act, Act::Goto(_) | Act::Return(_) | Act::Leave(_)) { live = false; break; }
            }
            if live && self.acts.contains_key(&(pc + 1)) { edges.push(((state, pc + 1), regs)); }
            edges.retain(|(to, _)| Some(*to) != self.end);
            edges.retain(|(to, _)| {
                let leaves = self.declined.contains(&(pc, to.1));
                if leaves { self.falls_back.insert(*to); }
                !leaves
            });
            for (to, regs) in &mut edges {
                let live = self.live.get(&to.1)?;
                regs.retain(|r, _| live.contains(r));
                let mut entering = regs.clone();
                for (r, k) in promoted.get(to).into_iter().flatten() { entering.entry(*r).or_insert(*k); }
                let mut changed = match self.states.get_mut(to) {
                    None => { self.states.insert(*to, entering); true }
                    Some(old) => join(old, &entering),
                };
                if !held.is_empty() {
                    let old = self.held.entry(*to).or_insert_with(|| held.clone());
                    for (dst, &src) in old.iter_mut().zip(&held) {
                        changed |= src && !*dst;
                        *dst |= src;
                    }
                }
                if changed { work.push(*to); }
            }
            out.insert(node, edges);
        }
        Some(out.into_iter().flat_map(|(from, edges)| edges.into_iter().map(move |(to, regs)| (from, to, regs))).collect())
    }

    /// Whether the instruction may leave for the general body before it does anything, see `straight.rs`.
    fn leaves(&self, node: Node, before: &Regs) -> bool {
        self.expected.contains(&node.1) && !self.counts.contains(&node.1)
            || self.elements.get(&node.1).is_some_and(|(_, key)| before.get(key).copied().is_some_and(numeric))
    }

    fn vacant(&self, node: Node, r: u32) -> bool {
        self.held.get(&node).and_then(|row| row.get(r as usize)) == Some(&false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::Builder;

    #[test]
    fn only_elements_that_are_numbers_at_positions_are_read_as_numbers() {
        // `return on[key]`, and `on[key]` in a product.
        let read = |product: bool, hint: &dyn Fn(usize, Option<u32>) -> ir::Type| {
            let mut b = Builder::new("f", 2);
            let v = b.reg();
            b.emit(ir::Op::GetIndex { dst: v, on: 0, key: 1 });
            if product { b.emit(ir::Op::Binary { dst: v, op: ir::Arith::Mul, lhs: v, rhs: ir::Operand::Const(Const::Num(2.0)), in_place: false }); }
            b.ret([v]);
            let rules = Rules::DOUBLE_NUMBERS;
            let m = ir::Module { functions: vec![b.finish().unwrap()], rules, ..Default::default() };
            let flow = Flow::of(&m.functions[0]).unwrap();
            let acts = super::super::super::twin::acts_of(&m, 0);
            let policy = Policy { rules, guess: Kind::Num, suspends: false, packed: true, expects: false, converts: None, texts: false };
            let t = Typed::of(&m.functions[0], &flow, &acts, policy, &Default::default(), &|_| false, hint, &|_, _| None).unwrap();
            matches!(t.acts[&0][..], [Act::Index { .. }])
        };
        let types = |key: ir::Type, value: ir::Type| move |_: usize, r: Option<u32>| if r.is_some() { key } else { value };
        use ir::Type::{Any, Num, Text};
        assert!(read(true, &types(Num, Num)) && read(true, &types(Num, Any)));
        // What is only passed on is read as any value, which nothing can make wrong.
        assert!(!read(false, &types(Num, Num)) && !read(false, &types(Num, Any)) && !read(true, &types(Num, Text)));
        assert!(!read(true, &types(Text, Num)) && !read(true, &types(Any, Any)));
    }

    #[test]
    fn loop_comparisons_can_keep_numeric_view_elements_in_registers() {
        let mut b = Builder::new("loop", 3);
        let value = b.reg();
        b.constant(1, Const::Num(0.0));
        let head = b.here();
        b.emit(ir::Op::GetIndex { dst: value, on: 0, key: 1 });
        b.emit(ir::Op::BranchCompare { op: ir::Compare::Strict, lhs: value, rhs: 2, when: true, to: head });
        b.ret([value]);
        let rules = Rules::DOUBLE_NUMBERS;
        let m = ir::Module { functions: vec![b.finish().unwrap()], rules, ..Default::default() };
        let flow = Flow::of(&m.functions[0]).unwrap();
        let acts = super::super::super::twin::acts_of(&m, 0);
        let policy = Policy { rules, guess: Kind::Num, suspends: false, packed: true, expects: false, converts: None, texts: false };
        let hint = |_: usize, r: Option<u32>| if r == Some(1) { ir::Type::Num } else { ir::Type::Any };
        for view in [false, true] {
            let kinds = |_: usize, _: u32| view.then_some(ir::infer::Elements::Numbers(1 << abi::ELEM_U8));
            let t = Typed::of(&m.functions[0], &flow, &acts, policy, &Default::default(), &|_| false, &hint, &kinds).unwrap();
            assert_eq!(matches!(t.acts[&1][..], [Act::Index { .. }]), view);
            assert_eq!(t.integers.contains(&1), view);
        }
    }

    #[test]
    fn what_the_program_only_has_numbers_for_is_expected_to_be_one() {
        // `return on.name`, and `return on(key)`: no use that tells anything.
        let expects = |call: bool, ty: ir::Type| {
            let mut b = Builder::new("f", 2);
            if call { b.call(0, 0, [1]); }
            else { b.emit(ir::Op::GetField { dst: 0, on: 0, name: Const::text("name"), called: false }); }
            b.ret([0]);
            let rules = Rules::DOUBLE_NUMBERS;
            let m = ir::Module { functions: vec![b.finish().unwrap()], rules, ..Default::default() };
            let flow = Flow::of(&m.functions[0]).unwrap();
            let acts = super::super::super::twin::acts_of(&m, 0);
            let policy = Policy { rules, guess: Kind::Num, suspends: false, packed: true, expects: false, converts: None, texts: false };
            let hint = |_: usize, r: Option<u32>| if r.is_some() { ir::Type::Any } else { ty };
            Typed::of(&m.functions[0], &flow, &acts, policy, &Default::default(), &|_| false, &hint, &|_, _| None).unwrap().expected.len()
        };
        assert_eq!(expects(true, ir::Type::Num), 1);
        assert_eq!(expects(true, ir::Type::Any), 0);
        assert_eq!(expects(true, ir::Type::Text), 0);
        // It can be absent.
        assert_eq!(expects(false, ir::Type::Num), 0);
    }

    #[test]
    fn a_number_on_one_way_into_a_join_is_checked_on_the_other_where_it_is_used_as_one() {
        let known = |used: bool| {
            let mut b = Builder::new("f", 2);
            let x = b.reg();
            let (other, join) = (b.label(), b.label());
            b.branch(1, true, other);
            b.constant(x, Const::Num(1.0));
            b.jump(join);
            b.bind(other);
            b.emit(ir::Op::GetIndex { dst: x, on: 0, key: 1 });
            let at = 4;
            b.bind(join);
            if used { b.binary(x, ir::Arith::Mul, x, x); }
            b.ret([x]);
            let rules = Rules::DOUBLE_NUMBERS;
            let m = ir::Module { functions: vec![b.finish().unwrap()], rules, ..Default::default() };
            let flow = Flow::of(&m.functions[0]).unwrap();
            let acts = super::super::super::twin::acts_of(&m, 0);
            let policy = Policy { rules, guess: Kind::Num, suspends: false, packed: true, expects: false, converts: None, texts: false };
            let t = Typed::of(&m.functions[0], &flow, &acts, policy, &Default::default(), &|_| false, &|_, _| ir::Type::Any, &|_, _| None).unwrap();
            t.states[&(flow.entry().0, at)].get(&(x as u32)).copied()
        };
        assert_eq!(known(true), Some(Kind::Num));
        assert_eq!(known(false), None);
    }

    #[test]
    fn projected_arguments_use_only_exact_promoted_scalars() {
        let direct = [(1, Kind::Num), (1, Kind::Num), (2, Kind::Bool), (3, Kind::Int)];
        for (reg, kind) in direct { assert!(!needs_word(reg, kind, &direct, &[])); }
        assert!(!needs_word(9, Kind::Int32, &direct, &[]));
        assert!(needs_word(1, Kind::Int, &direct, &[]));
        assert!(needs_word(3, Kind::Int32, &direct, &[]));
        let mixed = [(1, Kind::Num), (1, Kind::Borrowed), (2, Kind::Bool)];
        assert!(needs_word(1, Kind::Num, &mixed, &[]));
        let read = Input::Field { on: 2, site: 8 };
        assert!(needs_word(2, Kind::Bool, &mixed, &[read]));
        assert!(!needs_word(2, Kind::Bool, &mixed, &[Input::Field { on: 1, site: 8 }]));
    }

    #[test]
    fn skipping_a_call_window_reloads_every_written_promoted_register() {
        let mut b = Builder::new("loop", 3);
        let f = b.regs(2);
        b.copy(f, 0);
        b.copy(f + 1, 1);
        b.call(f, f, [f + 1]);
        b.get_field(1, f, "answer");
        b.ret([1, 2]);
        let fun = b.finish().unwrap();
        let entering = Regs::from([(1, Kind::Num), (2, Kind::Int), (f as u32, Kind::Num), (f as u32 + 1, Kind::Bool)]);
        assert_eq!(survivors(&fun, &entering, 0, 3), Regs::from([(1, Kind::Num), (2, Kind::Int)]));
        assert_eq!(survivors(&fun, &entering, 0, 4), Regs::from([(2, Kind::Int)]));
        assert_eq!(survivors(&fun, &entering, 2, 4),
            Regs::from([(2, Kind::Int), (f as u32 + 1, Kind::Bool)]));
    }

    #[test]
    fn the_answer_about_the_library_is_a_bool_in_a_register_that_commits_nothing() {
        let policy = Policy { rules: Rules::default(), guess: Kind::Num, suspends: false, packed: false, expects: false, converts: None, texts: false };
        for before in [false, true] {
            let (mut regs, mut committed) = (Regs::new(), before);
            let needs = policy.apply(&Act::Intact(1), &mut regs, &BTreeSet::new(), &mut committed, &|_| true);
            assert!(needs.is_some_and(|needs| needs.is_empty()));
            assert_eq!((regs, committed), (Regs::from([(1, Kind::Bool)]), before));
        }
    }

    #[test]
    fn mixed_comparison_borrows_a_number_without_retagging_the_bound() {
        let policy = Policy { rules: Rules::default(), guess: Kind::Num, suspends: false, packed: false, expects: false, converts: None, texts: false };
        for (x, y) in [(0, 1), (1, 0)] {
            let mut regs = Regs::from([(0, Kind::Num)]);
            let act = Act::Cmp(CmpOp::Lt, 2, x, y);
            let apply = |regs: &mut Regs, mut committed| policy.apply(&act, regs, &BTreeSet::new(), &mut committed, &|_| false);
            let needs = apply(&mut regs, false).unwrap();
            assert_eq!(needs.len(), 1);
            assert!(needs[0].widen && needs[0].reg == 1);
            assert_eq!(regs, Regs::from([(0, Kind::Num), (2, Kind::Bool)]));
            assert!(apply(&mut regs, true).is_none());
        }
    }

    #[test]
    fn only_an_order_says_that_the_other_operand_is_a_number_too() {
        let policy = Policy { rules: Rules::DOUBLE_NUMBERS, guess: Kind::Num, suspends: false, packed: true, expects: true, converts: None, texts: false };
        for (op, both) in [(CmpOp::Lt, true), (CmpOp::Ge, true), (CmpOp::Eq, false), (CmpOp::Ne, false)] {
            let mut regs = Regs::from([(0, Kind::Num)]);
            let act = Act::IfCmp { op, x: 0, y: 1, when: true, to: 0 };
            policy.apply(&act, &mut regs, &BTreeSet::new(), &mut false, &|_| false).unwrap();
            assert_eq!(regs.get(&1), both.then_some(&Kind::Num), "{op:?}");
        }
    }

    #[test]
    fn mixed_arithmetic_borrows_a_replaced_integer_without_promoting_unknown_pairs() {
        let policy = Policy { rules: Rules::COERCES_TO_NUMBER, guess: Kind::Num, suspends: false, packed: true, expects: false, converts: None, texts: false };
        for (x, y) in [(0, 1), (1, 0)] {
            let mut regs = Regs::from([(0, Kind::Num)]);
            let act = Act::Arith(ir::Arith::Add, 1, x, Rhs::Reg(y));
            let needs = policy.apply(&act, &mut regs, &BTreeSet::new(), &mut false, &|_| false).unwrap();
            assert_eq!(needs.len(), 1);
            assert!(needs[0].widen && needs[0].reg == 1);
            assert_eq!(regs[&1], Kind::Num);
            let unknown = policy.native(&act, &Regs::new()).unwrap();
            assert!(unknown.iter().all(|n| !n.widen));
            let keep = Act::Arith(ir::Arith::Add, 2, x, Rhs::Reg(y));
            let reads = policy.native(&keep, &Regs::from([(0, Kind::Num)])).unwrap();
            assert!(!reads[0].widen);
        }
    }

    #[test]
    fn mixed_comparison_bails_before_rounding_or_coercing() {
        use lumen_codegen::{interp::{run, BufferEnv}, Function, Signature};
        let mut f = Function::new("bound", Signature::new(vec![Type::I32, Type::I64], vec![Type::I32, Type::F64]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let (tag, bits) = (b.block_params(entry)[0], b.block_params(entry)[1]);
        let bail = b.create_block();
        let v = widen_number(&mut b, tag, bits, true, bail);
        let hit = b.iconst(Type::I32, 1);
        b.ret(&[hit, v]);
        b.switch_to_block(bail);
        let (miss, zero) = (b.iconst(Type::I32, 0), b.f64const(0.0));
        b.ret(&[miss, zero]);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let read = |tag, bits| run(&f, &mut BufferEnv { mem: vec![] }, &[u64::from(tag), bits]).unwrap();
        for n in [-emit::EXACT, -1, 0, 17, emit::EXACT] {
            assert_eq!(read(abi::INT, n as u64), [1, (n as f64).to_bits()]);
        }
        for n in [i64::MIN, -emit::EXACT - 1, emit::EXACT + 1, i64::MAX] {
            assert_eq!(read(abi::INT, n as u64), [0, 0]);
        }
        for v in [-0.0, 0.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 0.25] {
            assert_eq!(read(abi::NUM, v.to_bits()), [1, v.to_bits()]);
        }
        assert_eq!(read(abi::INT32, u64::from(u32::MAX)), [1, (-1.0_f64).to_bits()]);
        for tag in [abi::NIL, abi::BOOL, abi::REF, abi::SHORT] { assert_eq!(read(tag, 1), [0, 0]); }
    }

    #[test]
    fn ownership_survives_dead_values_and_joins_all_loop_edges() {
        for reference in [false, true] {
            let mut b = Builder::new("temporary", 1);
            let (head, join) = (b.here(), b.label());
            let r = b.reg();
            let value = if reference { Const::Text(b"retained".to_vec()) } else { Const::Num(2.0) };
            b.constant(r, Const::Num(1.0));
            b.branch(0, true, join);
            b.constant(r, value.clone());
            b.bind(join);
            b.branch(0, true, head);
            b.ret([0]);
            let f = b.finish().unwrap();
            let flow = Flow::of(&f).unwrap();
            let r = r as u32;
            let acts = Acts::from([
                (0, vec![Act::Set(r, Const::Num(1.0))]),
                (1, vec![Act::If { test: 0, when: true, to: 3 }]),
                (2, vec![Act::Set(r, value)]),
                (3, vec![Act::If { test: 0, when: true, to: 0 }]),
                (4, vec![Act::Return(Some(0))]),
            ]);
            let policy = Policy { rules: Rules::default(), guess: Kind::Num, suspends: false, packed: false, expects: false, converts: None, texts: false };
            let t = Typed::of(&f, &flow, &acts, policy, &ir::live::Clean::default(), &|_| false, &|_, _| ir::Type::Num, &|_, _| None).unwrap();
            let node = |pc| (flow.start(), pc);
            assert!(!t.vacant(node(0), 0));
            assert!(!t.states[&node(1)].contains_key(&r));
            assert!(t.vacant(node(1), r));
            assert_eq!(t.vacant(node(3), r), !reference);
            assert_eq!(t.vacant(node(0), r), !reference);
        }
    }

    #[test]
    fn bulk_cleanup_keeps_incoming_owners_and_releases_the_whole_range() {
        let mut b = Builder::new("owners", 2);
        let temporary = b.reg();
        let head = b.here();
        b.constant(temporary, Const::Num(2.0));
        b.emit(ir::Op::Clear { first: 1, count: 2 });
        b.emit(ir::Op::Release { src: temporary });
        b.branch(0, true, head);
        b.ret([1]);
        let f = b.finish().unwrap();
        let flow = Flow::of(&f).unwrap();
        let acts = Acts::from([
            (0, vec![Act::Set(temporary as u32, Const::Num(2.0))]),
            (1, vec![Act::Clear { first: 1, count: 2 }]),
            (2, vec![Act::Set(temporary as u32, Const::Nil)]),
            (3, vec![Act::If { test: 0, when: true, to: 0 }]),
            (4, vec![Act::Return(Some(1))]),
        ]);
        let policy = Policy { rules: Rules::default(), guess: Kind::Num, suspends: false, packed: false, expects: false, converts: None, texts: false };
        let t = Typed::of(&f, &flow, &acts, policy, &ir::live::Clean::default(), &|_| false, &|_, _| ir::Type::Num, &|_, _| None).unwrap();
        let node = |pc| (flow.start(), pc);
        assert!(!t.vacant(node(1), 1));
        assert!(t.vacant(node(1), temporary as u32));
        assert!(!t.vacant(node(2), 0));
        assert!(t.vacant(node(2), 1));
        assert!(t.vacant(node(2), temporary as u32));
        assert_eq!(t.states[&node(4)][&1], Kind::Nil);
    }

    #[test]
    fn collected_keywords_are_an_owned_input() {
        let mut b = Builder::new("keywords", 1);
        b.function().traits.collects_named = true;
        let rest = b.reg();
        b.constant(rest, Const::Num(2.0));
        b.ret([rest]);
        let m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() };
        assert_eq!(ir::live::inputs(&m.functions[0]), 2);
        assert!(!ir::infer::module(&m)[0].plain(rest));
        assert!(!ir::live::Ends::of(&m.functions[0]).free_at(0, rest));
    }

    #[test]
    fn tagged_elements_keep_an_independent_numeric_loop_counter() {
        for truth in [false, true] {
            let mut b = Builder::new("loop", 3);
            let dst = b.reg();
            b.constant(1, Const::Num(1.0));
            let head = b.here();
            b.emit(ir::Op::GetIndex { dst, on: 0, key: 1 });
            if truth { b.branch(dst, true, head); } else { b.emit(ir::Op::BranchCompare { op: ir::Compare::Lt, lhs: dst, rhs: 1, when: true, to: head }); }
            b.ret([1, dst]);
            let f = b.finish().unwrap();
            let flow = Flow::of(&f).unwrap();
            let value = dst as u32;
            let acts = Acts::from([
                (0, vec![Act::Set(1, Const::Num(1.0))]),
                (1, vec![Act::Index { on: 0, key: 1, value, store: false }]),
                (2, vec![if truth { Act::If { test: value, when: true, to: 1 } } else { Act::IfCmp { op: CmpOp::Lt, x: value, y: 1, when: true, to: 1 } }]),
                (3, vec![Act::Leave(vec![1, value])]),
            ]);
            let p = Policy { rules: Rules::DOUBLE_NUMBERS, guess: Kind::Num, suspends: false, packed: true, expects: false, converts: None, texts: false };
            let t = Typed::of(&f, &flow, &acts, p, &ir::live::Clean::default(), &|_| false, &|_, _| ir::Type::Num, &|_, _| None).unwrap();
            let regs = &t.states[&(flow.start(), 2)];
            assert_eq!(regs.get(&1), Some(&Kind::Num));
            assert_eq!(regs.get(&value), (!truth).then_some(&Kind::Num));
            // A miss leaves for the general body, also where the element is no number.
            assert!(t.falls_back.contains(&(flow.start(), 1)));
        }
    }

    #[test]
    fn indexed_keys_choose_a_tagged_read_only_until_replaced() {
        for replace in [false, true] {
            let mut b = Builder::new("keys", 5);
            b.emit(ir::Op::Next { dst: 1, iterator: 2, has: 3 });
            if replace { b.constant(1, Const::Num(0.0)); }
            b.emit(ir::Op::GetIndex { dst: 4, on: 0, key: 1 });
            b.emit(ir::Op::Increment { dst: 4, src: 4, by: 1 });
            b.ret([4]);
            let f = b.finish().unwrap();
            assert_eq!(tagged_read(&f, 1 + usize::from(replace), 1, 4, Rules::DOUBLE_NUMBERS, true), !replace);
        }
    }

    #[test]
    fn packed_reads_preserve_integer_tags_unless_the_rules_require_doubles() {
        let act = Act::Index { on: 0, key: 1, value: 2, store: false };
        for (rules, result) in [(Rules::default(), None), (Rules::DOUBLE_NUMBERS, Some(Kind::Num))] {
            let policy = Policy { rules, guess: Kind::Num, suspends: false, packed: true, expects: false, converts: None, texts: false };
            let mut regs = Regs::from([(1, Kind::Num), (2, Kind::Num)]);
            assert!(policy.apply(&act, &mut regs, &BTreeSet::new(), &mut false, &|_| false).is_some());
            assert_eq!(regs.get(&2).copied(), result);
            regs.insert(1, Kind::Object);
            assert!(policy.native(&act, &regs).is_none());
        }
    }

    #[test]
    fn packed_gathers_borrow_a_previous_word_without_retyping_it() {
        let p = Policy { rules: Rules::default(), guess: Kind::Num, suspends: false, packed: true, expects: false, converts: None, texts: false };
        let mut regs = Regs::from([(1, Kind::Num)]);
        let read = Act::Index { on: 0, key: 1, value: 2, store: false };
        let gather = Act::Index { on: 3, key: 2, value: 4, store: false };
        let scatter = Act::Index { on: 3, key: 2, value: 1, store: true };
        for act in [read, gather, scatter] {
            let needs = p.apply(&act, &mut regs, &BTreeSet::new(), &mut false, &|_| false).unwrap();
            assert!(needs.is_empty());
            assert_eq!(regs, Regs::from([(1, Kind::Num)]));
            assert!(risky(&act));
        }
        let unknown_value = Act::Index { on: 3, key: 2, value: 4, store: true };
        assert!(p.native(&unknown_value, &regs).is_none());
        let alias = Act::Index { on: 3, key: 3, value: 4, store: false };
        assert!(p.native(&alias, &regs).is_none());
    }

    #[test]
    fn packed_indices_accept_all_numeric_widths_and_leave_coercion_to_the_runtime() {
        let act = Act::Index { on: 0, key: 1, value: 2, store: true };
        for base in [crate::aot_abi::FROM_END, crate::aot_abi::ONE_BASED, crate::aot_abi::ZERO_BASED] {
            let rules = Rules::new(base, crate::aot_abi::BYTES, abi::NumberFormat::Plain);
            let policy = Policy { rules, guess: Kind::Int, suspends: false, packed: true, expects: false, converts: None, texts: false };
            for kind in [Kind::Num, Kind::Int, Kind::Int32] {
                let mut regs = Regs::from([(1, kind), (2, kind)]);
                assert!(policy.native(&act, &regs).is_some());
                let words = Policy { packed: false, guess: kind, ..policy };
                assert!(words.native(&act, &regs).is_some());
                assert_eq!(words.element_kind(), Some(kind));
                regs.insert(2, Kind::Bool);
                assert!(policy.native(&act, &regs).is_none());
            }
        }
    }

    #[test]
    fn bitwise_policy_retains_input_tags_and_tracks_the_aliased_result() {
        let policy = Policy { rules: Rules::COERCES_TO_NUMBER, guess: Kind::Int, suspends: false, packed: false, expects: false, converts: None, texts: false };
        let apply = |act: &Act, regs: &mut Regs| policy.apply(act, regs, &BTreeSet::new(), &mut false, &|_| false).unwrap();
        let binary = Act::Arith(ir::Arith::UShr, 0, 0, Rhs::Reg(1));
        let mut regs = Regs::from([(0, Kind::Int32), (1, Kind::Int)]);
        assert!(apply(&binary, &mut regs).is_empty());
        assert_eq!(regs, Regs::from([(0, Kind::Num), (1, Kind::Int)]));
        assert!(apply(&Act::Invert(1, 1), &mut regs).is_empty());
        assert_eq!(regs[&1], Kind::Num);
        for act in [binary, Act::Invert(0, 1)] {
            let mut regs = Regs::new();
            let needs = apply(&act, &mut regs);
            assert!(needs.iter().any(|n| n.reg == 1 && n.widen && n.kind == Kind::Num));
            assert_eq!(regs, Regs::from([(0, Kind::Num)]));
        }
    }

    #[test]
    fn library_functions_of_numbers_stay_in_registers() {
        use Intrinsic as I;
        let policy = Policy { rules: Rules::DOUBLE_NUMBERS, guess: Kind::Num, suspends: false, packed: false, expects: false, converts: None, texts: false };
        let apply = |act: &Act, regs: &mut Regs, committed: &mut bool| policy.apply(act, regs, &BTreeSet::new(), committed, &|_| false);
        // Nested, with one operand that is only expected to be a number.
        let mut regs = Regs::from([(1, Kind::Num)]);
        let needs = apply(&Act::Library { dst: 3, id: I::Min, args: vec![1, 2, 1, 2] }, &mut regs, &mut false).unwrap();
        assert_eq!((needs.len(), needs[0].reg, needs[0].kind), (1, 2, Kind::Num));
        assert_eq!(regs, Regs::from([(1, Kind::Num), (2, Kind::Num), (3, Kind::Num)]));
        let max = Act::Library { dst: 3, id: I::Max, args: vec![3, 1] };
        assert!(apply(&max, &mut regs, &mut true).unwrap().is_empty());
        // Whether something is a number is no reason to expect one, and a text needs the service.
        assert!(policy.native(&Act::Library { dst: 3, id: I::IsFinite, args: vec![9] }, &regs).is_none());
        regs.insert(1, Kind::Object);
        assert!(policy.native(&max, &regs).is_none());
        assert!(apply(&max, &mut regs, &mut false).is_none());
        assert!(!regs.contains_key(&3));
    }

    #[test]
    fn unknown_increment_guards_width_and_reuses_the_unboxed_result() {
        for kind in [Kind::Num, Kind::Int, Kind::Int32] {
            let policy = Policy { rules: Rules::default(), guess: kind, suspends: false, packed: false, expects: false, converts: None, texts: false };
            let mut regs = Regs::new();
            let act = Act::Step(0, 0, -3);
            let needs = policy.apply(&act, &mut regs, &BTreeSet::new(), &mut false, &|_| false).unwrap();
            assert_eq!(needs.len(), 1);
            assert_eq!(needs[0].kind, kind);
            assert!(!needs[0].widen);
            assert_eq!(regs[&0], kind);
            assert!(policy.native(&act, &regs).unwrap().is_empty());
            regs.insert(0, Kind::Object);
            assert!(policy.native(&act, &regs).is_none());
        }
    }
}

/// The typed body while it is lowered.
pub(super) struct Overlay {
    vars: Vars,
    /// What is known at the current point.
    regs: Regs,
    /// Edges whose values have not moved to where their target expects them.
    edges: Vec<(Block, Node, Regs, Whole, loans::Loans, paths::Facts, bool)>,
    /// What is known of fields at the current point, and the elements among them for what moves those.
    facts: paths::Facts,
    elements: [Vec<u32>; 2],
    /// The registers that are loans at the current point, and whether they need owners before anything is released.
    pub lent: loans::Loans,
    late: bool,
    /// The instructions whose result becomes a loan.
    pub lending: BTreeSet<usize>,
    /// The registers whose integer variable is right at the current point.
    whole: Whole,
    /// The span that the current instruction uses.
    span: Option<usize>,
    /// The kinds that its elements are expected to be of, see `spans.rs`.
    kinds: u32,
    /// Formats checked once at entry to the current span.
    admitted: u32,
    /// Where the current instruction keeps what it found, and what all of them keep.
    kept: Option<fields::Kept>,
    accessors: Rc<fields::Accessors>,
    /// What is lowered runs in place of the instructions there.
    window: bool,
}

impl Overlay {
    pub fn kept(&self) -> Option<Kept> { self.kept }

    pub fn edge(&mut self, b: &mut FunctionBuilder<'_>, to: Node) -> Block {
        self.edge_after(b, to, None)
    }

    /// A projected read committed its final value to a register that
    /// might have been promoted before the first read.
    pub(super) fn edge_after(&mut self, b: &mut FunctionBuilder<'_>, to: Node, written: Option<u32>) -> Block {
        let block = b.create_block();
        let (mut regs, mut whole) = (self.regs.clone(), self.whole.clone());
        if let Some(r) = written { regs.remove(&r); }
        whole.retain(|r| regs.contains_key(r));
        self.edges.push((block, to, regs, whole, self.lent.clone(), self.facts.clone(), self.window));
        block
    }
}

/// Borrowed arguments and field guards observe the complete word. A
/// scalar can instead come from SSA only if its tag matches exactly.
/// Check every occurrence because the same input can serve both roles.
pub(super) fn needs_word(r: u32, k: Kind, args: &[(u32, Kind)], inputs: &[Input]) -> bool {
    args.iter().any(|&(reg, kind)| r == reg && (k != kind || k.tag().is_none()))
        || inputs.iter().any(|i| matches!(i, Input::Field { on, .. } if *on == r))
}

/// Only untouched registers keep their old machine values across a
/// projected call. A skipped destination, even if it shares a slot with
/// an operand, must be fetched from the new frame value on the exit edge.
fn survivors(f: &ir::Function, entering: &Regs, start: usize, next: usize) -> Regs {
    let mut regs = entering.clone();
    for inst in &f.code[start..next] {
        inst.op.visit(&mut |r, written| if written { regs.remove(&(r as u32)); });
    }
    regs
}

impl<'f> Lower<'_, 'f, '_> {
    fn overlay(&mut self) -> Result<&mut Overlay, String> { self.overlay.as_mut().ok_or_else(|| "no typed body".into()) }

    fn numbers(&mut self, bail: Block) -> Result<Numbers<'_, 'f>, String> {
        let o = self.overlay.as_mut().ok_or("no typed body")?;
        Ok(Numbers { b: &mut self.b, vars: &mut o.vars, whole: Some(Cow::Borrowed(&o.whole)), bail, rules: self.rules })
    }

    /// The caller takes slot zero. A loan or scalar need never visit
    /// its own slot. Hold the loan before dropping its possible backing.
    fn return_in_registers(&mut self, src: u32, regs: &Regs, bail: Block) -> Result<bool, String> {
        let ir::Op::Return { values } = &self.f.code[self.pc].op else { return Ok(false) };
        if values.open || values.regs[..] != [src as usize] { return Ok(false); }
        if let Some((head, bits)) = self.loan(src) {
            let tag = self.b.convert(ConvOp::Wrap, Type::I32, head);
            self.retain(tag, bits);
            self.replace(0)?;
            self.put_word(0, head, bits);
        } else if let Some(&k) = regs.get(&src).filter(|k| k.ty().is_some() && k.tag().is_some()) {
            let v = self.numbers(bail)?.get(src, k.ty().unwrap());
            self.replace(0)?;
            self.write_back(&[(0, k, v)])?;
        } else { return Ok(false); }
        self.finish_one();
        Ok(true)
    }

    /// Store a promoted scalar in an empty word, in a frame or in an object.
    pub(super) fn put_promoted(&mut self, base: Value, offset: i32, kind: Kind, v: Value) -> Result<u32, String> {
        let tag = kind.tag().ok_or("a value without a tag")?;
        let word = self.int(tag);
        self.put_tag(base, offset, word);
        let (width, bits) = Self::promoted_bits(&mut self.b, kind, v);
        self.b.store(width, base, bits, offset + abi::BITS_OFFSET as i32);
        Ok(tag)
    }

    /// The second half of the word of a promoted scalar, and how it is stored.
    fn promoted_bits(b: &mut FunctionBuilder<'_>, kind: Kind, v: Value) -> (MemKind, Value) {
        match kind {
            Kind::Num => (MemKind::F64, v),
            Kind::Int | Kind::Big => (MemKind::I64, v),
            _ => (MemKind::I64, b.convert(ConvOp::Sext, Type::I64, v)),
        }
    }

    /// Write numbers back to the activation.
    pub(super) fn write_back(&mut self, values: &[(u32, Kind, Value)]) -> Result<(), String> {
        for &(r, kind, v) in values {
            let tag = self.put_promoted(self.base, (r * abi::WORD_BYTES) as i32, kind, v)?;
            self.known.insert(r, tag);
        }
        Ok(())
    }

    /// Read a unit of what is expected to be a text, or join texts, where that takes no runtime, and go on behind the
    /// instruction. All else is as it was then, so that loans stay loans. Where it does, nothing has happened, and the
    /// current block is there.
    fn quick(&mut self, t: &Typed, act: &Act, (before, after): (&Regs, &Regs), accessors: &fields::Accessors) -> Result<(), String> {
        if self.cold() { return Ok(()); }
        let lent = self.overlay()?.lent.clone();
        let (dst, slow) = if let Some(&(on, key)) = t.units.get(&self.pc).filter(|(_, key)| before.get(key).copied().is_some_and(numeric)) {
            let dst = uses(act, before, false).and_then(|u| u.writes.first().copied()).ok_or("an element read without a result")?;
            let kind = if self.overlay()?.whole.contains(&key) { Kind::Int } else { before[&key] };
            let slow = self.b.create_block();
            let index = self.numbers(slow)?.get(key, kind.ty().ok_or("an index without a type")?);
            let index = packed::index_word(&mut self.b, (index, kind), slow);
            self.read_unit(dst, on, index, slow)?;
            (dst, slow)
        } else if let Some(joined) = self.quick_join(before)? { joined } else { return Ok(()) };
        accessors.follow(&mut self.b, t, self.pc, loans::Plan::Keep, act, before);
        let to = (self.out, self.pc + 1);
        let o = self.overlay.as_mut().ok_or("no typed body")?;
        let regs = std::mem::replace(&mut o.regs, after.clone());
        o.lent.remove(&dst);
        o.window = true;
        let next = o.edge_after(&mut self.b, to, Some(dst));
        (o.regs, o.lent, o.window) = (regs, lent, false);
        self.b.jump(next, &[]);
        self.b.switch_to_block(slow);
        self.b.mark_cold();
        self.known.clear();
        Ok(())
    }

    /// Join texts and numbers, wherever those are. The register with the result, and where control goes with nothing
    /// changed for what takes the runtime.
    fn quick_join(&mut self, before: &Regs) -> Result<Option<(u32, Block)>, String> {
        let f = self.f;
        let (dst, parts, last, numbers) = match &f.code[self.pc].op {
            ir::Op::Concat { dst, parts } => (*dst as u32, parts.iter().map(|&r| r as u32).collect(), None, true),
            ir::Op::Binary { dst, op: ir::Arith::Add, lhs, rhs, .. } => {
                let (right, last) = match rhs { ir::Operand::Reg(r) => (Some(*r as u32), None), ir::Operand::Const(k) => (None, whole::constant(k)) };
                let Some(numbers) = self.adds_texts(*lhs as u32, right).filter(|_| right.is_some() || last.is_some()) else { return Ok(None) };
                (*dst as u32, [*lhs as u32].into_iter().chain(right).collect::<Vec<_>>(), last, numbers)
            }
            _ => return Ok(None),
        };
        let fits = |r: &u32| before.get(r).is_none_or(|k| k.ty().is_none() || matches!(k, Kind::Num | Kind::Int | Kind::Int32));
        if !(2..=super::joined::MOST).contains(&(parts.len() + usize::from(last.is_some()))) || !parts.iter().all(fits) { return Ok(None); }
        let (mut words, slow) = (Vec::with_capacity(parts.len() + 1), self.b.create_block());
        for &r in &parts {
            let whole = self.overlay()?.whole.contains(&r);
            let kind = if whole { Some(Kind::Int) } else { before.get(&r).copied() };
            words.push(match kind.and_then(|k| Some((k, k.ty()?))) {
                None => self.whole_word(r),
                Some((kind, ty)) => {
                    let v = self.numbers(slow)?.get(r, ty);
                    if ty == Type::I64 { self.whole_number(v) } else {
                        let tag = kind.tag().ok_or("a number without a tag")?;
                        [self.b.iconst(Type::I64, i64::from(tag)), self.b.convert(ConvOp::Bitcast, Type::I64, v)]
                    }
                }
            });
        }
        if let Some(last) = last {
            let last = self.b.iconst(Type::I64, last);
            words.push(self.whole_number(last));
        }
        let first = parts[0];
        self.join(dst, Some(first).filter(|r| before.get(r).is_none_or(|k| k.ty().is_none())), &words, numbers, slow)?;
        Ok(Some((dst, slow)))
    }

    fn held(&mut self, regs: &Regs, keep: impl Fn(u32) -> bool) -> Result<Vec<(u32, Kind, Value)>, String> {
        let bail = self.b.current_block().ok_or("no current block")?;
        let mut n = self.numbers(bail)?;
        Ok(regs.iter().filter(|(r, _)| keep(**r)).filter_map(|(&r, &k)| Some((r, k, n.get(r, k.ty()?)))).collect())
    }

    /// What is in registers now, to be stored later: [`Self::doubles`] makes the doubles of integers there.
    fn noted(&mut self, regs: &Regs) -> Result<Vec<(u32, Kind, Value, bool)>, String> {
        let bail = self.b.current_block().ok_or("no current block")?;
        let whole = self.overlay()?.whole.clone();
        let mut n = self.numbers(bail)?;
        Ok(regs.iter().filter_map(|(&r, &k)| {
            let whole = whole.contains(&r);
            Some((r, k, n.get(r, if whole { Type::I64 } else { k.ty()? }), whole))
        }).collect())
    }

    fn doubles(&mut self, noted: &[(u32, Kind, Value, bool)]) -> Vec<(u32, Kind, Value)> {
        noted.iter().map(|&(r, k, v, whole)| (r, k, if whole { self.b.convert(ConvOp::FromSint, Type::F64, v) } else { v })).collect()
    }

    /// Read a number from the activation, or continue at `bail` when it is something else.
    fn fetch(&mut self, need: Need, bail: Block, exact: bool) -> Result<Value, String> {
        let Need { reg, kind, widen } = need;
        if widen {
            let (tag, bits) = (self.tag(reg), self.bits(MemKind::I64, reg));
            return Ok(widen_number(&mut self.b, tag, bits, exact, bail));
        }
        let tag = kind.tag().ok_or("a value without a tag")?;
        let fits = self.has_tag(reg, tag);
        self.numbers(bail)?.branch(fits, false, bail);
        Ok(self.number(reg, kind))
    }

    /// The number of this kind that the activation holds.
    fn number(&mut self, reg: u32, kind: Kind) -> Value {
        match kind {
            Kind::Num => self.bits(MemKind::F64, reg),
            Kind::Int | Kind::Big => self.bits(MemKind::I64, reg),
            _ => { let v = self.bits(MemKind::I64, reg); self.b.convert(ConvOp::Wrap, Type::I32, v) }
        }
    }

    /// Lower the typed body and return its entry.
    pub(super) fn typed_body(&mut self, t: Typed, labels: &BTreeSet<Node>) -> Result<Block, String> {
        let mut skipped = BTreeSet::new();
        let values_before = ir::splice::Straight::of(self.f);
        let accessors = Rc::new(fields::Accessors::new(self, &t));
        let blocks: BTreeMap<Node, Block> = t.states.keys().map(|&node| (node, self.b.create_block())).collect();
        self.overlay = Some(Overlay { vars: Vars::new(), regs: Regs::new(), edges: vec![], facts: Default::default(), elements: Default::default(), whole: Default::default(), lent: Default::default(), late: false, lending: t.lending(), span: None, kinds: ANY_KIND, admitted: ANY_KIND, kept: None, accessors: accessors.clone(), window: false });
        for (&(state, pc), entering) in &t.states {
            let (out, handlers) = &t.nodes[&(state, pc)];
            let resumes = self.resumes.len();
            (self.state, self.out) = (state, *out);
            self.b.switch_to_block(blocks[&(state, pc)]);
            if pc == 0 { accessors.begin(&mut self.b); } else if t.busy.contains(&pc) { accessors.clear(&mut self.b); }
            self.known.clear();
            if labels.contains(&(state, pc)) { self.spellings = self.missed.get(&pc).cloned().unwrap_or_default(); }
            self.pc = pc;
            self.rules = self.build.ir.rules_at(self.f, pc);
            let policy = t.policy_at(pc);
            let place = self.f.code[pc].at;
            self.b.set_source(place.line, place.column);
            let bail = self.b.create_block();
            self.overlay()?.whole = t.whole.get(&(state, pc)).cloned().unwrap_or_default();
            let start = self.noted(entering)?;
            self.overlay()?.lent = t.loans.get(&(state, pc)).cloned().unwrap_or_default();
            self.overlay()?.span = t.spans.used(pc);
            self.overlay()?.kinds = t.spans.kinds_at(pc);
            self.overlay()?.admitted = t.spans.admitted_at(pc);
            self.overlay()?.facts.clear();
            if t.busy.contains(&pc) { self.give_owners(|r| t.live[&pc].contains(&r))?; }
            let growing = self.growing(&t, pc);
            let (mut bail, mut bails) = (bail, vec![]);
            let mut row = t.held.get(&(state, pc)).cloned().unwrap_or_default();
            // A literal or a run of argument copies may be cheaper as
            // one scalar call. Promoted operands are stale in memory at
            // this point. Forward matching machine values. Handlers and
            // resumable calls still require a fully materialized frame.
            if !self.cold() {
                enum Window<'a> {
                    Initialization(ir::classes::initialization::Initialization),
                    Scan(super::streams::Projection),
                    Primitive(super::twin::NumericCall),
                    Scalar(&'a super::twin::Site),
                }
                let sites = self.sites;
                let windows = [
                    self.initializations.get(&pc).cloned().map(Window::Initialization),
                    self.scans.get(&pc).cloned().map(Window::Scan),
                    self.numeric.get(&pc).cloned().map(Window::Primitive),
                    sites.get(&(self.unit, pc)).map(Window::Scalar),
                ];
                for window in windows.into_iter().flatten() {
                    let next = match &window {
                        Window::Initialization(p) => Some(p.next),
                        Window::Scan(p) => Some(p.call + 1),
                        Window::Primitive(p) => Some(p.pack.next),
                        Window::Scalar(site) => site.continuation(),
                    };
                    let Some(to) = next.filter(|&to| to > pc && t.states.contains_key(&(*out, to))) else { continue };
                    let mut promoted = self.doubles(&start);
                    if !handlers.is_empty() || t.policy.suspends || matches!(&window, Window::Scan(_)) {
                        self.write_back(&promoted)?;
                        promoted.clear();
                    }
                    // A guarded initializer can jump over the general call. Its
                    // argument copies on the other arm did not overwrite anything.
                    self.overlay()?.regs = if let Window::Initialization(p) = &window {
                        let mut regs = entering.clone();
                        regs.retain(|&r, _| !p.writes(r as usize));
                        regs
                    } else { survivors(self.f, entering, pc, to) };
                    self.overlay()?.window = true;
                    match window {
                        Window::Initialization(plan) => self.initialize_fields(&plan, &promoted)?,
                        Window::Scan(plan) => self.projected_scan(&plan)?,
                        Window::Primitive(plan) => self.numeric_call(&plan, &promoted)?,
                        Window::Scalar(site) => self.projected_call(site, &promoted)?,
                    }
                    self.overlay()?.window = false;
                    self.overlay()?.regs = entering.clone();
                }
            }
            let (mut regs, mut committed, mut live) = (entering.clone(), false, true);
            let mut unexpected = None;
            let mut shaped = if t.busy.contains(&pc) { Default::default() } else { t.shapes.get(&(state, pc)).cloned().unwrap_or_default() };
            let mut facts = if t.busy.contains(&pc) { Default::default() } else { t.facts.get(&(state, pc)).cloned().unwrap_or_default() };
            for act in &t.acts[&pc] {
                if let Act::Return(Some(src)) = act {
                    if t.acts[&pc].len() == 1 && self.return_in_registers(*src, &regs, bail)? {
                        live = false;
                        break;
                    }
                }
                let before = regs.clone();
                let needs = policy.apply(act, &mut regs, &t.live[&pc], &mut committed, &|r| t.clean.at(pc, r as usize));
                self.overlay()?.late = false;
                let (mut straight, mut had, mut reading, mut saved) = (false, fields::Had::Nothing, None, fields::Saved::default());
                self.one_way = None;
                if needs.is_none() && t.acts[&pc].len() == 1 { self.quick(&t, act, (&before, &regs), &accessors)?; }
                if t.lends {
                    let mut lent = self.overlay()?.lent.clone();
                    let plan = t.plan((state, pc), act, &before, needs.is_some(), &row, &lent);
                    t.follow(pc, plan, act, &before, &regs, needs.is_some(), &mut row, &mut lent);
                    had = t.had(pc, &shaped);
                    reading = t.reading(self.f, pc, &before, &facts);
                    t.follow_paths(self.f, plan, act, pc, &before, needs.is_some(), reading, &mut facts);
                    self.overlay()?.elements = if t.moves_elements(act, pc) { t.elements_in(&facts) } else { Default::default() };
                    self.overlay()?.facts = facts.clone();
                    t.follow_shapes(plan, act, pc, &before, needs.is_some(), reading, &mut shaped);
                    let (checked, field) = accessors.follow(&mut self.b, &t, pc, plan, act, &before);
                    saved = field;
                    self.overlay()?.kept = saved.kept;
                    if let Some(var) = checked {
                        let ir::Op::HasAccessor { dst, on, name, setter, function } = &self.f.code[pc].op else { unreachable!() };
                        let dst = *dst as u32;
                        let hit = self.b.use_var(var);
                        let answer = self.accessor_test(*on as u32, name, *setter, *function as u32, Some(hit))?;
                        self.b.def_var(var, answer);
                        self.numbers(bail)?.set(dst, answer, Type::I32);
                        let o = self.overlay()?;
                        o.regs = regs.clone();
                        o.whole.remove(&dst);
                        o.lent.remove(&dst);
                        skipped.insert(dst);
                        continue;
                    }
                    match plan {
                        loans::Plan::End if !self.overlay()?.lent.is_empty() => {
                            // From here on the general body finds them in the activation.
                            bails.push((bail, self.overlay()?.lent.clone()));
                            let passed = if matches!(act, Act::Call { .. }) && t.acts[&pc].len() == 1 {
                                self.pass_loans(|r| handlers.iter().any(|pad| t.live[pad].contains(&r)))?
                            } else if let Some(literal) = t.literals.get(&pc) {
                                self.pass_words(literal)
                            } else { BTreeSet::new() };
                            self.give_owners(|r| t.live[&pc].contains(&r) && !passed.contains(&r))?;
                            bail = self.b.create_block();
                        }
                        loans::Plan::Late | loans::Plan::LendLate(_) => self.overlay()?.late = true,
                        loans::Plan::Share(to, from) => {
                            let word = self.loan(from).unwrap_or_else(|| (self.head(from), self.bits(MemKind::I64, from)));
                            self.lend(to, word)?;
                            if t.moves.contains(&pc) { self.overlay()?.lent.remove(&from); }
                            skipped.insert(to);
                            self.overlay()?.regs = regs.clone();
                            self.overlay()?.whole.remove(&to);
                            continue;
                        }
                        loans::Plan::Keep if needs.is_none() && t.lengths.contains(&pc) => self.one_way = Some(bail),
                        _ => {}
                    }
                    straight = plan != loans::Plan::End && needs.is_none() && t.reads_straight(pc, &before);
                    // What was in a register that gets another value is no loan any more.
                    if let Some(u) = uses(act, &before, false) {
                        let o = self.overlay()?;
                        for r in u.writes { if !u.reads.contains(&r) { o.lent.remove(&r); } }
                    }
                }
                if straight {
                    self.overlay()?.regs = regs.clone();
                    self.straight(&t, act, &before, (had, reading, saved), bail, &mut skipped)?;
                    continue;
                }
                let Some(needs) = needs else {
                    let used = uses(act, &before, t.policy.suspends);
                    let leaves = t.leaves((state, pc), &before) && t.acts[&pc].len() == 1;
                    let numbers = policy.expects && policy.guess == Kind::Num && self.rules.has(Rules::DOUBLE_NUMBERS) && !self.cold();
                    if let (true, Some(&(on, key))) = (leaves, t.elements.get(&pc).filter(|(_, key)| before.get(key).copied().is_some_and(numeric))) {
                        let dst = used.as_ref().and_then(|u| u.writes.first().copied()).ok_or("an element read without a result")?;
                        let whole = self.overlay()?.whole.contains(&key);
                        let kind = if whole { Kind::Int } else { before[&key] };
                        let index = self.numbers(bail)?.get(key, kind.ty().ok_or("an index without a type")?);
                        self.overlay()?.regs = regs.clone();
                        self.overlay()?.whole.remove(&dst);
                        if numbers {
                            let index = packed::index_word(&mut self.b, (index, kind), bail);
                            let index = self.element_position(index, self.rules.index(), bail);
                            let (v, _) = self.element_word(on, index, true, false, bail)?;
                            if t.vacant((state, pc), dst) { if !self.known_plain(dst) { skipped.insert(dst); } }
                            else if !self.known_plain(dst) { self.vacate(dst)?; }
                            self.numbers(bail)?.set(dst, v, Type::F64);
                            continue;
                        }
                        if !policy.expects && self.straight_element(dst, on, (index, kind), bail)? { continue; }
                    }
                    if let (true, Some(u)) = (leaves && policy.expects, used.as_ref()) {
                        let dst = u.writes[0];
                        if let Some(v) = self.straight_field(dst, policy.guess, t.vacant((state, pc), dst), bail)? {
                            if t.vacant((state, pc), dst) && !self.known_plain(dst) { skipped.insert(dst); }
                            self.numbers(bail)?.set(dst, v, Type::F64);
                            self.overlay()?.whole.remove(&dst);
                            self.overlay()?.regs = regs.clone();
                            continue;
                        }
                    }
                    // Clearing non-owning slots cannot throw. The handler
                    // needs no spill, and a dead temporary needs no store.
                    if let Some(u) = used.as_ref().filter(|_| matches!(act, Act::Set(_, Const::Nil) | Act::Clear { .. })) {
                        let plain = |r: &u32| self.never_held(*r) || before.get(r).is_some_and(|k| k.ty().is_some());
                        if u.writes.iter().all(|r| plain(r) || t.vacant((state, pc), *r)) {
                            skipped.extend(u.writes.iter().copied().filter(|r| !plain(r)));
                            let f = self.f;
                            self.spell(&f.code[pc].op);
                            self.clear_plain(u.writes.iter().copied());
                            self.overlay()?.regs = regs.clone();
                            continue;
                        }
                    }
                    let passed = if let ir::Op::GuardInstance { values, .. } = &self.f.code[pc].op {
                        // It asks for no more than the tags of these.
                        let numbers: BTreeSet<u32> = values.iter().map(|&r| r as u32).filter(|r| before.get(r).is_some_and(|k| k.ty().is_some())).collect();
                        for &r in &numbers { if let Some(tag) = before[&r].tag() { self.known.insert(r, tag); } }
                        numbers
                    } else if matches!(act, Act::Call { .. } | Act::Attempt { .. }) && t.acts[&pc].len() == 1 && used.is_some() {
                        self.pass_numbers(&before)?
                    } else if let Some(literal) = t.literals.get(&pc) {
                        self.pass_literal(literal, &before)?
                    } else { BTreeSet::new() };
                    let values = self.held(&before, |r| {
                        // A handler continues in the general body.
                        used.as_ref().is_none_or(|u| u.reads.contains(&r) && !passed.contains(&r)) || handlers.iter().any(|pad| t.live[pad].contains(&r))
                    })?;
                    self.write_back(&values)?;
                    // NIL has no SSA bits to spill, yet its tag is known
                    // on every incoming edge. Expose that proof to the
                    // same comparison lowering used in the ordinary body.
                    if matches!(act, Act::Cmp(..) | Act::IfCmp { .. }) {
                        if let Some(u) = &used {
                            for &r in &u.reads {
                                if before.get(&r) == Some(&Kind::Nil) { self.known.insert(r, abi::NIL); }
                            }
                        }
                    }
                    if let ir::Op::Compare { lhs, rhs, .. } | ir::Op::BranchCompare { lhs, rhs, .. } = self.f.code[pc].op {
                        for r in [lhs, rhs] {
                            let Some((at, _)) = values_before.origin(self.f, pc, r) else { continue };
                            let ir::Op::Const { value, .. } = &self.f.code[at].op else { continue };
                            let tag = match value {
                                Const::Hole => abi::HOLE,
                                Const::Null => abi::NULL,
                                Const::Nil => abi::NIL,
                                Const::Text(s) if s.len() > abi::SHORT_BYTES => abi::TEXT,
                                Const::Text(_) if super::super::image::inline_text(&self.build.sets, value, 0).is_some() => abi::SHORT,
                                _ => continue,
                            };
                            self.known.insert(r as u32, tag);
                        }
                    }
                    self.overlay()?.regs = regs.clone();
                    match &used {
                        None => self.overlay()?.whole.clear(),
                        Some(u) => for r in &u.writes { self.overlay()?.whole.remove(r); },
                    }
                    let wanted = used.as_ref().filter(|u| policy.expects && u.result.is_none() && u.writes.len() == 1)
                        .and_then(|u| Some((u.writes[0], policy.guess, policy.guess.ty()?)));
                    let tested = match (&self.f.code[pc].op, act, t.acts[&pc].len()) {
                        (ir::Op::Compare { op, lhs, rhs, .. }, &Act::Cmp(_, dst, ..), 1) => Some((dst, self.compare(*op, *lhs as u32, *rhs as u32)?)),
                        (_, Act::Effect { .. }, 1) => self.tested()?,
                        _ => None,
                    };
                    if let Some((dst, v)) = tested {
                        if t.vacant((state, pc), dst) { if !self.known_plain(dst) { skipped.insert(dst); } }
                        else if !self.known_plain(dst) { self.vacate(dst)?; }
                        self.known.remove(&dst);
                        self.numbers(bail)?.set(dst, v, Type::I32);
                        continue;
                    }
                    let Some((dst, kind, ty)) = wanted else {
                        live = self.spanned_append(&t, (state, pc))? || self.op()?;
                        if !self.passing.is_empty() { return Err("a call left the values it was given".into()); }
                        if !live { break; }
                        if let Some((dst, v)) = self.answered.take() {
                            if t.vacant((state, pc), dst) { if !self.known_plain(dst) { skipped.insert(dst); } }
                            else if !self.known_plain(dst) { self.vacate(dst)?; }
                            self.known.remove(&dst);
                            self.numbers(bail)?.set(dst, v, Type::I32);
                            continue;
                        }
                        if let Some(Uses { writes, result: Some(kind), .. }) = used {
                            if let Some(ty) = kind.ty() {
                                for r in writes {
                                    let v = self.number(r, kind);
                                    self.numbers(bail)?.set(r, v, ty);
                                }
                            }
                        }
                        continue;
                    };
                    let join = self.b.create_block();
                    let counts = t.counts.contains(&pc);
                    self.b.append_block_param(join, if counts { Type::I64 } else { ty });
                    // The slot of a loan gets an owner before the instruction runs.
                    let lent = t.loans.get(&(state, pc)).is_some_and(|lent| lent.contains(&dst));
                    let vacant = t.vacant((state, pc), dst) && !lent && t.acts[&pc].len() == 1;
                    if vacant && !self.known_plain(dst) { skipped.insert(dst); }
                    let wanted = super::Wanted { dst, kind, join, counts, vacant };
                    // Ways past the next instruction find the result in the activation.
                    self.overlay()?.regs.remove(&dst);
                    let spanned = self.overlay()?.span.filter(|_| counts && !matches!(act, Act::Attempt { .. }));
                    let exact = if let Some(n) = spanned {
                        let exact = self.b.create_block();
                        self.b.append_block_param(exact, Type::I64);
                        self.wanted = Some(super::Wanted { join: exact, ..wanted });
                        self.spanned_length(n, dst)?;
                        Some((n, exact))
                    } else { None };
                    self.wanted = Some(wanted);
                    live = self.op()?;
                    self.wanted = None;
                    let asked = self.one_way.take().is_none();
                    if !self.passing.is_empty() { return Err("a call left the values it was given".into()); }
                    if !live { break; }
                    // What answered can have run anything.
                    if counts && asked && !matches!(act, Act::Attempt { .. }) { self.find_again(&t, (state, pc))?; }
                    let other = self.b.create_block();
                    unexpected = Some((other, regs.clone(), dst, self.overlay()?.whole.clone()));
                    // What is known about the register is from before the instruction.
                    let found = self.b.load(MemKind::I32, self.base, (dst * abi::WORD_BYTES + abi::TAG_OFFSET) as i32);
                    let tag = self.int(kind.tag().ok_or("a value without a tag")?);
                    let fits = self.b.icmp(IntCC::Eq, found, tag);
                    self.b.guard(fits, other);
                    let mut v = self.number(dst, kind);
                    if counts { v = self.whole_of(v, counted(self.f, pc), other); }
                    self.b.jump(join, &[v]);
                    self.b.switch_to_block(join);
                    self.known.clear();
                    let mut v = self.b.block_params(join)[0];
                    if let Some((n, exact)) = exact {
                        self.b.mark_cold();
                        self.measured(n, dst, v)?;
                        self.b.jump(exact, &[v]);
                        self.b.switch_to_block(exact);
                        v = self.b.block_params(exact)[0];
                    }
                    if counts {
                        self.numbers(bail)?.set(dst, v, Type::I64);
                        let range = counted(self.f, pc);
                        self.overlay()?.whole.insert(dst, range);
                        v = self.b.convert(ConvOp::FromSint, Type::F64, v);
                    }
                    self.numbers(bail)?.set(dst, v, ty);
                    self.overlay()?.regs = regs.clone();
                    continue;
                };
                self.overlay()?.regs = regs.clone();
                live = self.native(act, &before, &needs, &regs, bail, &t, &mut skipped)?;
                if !live { break; }
            }
            if live {
                if t.tries.get(&pc) == Some(&true) { self.forget_elements(false)?; }
                if let Some(on) = growing { self.grown(&t, on, (state, pc))?; }
                let to = self.reach(*out, pc + 1)?;
                self.b.jump(to, &[]);
            }
            // Something else than the number expected: it is in the activation, and the general body goes on.
            if let Some((other, mut regs, dst, whole)) = unexpected {
                self.overlay()?.whole = whole;
                self.b.switch_to_block(other);
                self.b.mark_cold();
                self.known.clear();
                regs.remove(&dst);
                let live = &t.live[&(pc + 1)];
                let values = self.held(&regs, |r| live.contains(&r))?;
                self.write_back(&values)?;
                self.give_owners(|r| r != dst && live.contains(&r))?;
                if let Some(released) = t.clean.entering(pc, pc + 1) {
                    let released: Vec<u32> = released.iter().map(|&r| r as u32).collect();
                    self.release_entering(&released)?;
                }
                let to = self.general((*out, pc + 1))?;
                self.b.jump(to, &[]);
            }
            let entered = if t.busy.contains(&pc) { Default::default() } else { t.loans.get(&(state, pc)).cloned().unwrap_or_default() };
            bails.push((bail, if bails.is_empty() { entered } else { Default::default() }));
            for (bail, lent) in bails {
                self.b.switch_to_block(bail);
                if t.falls_back.contains(&(state, pc)) {
                    self.b.mark_cold();
                    self.known.clear();
                    let start = self.doubles(&start);
                    self.write_back(&start)?;
                    self.overlay()?.lent = lent;
                    self.give_owners(|r| t.live[&pc].contains(&r))?;
                    let to = self.general((state, pc))?;
                    self.b.jump(to, &[]);
                } else {
                    self.b.jump(bail, &[]);
                }
            }
            while let Some((block, to, regs, held_whole, lent, facts, hit)) = self.overlay()?.edges.pop() {
                self.b.switch_to_block(block);
                let unknown: Vec<u32> = t.facts.get(&to).into_iter().flat_map(paths::words).filter(|&id| !paths::words(&facts).any(|known| known == id)).collect();
                self.set_unknown(unknown)?;
                self.overlay()?.facts = facts;
                self.overlay()?.whole.clone_from(&held_whole);
                // Resume dispatch can join a call after the definitions
                // that invalidated its incoming proofs.
                if self.resumes.len() != resumes { accessors.begin(&mut self.b); }
                accessors.pass(&mut self.b, pc, to.1);
                if hit { accessors.forget_positions(&mut self.b, None); }
                else { accessors.compared(&mut self.b, &self.f.code[pc].op, (pc, to.1), &held_whole); }
                self.known.clear();
                if t.declined.contains(&(pc, to.1)) {
                    self.b.mark_cold();
                    self.overlay()?.lent = lent;
                    let live = &t.live[&to.1];
                    let values = self.held(&regs, |r| live.contains(&r))?;
                    self.write_back(&values)?;
                    self.give_owners(|r| live.contains(&r))?;
                    let to = self.general(to)?;
                    self.b.jump(to, &[]);
                    continue;
                }
                let kept = t.loans.get(&to).cloned().unwrap_or_default();
                if !kept.is_subset(&lent) { return Err(format!("no loans {kept:?} of {lent:?} on the way from {pc} to {}", to.1)); }
                self.overlay()?.lent = lent;
                {
                    let live = t.live.get(&to.1).ok_or("a branch leaves the function")?;
                    let all = self.overlay()?.lent.clone();
                    self.overlay()?.lent = all.difference(&kept).copied().collect();
                    self.give_owners(|r| live.contains(&r))?;
                    self.overlay()?.lent = kept;
                }
                if Some(to) == t.end {
                    let values = self.held(&regs, |r| t.live[&to.1].contains(&r))?;
                    self.write_back(&values)?;
                    let ended = *self.ended.get_or_insert_with(|| self.b.create_block());
                    self.b.jump(ended, &[]);
                    continue;
                }
                // Entering a loop that releases registers on the way in. A handler continues in the
                // general body with what it reads.
                if let Some(released) = t.clean.entering(self.pc, to.1) {
                    let released: Vec<u32> = released.iter().map(|&r| r as u32).collect();
                    let handlers = &t.nodes[&to].1;
                    let values = self.held(&regs, |r| handlers.iter().any(|pad| t.live[pad].contains(&r)))?;
                    self.write_back(&values)?;
                    self.release_entering(&released)?;
                    self.forget_words()?;
                }
                let mut refused = None;
                if let Some(dead) = t.leaving.get(&(self.pc, to)) {
                    // A loan could end with the last owner of something else.
                    if !self.overlay()?.lent.is_empty() { refused = Some(self.b.create_block()); }
                    self.release_leaving(dead, refused)?;
                }
                let (expected, live) = (t.states.get(&to).ok_or("a branch leaves the typed body")?, &t.live[&to.1]);
                let missing: Vec<Need> = expected.iter().filter(|(r, k)| k.ty().is_some() && !regs.contains_key(r))
                    .map(|(&reg, &kind)| Need { reg, kind, widen: false }).collect();
                let whole = t.whole.get(&to).cloned().unwrap_or_default();
                let unproven: Vec<u32> = whole.iter().filter(|r| !held_whole.contains(r)).collect();
                if refused.is_none() && !(missing.is_empty() && unproven.is_empty()) { refused = Some(self.b.create_block()); }
                // The predecessor may have overwritten a promoted slot.
                // Its incoming type describes the old value, before that write.
                let predecessor = self.pc;
                self.pc = to.1;
                for need in missing {
                    let v = self.fetch(need, refused.unwrap(), false)?;
                    self.numbers(block)?.set(need.reg, v, need.kind.ty().unwrap());
                }
                self.pc = predecessor;
                for r in unproven {
                    let refused = refused.ok_or("no way out")?;
                    let v = self.numbers(block)?.get(r, Type::F64);
                    let i = self.whole_of(v, whole.get(r).ok_or("no range")?, refused);
                    self.numbers(block)?.set(r, i, Type::I64);
                }
                let leaving = self.held(&regs, |r| live.contains(&r) && expected.get(&r).is_none_or(|k| k.ty().is_none()))?;
                self.write_back(&leaving)?;
                for r in held_whole.iter().filter(|r| !whole.contains(r) && expected.get(r) == Some(&Kind::Num)) {
                    let mut n = self.numbers(block)?;
                    let v = n.get(r, Type::F64);
                    n.set(r, v, Type::F64);
                }
                self.overlay()?.whole = whole;
                if t.policy.packed && to.1 > self.pc && self.loops.iter().any(|&(head, _)| head == to.1) {
                    self.known.clear();
                    let from = self.pc;
                    self.pc = to.1;
                    // It counts with doubles, and can leave past the loop: the integers are found again there.
                    let whole = std::mem::take(&mut self.overlay()?.whole);
                    for r in whole.iter() {
                        let mut n = self.numbers(block)?;
                        let i = n.get(r, Type::I64);
                        let v = n.b.convert(ConvOp::FromSint, Type::F64, i);
                        n.set(r, v, Type::F64);
                    }
                    let before = self.b.current_block();
                    self.contiguous(&t, to, &accessors)?;
                    accessors.forget_positions(&mut self.b, None);
                    self.pc = from;
                    // Where there is a loop above it now, that may have counted on.
                    let end = self.loops.iter().filter_map(|&(head, end)| (head == to.1).then_some(end)).max().unwrap_or(to.1);
                    let written = |r: u32| (to.1..=end).filter_map(|pc| t.acts.get(&pc)).flatten()
                        .any(|act| uses(act, &Regs::new(), false).is_none_or(|u| u.writes.contains(&r)));
                    let emitted = self.b.current_block() != before;
                    for r in whole.iter().filter(|r| emitted && written(*r)) {
                        let v = self.numbers(block)?.get(r, Type::F64);
                        let i = self.b.convert(ConvOp::ToSintAny, Type::I64, v);
                        self.numbers(block)?.set(r, i, Type::I64);
                    }
                    self.overlay()?.whole = whole;
                }
                let from = std::mem::replace(&mut self.pc, to.1);
                self.find_spans(&t, t.spans.entering(Some(from), hit, to.1), to)?;
                self.pc = from;
                self.b.jump(blocks[&to], &[]);
                if let Some(refused) = refused {
                    self.b.switch_to_block(refused);
                    self.b.mark_cold();
                    self.known.clear();
                    self.overlay()?.whole = held_whole;
                    let all = self.held(&regs, |r| live.contains(&r))?;
                    self.write_back(&all)?;
                    self.give_owners(|r| live.contains(&r))?;
                    let to = self.general(to)?;
                    self.b.jump(to, &[]);
                }
            }
        }
        // These backedges come from the general body. Even a register lent at the last
        // instruction of the typed body has to be read from its slot here.
        self.overlay()?.lent.clear();
        self.overlay()?.facts.clear();
        self.overlay()?.whole.clear();
        for (block, node, from) in std::mem::take(&mut self.returns) {
            self.b.switch_to_block(block);
            accessors.begin(&mut self.b);
            self.pc = node.1;
            if let Some(released) = t.clean.entering(from, node.1) {
                let released: Vec<u32> = released.iter().map(|&r| r as u32).collect();
                self.release_entering(&released)?;
            }
            self.set_unknown(t.facts.get(&node).into_iter().flat_map(paths::words))?;
            self.known.clear();
            let general = self.general(node)?;
            let lent = t.loans.get(&node).cloned().unwrap_or_default();
            // The general body can put references in dead slots, even on a
            // backedge with exactly the expected live scalar types.
            let all = skipped.iter().copied().filter(|r| t.vacant(node, *r)
                && t.states[&node].get(r).and_then(|k| k.tag()).is_none()
                && !t.clean.at(node.1, *r as usize) && !lent.contains(r));
            let (read, unread): (Vec<u32>, Vec<u32>) = all.partition(|r| t.live[&node.1].contains(r));
            // What nobody reads any more can go now.
            if t.lends { for r in unread.iter().copied() { self.vacate(r)?; } }
            let mut unchecked = read.into_iter().chain(unread.into_iter().filter(|_| !t.lends)).peekable();
            if unchecked.peek().is_some() {
                let counted = self.any_counted(unchecked);
                let plain = self.b.unary(UnaryOp::Eqz, counted);
                self.check(plain, general);
            }
            // The general body leaves something else in registers that nobody reads any more. They only have to own nothing.
            let live = &t.live[&node.1];
            let (expected, dead): (Vec<(u32, Kind)>, Vec<(u32, Kind)>) = t.states[&node].iter().map(|(&r, &k)| (r, k)).partition(|(r, _)| live.contains(r));
            for &(r, kind) in &expected {
                let Some(tag) = kind.tag() else { continue };
                let (fits, next) = (self.has_tag(r, tag), self.b.create_block());
                self.b.brif(fits, next, &[], general, &[]);
                self.b.switch_to_block(next);
            }
            for (reg, kind) in expected {
                let Some(ty) = kind.ty() else { continue };
                let v = self.number(reg, kind);
                self.numbers(general)?.set(reg, v, ty);
                if let Some(range) = t.whole.get(&node).and_then(|w| w.get(reg)) {
                    let i = self.whole_of(v, range, general);
                    self.numbers(general)?.set(reg, i, Type::I64);
                }
            }
            self.borrow_back(&lent, general)?;
            self.forget_dead(&t, node, &dead)?;
            self.find_spans(&t, t.spans.entering(None, false, node.1), node)?;
            self.b.jump(blocks[&node], &[]);
            self.overlay()?.lent.clear();
        }
        self.overlay = None;
        self.known.clear();
        Ok(blocks[&(t.first, 0)])
    }

    /// Registers that nobody reads after `node`, but of which the typed body knows something: they get to own nothing,
    /// as it expects of what it keeps in registers, and any number.
    fn forget_dead(&mut self, t: &Typed, node: Node, dead: &[(u32, Kind)]) -> Result<(), String> {
        let owners: Vec<u32> = dead.iter().filter(|(r, k)| k.tag().is_some() && !t.clean.at(node.1, *r as usize)).map(|&(r, _)| r).collect();
        if !owners.is_empty() {
            let [some, none] = std::array::from_fn(|_| self.b.create_block());
            let counted = self.any_counted(owners.iter().copied());
            self.b.brif(counted, some, &[], none, &[]);
            self.b.switch_to_block(some);
            for r in owners { self.vacate(r)?; }
            self.b.jump(none, &[]);
            self.b.switch_to_block(none);
            self.known.clear();
        }
        let bail = self.b.current_block().ok_or("no current block")?;
        for &(r, kind) in dead {
            let Some(ty) = kind.ty() else { continue };
            let whole = t.whole.get(&node).is_some_and(|w| w.contains(&r));
            let mut n = self.numbers(bail)?;
            let zero = n.zero(ty);
            n.set(r, zero, ty);
            if whole {
                let zero = n.zero(Type::I64);
                n.set(r, zero, Type::I64);
            }
        }
        Ok(())
    }

    /// Hand the result of the current instruction to the typed body, when that expects a number of this kind.
    /// Whether it did: what follows is not reached then.
    /// `count` is the number as an integer, where the caller has it.
    pub(super) fn deliver(&mut self, dst: u32, kind: Kind, v: Value, count: Option<Value>) -> Result<bool, String> {
        let Some(w) = self.wanted.filter(|w| (w.dst, w.kind) == (dst, kind) && (!w.counts || count.is_some())) else { return Ok(false) };
        if !w.vacant && !self.known_plain(dst) { self.vacate(dst)?; }
        self.b.jump(w.join, &[count.filter(|_| w.counts).unwrap_or(v)]);
        let after = self.b.create_block();
        self.b.switch_to_block(after);
        Ok(true)
    }

    /// The result of a pair of reads whose first one only leaves `temp`: a number at `at` continues at `next` in
    /// its register. Anything else continues here.
    pub(super) fn typed_read(&mut self, dst: u32, temp: u32, at: Value, next: usize) -> Result<(), String> {
        if self.overlay.is_none() || !self.rules.has(Rules::DOUBLE_NUMBERS) { return Ok(()); }
        let (found, expected) = (self.b.load(MemKind::I32, at, abi::TAG_OFFSET as i32), self.int(abi::NUM));
        let fits = self.b.icmp(IntCC::Eq, found, expected);
        let (number, other) = (self.b.create_block(), self.b.create_block());
        self.b.brif(fits, number, &[], other, &[]);
        self.b.switch_to_block(number);
        let v = self.b.load(MemKind::F64, at, abi::BITS_OFFSET as i32);
        for r in if dst == temp { vec![dst] } else { vec![dst, temp] } {
            if !self.known_plain(r) { self.vacate(r)?; }
        }
        self.numbers(other)?.set(dst, v, Type::F64);
        let accessors = self.overlay()?.accessors.clone();
        for r in [dst, temp] { accessors.wrote(&mut self.b, r); }
        let state = self.out;
        let o = self.overlay.as_mut().ok_or("no typed body")?;
        let (mut regs, mut whole, lent) = (o.regs.clone(), o.whole.clone(), o.lent.clone());
        regs.insert(dst, Kind::Num);
        whole.remove(&dst);
        whole.remove(&temp);
        let edge = self.b.create_block();
        o.edges.push((edge, (state, next), regs, whole, lent, paths::Facts::new(), false));
        self.b.jump(edge, &[]);
        self.b.switch_to_block(other);
        self.known.clear();
        Ok(())
    }

    /// Whether the word at `at` is delivered when it is a number. Anything else continues here.
    pub(super) fn deliver_word(&mut self, dst: u32, at: Value) -> Result<(), String> {
        let Some(super::Wanted { kind, counts, .. }) = self.wanted.filter(|w| w.dst == dst) else { return Ok(()) };
        let (Some(tag), Some(ty)) = (kind.tag(), kind.ty()) else { return Ok(()) };
        if ty == Type::I32 { return Ok(()); }
        let (found, expected) = (self.b.load(MemKind::I32, at, abi::TAG_OFFSET as i32), self.int(tag));
        let fits = self.b.icmp(IntCC::Eq, found, expected);
        let (number, other) = (self.b.create_block(), self.b.create_block());
        self.b.brif(fits, number, &[], other, &[]);
        self.b.switch_to_block(number);
        let v = self.b.load(if ty == Type::F64 { MemKind::F64 } else { MemKind::I64 }, at, abi::BITS_OFFSET as i32);
        let count = if counts && ty == Type::F64 { Some(self.whole_of(v, counted(self.f, self.pc), other)) } else { None };
        self.deliver(dst, kind, v, count)?;
        self.b.jump(other, &[]);
        self.b.switch_to_block(other);
        self.known.clear();
        Ok(())
    }

    /// The integer in `range` a double is, or `other` when it is none or -0.
    fn whole_of(&mut self, v: Value, range: Range, other: Block) -> Value {
        whole::of(&mut self.b, v, range, other)
    }

    fn general(&self, node: Node) -> Result<Block, String> {
        self.blocks.get(&node).copied().ok_or_else(|| format!("no general code at pc {}", node.1))
    }

    /// Carry out an operation in registers. Whether control continues after it.
    fn native(&mut self, act: &Act, before: &Regs, needs: &[Need], regs: &Regs, bail: Block,
              t: &Typed, skipped: &mut BTreeSet<u32>) -> Result<bool, String> {
        let exact = matches!(act, Act::Cmp(..) | Act::IfCmp { .. } | Act::Invert(..))
            || matches!(act, Act::Arith(op, ..) if op.number().is_none());
        let mut word_tag = None;
        for need in needs {
            let v = self.fetch(*need, bail, exact)?;
            // A widened input is an SSA operand of this instruction only.
            // Policy::apply leaves its original tagged slot authoritative.
            self.numbers(bail)?.set(need.reg, v, need.kind.ty().unwrap());
            if !need.widen { self.overlay()?.lent.remove(&need.reg); }
        }
        let kind = |r: u32| before.get(&r).copied().or_else(|| needs.iter().find(|n| n.reg == r).map(|n| n.kind));
        let result = |r: u32| regs.get(&r).copied().ok_or("an operation without a result");
        let function = match act {
            Act::Arith(op, dst, ..) if result(*dst)? == Kind::Num =>
                op.number().and_then(|op| super::super::native::Pair::operator(op, self.rules)),
            _ => None,
        };
        let function = match function {
            Some(pair) => Some(pair.import(self.build, &mut self.b, &mut self.refs)?),
            None => None,
        };
        let whole = self.overlay()?.whole.clone();
        let has = |r: &u32| whole.contains(r) && kind(*r) == Some(Kind::Num);
        // A promoted integer has already passed the exactness and -0
        // checks, including on reentry from the ordinary frame.
        let operand = |n: &mut Numbers<'_, '_>, r: u32, low: bool| -> Result<(Value, Kind), String> {
            let k = kind(r).ok_or("an unknown operand")?;
            if low && k == Kind::Num {
                if let Some(word) = n.whole_word(r) { return Ok(word); }
            }
            Ok((n.get(r, k.ty().ok_or("invalid operand")?), k))
        };
        let library = if let Act::Library { dst, id, args } = act {
            let mut values = Vec::with_capacity(args.len());
            let low = matches!(id, Intrinsic::MultiplyInt32 | Intrinsic::BitCountLeadingZeros32);
            for &r in args {
                values.push(operand(&mut self.numbers(bail)?, r, low)?);
            }
            let k = result(*dst)?;
            let o = self.overlay.as_mut().ok_or("no typed body")?;
            let mut n = Numbers { b: &mut self.b, vars: &mut o.vars, whole: Some(Cow::Borrowed(&o.whole)), bail, rules: self.rules };
            Some(n.primitive_value(*id as u32, k, &values, Some(&mut *self.build), &mut self.refs)?)
        } else { None };
        let intact = matches!(act, Act::Intact(_)).then(|| self.library_word(abi::LIBRARY_MEMBERS));
        let reads_integer = t.integers.contains(&self.pc);
        let mut n = self.numbers(bail)?;
        let made = whole::made(act, &whole).filter(|(r, _)| regs.get(r) == Some(&Kind::Num));
        let integral = made.is_some();
        let mut counted = made.and_then(|(_, range)| n.whole_result(act, range, bail));
        let compared = |n: &mut Numbers<'_, '_>, op, x: &u32, y: &u32| (has(x) && has(y)).then(|| {
            let (a, b) = (n.get(*x, Type::I64), n.get(*y, Type::I64));
            emit::compare(n.b, op, a, b)
        });
        let (to, v) = match act {
            Act::Step(a, ..) | Act::Arith(_, a, ..) if counted.is_some() => {
                (*a, n.b.convert(ConvOp::FromSint, Type::F64, counted.ok_or("no integer")?))
            }
            Act::Cmp(op, a, x, y) if has(x) && has(y) => (*a, compared(&mut n, *op, x, y).ok_or("no integers")?),
            Act::IfCmp { op, x, y, when, to } if has(x) && has(y) => {
                let v = compared(&mut n, *op, x, y).ok_or("no integers")?;
                self.branch_within(*to)?;
                self.branch(v, *when, *to)?;
                return Ok(true);
            }
            Act::Library { dst, .. } => (*dst, library.ok_or("a library function without a result")?),
            Act::Intact(a) => (*a, intact.ok_or("no answer about the library")?),
            Act::Set(r, k) => (*r, n.constant(k).ok_or("invalid constant")?.0),
            Act::Copy(a, b) => (*a, n.get(*b, kind(*b).and_then(Kind::ty).ok_or("invalid copy")?)),
            Act::Index { on, key, value, store } => {
                let mut operand = |r| {
                    let k = kind(r).ok_or("missing numeric index operand")?;
                    Ok::<_, String>((n.get(r, k.ty().ok_or("non-numeric index operand")?), k))
                };
                let integral = if *store { has(value) } else { reads_integer };
                let index = if has(key) { None } else { kind(*key).map(|_| operand(*key)).transpose()? };
                let src = (*store && !integral).then(|| operand(*value)).transpose()?;
                let src = if *store && integral { Some((n.get(*value, Type::I64), Kind::Num)) } else { src };
                let index = if has(key) { Some((n.get(*key, Type::I64), Kind::Int)) } else { index };
                let index = index.unwrap_or_else(|| (self.index_of(*key, bail), Kind::Int));
                let Some((v, tag)) = self.spanned_number(*on, index, src, integral, t.policy_at(self.pc), bail)? else { return Ok(true) };
                word_tag = tag;
                if integral { counted = Some(v); }
                (*value, if integral { self.b.convert(ConvOp::FromSint, Type::F64, v) } else { v })
            }
            Act::Arith(op, a, x, y) => {
                let low = integral && op.number().is_none();
                let x = operand(&mut n, *x, low)?;
                let y = match y {
                    Rhs::Reg(r) => operand(&mut n, *r, low)?,
                    Rhs::Const(k) => (n.constant(k).ok_or("invalid constant")?.0, const_kind(k).ok_or("invalid constant")?),
                };
                let k = if low { Kind::Num } else { arith_kind(n.rules, *op, x.1, y.1).ok_or("invalid operands")? };
                (*a, n.mixed(*op, x, y, k, function))
            }
            Act::Cmp(op, a, x, y) => (*a, n.compare(*op, (*x, kind(*x).ok_or("an unknown operand")?), (*y, kind(*y).ok_or("an unknown operand")?))?),
            Act::Truth { dst, src, negate } => {
                let v = n.truth(*src, kind(*src).ok_or("an unknown operand")?);
                (*dst, if *negate { n.b.unary(UnaryOp::Eqz, v) } else { v })
            }
            Act::Convert(a, b, to, mode) => (*a, n.convert(*b, kind(*b).ok_or("an unknown operand")?, *to, *mode)?),
            Act::Step(a, b, by) => (*a, n.step(*b, result(*a)?, *by)?),
            Act::Invert(a, b) => {
                let input = operand(&mut n, *b, integral)?;
                (*a, n.invert_value(input, result(*a)?))
            }
            Act::Neg(a, b) => {
                let k = kind(*b).ok_or("an unknown operand")?;
                let v = n.get(*b, k.ty().ok_or("invalid operand")?);
                (*a, if k == Kind::Num { n.b.unary(UnaryOp::Fneg, v) } else {
                    let zero = n.zero(Type::I64);
                    n.arith(ArithOp::Sub, zero, v, k, None)
                })
            }
            Act::IfCmp { op, x, y, when, to } => {
                let v = n.compare(*op, (*x, kind(*x).ok_or("an unknown operand")?), (*y, kind(*y).ok_or("an unknown operand")?))?;
                self.branch(v, *when, *to)?;
                return Ok(true);
            }
            Act::If { test, when, to } => {
                let v = n.truth(*test, kind(*test).ok_or("an unknown operand")?);
                self.branch(v, *when, *to)?;
                return Ok(true);
            }
            Act::IfNil { when, to, .. } => {
                let v = self.int(0);
                self.branch(v, *when, *to)?;
                return Ok(true);
            }
            Act::ForPrep(r, to) | Act::ForLoop(r, to) => {
                let prepares = matches!(act, Act::ForPrep(..));
                let mut read = before.clone();
                for need in needs { read.insert(need.reg, need.kind); }
                let changed = *r;
                let v = n.counted(*r, counter_kind(&read, *r).ok_or("an invalid loop")?, prepares);
                for r in changed..changed + 3 { self.overlay()?.whole.remove(&r); }
                self.branch(v, !prepares, *to)?;
                return Ok(true);
            }
            Act::Goto(to) => {
                let to = self.at(*to)?;
                self.b.jump(to, &[]);
                return Ok(false);
            }
            _ => return Ok(true),
        };
        if integral && counted.is_none() {
            counted = Some(emit::converted_word(&mut self.b, v));
        }
        let needs_release = before.get(&to).is_none_or(|k| k.ty().is_none())
            && !self.never_held(to) && !self.owners.vacant(self.pc, to);
        if needs_release && t.vacant((self.state, self.pc), to) {
            skipped.insert(to);
        } else if needs_release && !needs.iter().any(|need| need.reg == to) {
            if self.overlay()?.late { let live = &t.live[&self.pc]; self.give_owners(|r| live.contains(&r))?; }
            self.vacate(to)?;
        }
        self.overlay()?.lent.remove(&to);
        if let Some(tag) = word_tag {
            self.put(to, tag, MemKind::I64, v);
        } else {
            let ty = result(to)?.ty().ok_or("an operation without a number")?;
            self.numbers(bail)?.set(to, v, ty);
        }
        self.overlay()?.whole.remove(&to);
        if let Some(i) = counted {
            self.numbers(bail)?.set(to, i, Type::I64);
            let range = made.and_then(whole::checked).map_or(Range::WORD, |(_, range)| range);
            self.overlay()?.whole.insert(to, range);
        }
        Ok(true)
    }
}
