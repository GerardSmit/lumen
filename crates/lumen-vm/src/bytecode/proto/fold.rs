//! Constant folding over the register bytecode.
//!
//! [`Builder::fold`] turns it on for a prototype; it runs once, when the prototype is built.
//! Operations on registers that hold constants become loads of their result, with the language's
//! own operations ([`Lang::arith_num`], [`Lang::arith_int`], [`Lang::compare_fast`],
//! [`Lang::truthy`], [`Lang::fold_ext`]); what those decline stays, so an operation that raises
//! still raises when it runs. Conditional jumps on constants become jumps or nothing, code that
//! can no longer run is dropped, and so are the loads nothing reads any more.
//!
//! Only temporaries ([`Fold::temps`]) are followed, inside straight lines of code: a debugger, or
//! the language itself, may write a local variable between two instructions. Every run of a source
//! line keeps an instruction, so line events and breakpoints still find it.

use std::collections::BinaryHeap;

use super::{insn, Builder};
use crate::bytecode::insn::{decode, Insn};
use crate::bytecode::op::{flags, ArithOp, CmpOp, Format, Op, RegType, CAPTURE_REG, CMP_NEGATE, NIL_NULL};
use crate::bytecode::{step, Lang};
use crate::value::VmValue;

/// What constant folding needs to know of a prototype ([`Builder::fold`]).
#[derive(Clone, Debug)]
pub struct Fold {
    /// The registers from here on hold the intermediate values of expressions: nothing but the
    /// instructions themselves reads or writes them.
    pub temps: usize,
    /// Pcs where control can arrive other than by falling through, by a branch or by
    /// [`Lang::ext_target_aux`].
    pub entries: Vec<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Copies {
    Off,
    Adjacent,
    Private,
}

/// The registers an extension instruction uses ([`Lang::fold_uses`]).
#[derive(Clone, Copy, Debug)]
pub struct FoldUses {
    /// `(first, count)` ranges it reads.
    pub reads: [(u8, u8); 2],
    /// The range it may write.
    pub writes: (u8, u8),
}

/// Where folding put the instructions ([`Lang::fold_moved`]).
pub struct Moved {
    to: Vec<u32>,
    kept: Vec<bool>,
}

impl Moved {
    /// The pc of what was at `pc`, or of what follows it when that is gone.
    pub fn to(&self, pc: usize) -> usize {
        self.to[pc] as usize
    }
    /// Whether the instruction with a word at `pc` still does its operation.
    pub fn kept(&self, pc: usize) -> bool {
        self.kept[pc]
    }
    /// The length of the code before.
    pub fn old_len(&self) -> usize {
        self.kept.len()
    }
    /// The length of the code now.
    pub fn new_len(&self) -> usize {
        self.to(self.old_len())
    }
}

/// What becomes of an instruction.
enum Act<V> {
    Keep,
    Nop,
    Drop,
    /// `R(A)` = a constant.
    Load(V),
    Jump(usize),
    /// `R(A) = R(B) op K(k)`.
    K(Op, u8),
}

struct Item<V> {
    pc: usize,
    i: Insn,
    /// Words, the captures of a `NewClosure` included.
    len: usize,
    act: Act<V>,
}

/// A range of registers.
#[derive(Clone, Copy)]
enum Span {
    /// From this one on.
    From(usize),
    /// First and count.
    Of(usize, usize),
    Any,
}

impl Span {
    fn has(self, r: usize) -> bool {
        match self {
            Span::From(a) => r >= a,
            Span::Of(a, n) => r >= a && r - a < n,
            Span::Any => true,
        }
    }
}

/// The registers `i` may write.
fn writes<L: Lang>(i: &Insn) -> Span {
    let (a, b) = (i.a(), i.b());
    let Some(op) = i.op() else {
        return L::fold_uses(i).map_or(Span::Any, |u| Span::Of(u.writes.0 as usize, u.writes.1 as usize));
    };
    match op.untyped() {
        Op::Nop | Op::Capture | Op::SetUpvalCell | Op::SetCell | Op::SetGlobal | Op::SetIndex | Op::SetField
        | Op::Jump | Op::JumpBack | Op::JumpX | Op::JumpIf | Op::JumpIfNot | Op::JumpIfNil | Op::JumpIfEq | Op::JumpIfNe
        | Op::JumpIfLt | Op::JumpIfLe | Op::JumpIfGt | Op::JumpIfGe | Op::PopHandler | Op::Return | Op::TailCall => {
            Span::Of(0, 0)
        }
        Op::LoadNil => Span::Of(a, b + 1),
        Op::Method => Span::Of(a, 2),
        Op::MoveTo => Span::Of(i.aux as usize, 1),
        Op::IterNext => {
            let all = [a, b + 1, i.c()];
            let first = a.min(b + 1).min(i.c());
            Span::Of(first, all.into_iter().max().map_or(1, |last| last - first + 1))
        }
        Op::Call | Op::CallWide | Op::Yield | Op::Varargs | Op::ForNPrep | Op::ForNLoop | Op::ForGenPrep | Op::ForGenCall
        | Op::ForGenLoop => Span::From(a),
        _ => Span::Of(a, 1),
    }
}

/// Whether `i` surely leaves nothing of the old value of `R(r)`.
fn kills<L: Lang>(i: &Insn, r: usize) -> bool {
    match i.op() {
        None => L::fold_ext_defines(i, r),
        Some(
            Op::PushHandler | Op::Yield | Op::Varargs | Op::ForNPrep | Op::ForNLoop | Op::ForGenPrep | Op::ForGenCall
            | Op::ForGenLoop,
        ) => false,
        Some(Op::IterNext) => r == i.a() || r == i.c(),
        // A call consumes its window, which ends where nothing else is live.
        Some(_) => writes::<L>(i).has(r),
    }
}

/// Whether `i`, whose words are `words`, may read `R(r)`.
fn reads<L: Lang>(i: &Insn, words: &[u32], r: usize) -> bool {
    let (a, b, c) = (i.a(), i.b(), i.c());
    let Some(op) = i.op() else {
        return match L::fold_uses(i) {
            None => true,
            Some(u) => u.reads.iter().any(|&(first, n)| Span::Of(first as usize, n as usize).has(r)),
        };
    };
    match op.untyped() {
        Op::Nop | Op::LoadNil | Op::LoadBool | Op::LoadInt | Op::LoadK | Op::LoadKX | Op::GetUpval | Op::GetUpvalCell | Op::Running
        | Op::Capture | Op::GetGlobal | Op::Jump | Op::JumpBack | Op::JumpX | Op::Varargs | Op::PushHandler
        | Op::PopHandler => false,
        Op::Move | Op::NewCell | Op::GetCell | Op::GetField | Op::Method | Op::Neg | Op::Not | Op::IsKind | Op::Len | Op::AddK
        | Op::SubK | Op::MulK | Op::DivK | Op::IDivK | Op::ModK | Op::PowK => r == b,
        Op::IterNext => r == b || r == b + 1,
        Op::SetUpvalCell | Op::SetGlobal | Op::JumpIf | Op::JumpIfNot | Op::JumpIfNil | Op::MoveTo => r == a,
        Op::SetCell | Op::SetField => r == a || r == b,
        Op::SetIndex => r == a || r == b || r == c,
        Op::NewClosure => words[1..].iter().any(|&w| insn::a_of(w) as u8 == CAPTURE_REG && insn::b_of(w) == r),
        Op::Concat => (b..=c).contains(&r),
        Op::JumpIfEq | Op::JumpIfNe | Op::JumpIfLt | Op::JumpIfLe | Op::JumpIfGt | Op::JumpIfGe => {
            r == a || r == (i.aux & 0xff) as usize
        }
        Op::Call | Op::CallWide | Op::TailCall => {
            (op == Op::TailCall && c != 0 && r == c - 1)
                || (L::CALL_RECEIVER && r + 1 == a)
                || if b == 0 { r >= a } else { Span::Of(a, b).has(r) }
        }
        Op::Return | Op::Yield => if b == 0 { r >= a } else { Span::Of(a, b - 1).has(r) },
        Op::ForNPrep | Op::ForNLoop | Op::ForGenPrep | Op::ForGenCall | Op::ForGenLoop => r >= a,
        Op::MoveFrom => r == i.aux as usize,
        _ => r == b || r == c,
    }
}

/// The form of `op` with a constant second operand.
fn k_form(op: ArithOp) -> Op {
    match op {
        ArithOp::Add => Op::AddK,
        ArithOp::Sub => Op::SubK,
        ArithOp::Mul => Op::MulK,
        ArithOp::Div => Op::DivK,
        ArithOp::IDiv => Op::IDivK,
        ArithOp::Mod => Op::ModK,
        ArithOp::Pow => Op::PowK,
    }
}

fn takes_k(op: Op) -> bool {
    matches!(op, Op::AddK | Op::SubK | Op::MulK | Op::DivK | Op::IDivK | Op::ModK | Op::PowK)
}

/// The constants the temporaries hold at a point of a straight line, each with the item that put
/// it there.
struct Known<V> {
    temps: usize,
    regs: Vec<Option<(usize, V)>>,
}

impl<V: Clone> Known<V> {
    fn entry(&self, r: usize) -> Option<&(usize, V)> {
        self.regs.get(r.checked_sub(self.temps)?)?.as_ref()
    }
    fn get(&self, r: usize) -> Option<&V> {
        self.entry(r).map(|e| &e.1)
    }
    fn def(&self, r: usize) -> Option<usize> {
        self.entry(r).map(|e| e.0)
    }
    fn set(&mut self, r: usize, def: usize, v: V) {
        let Some(k) = r.checked_sub(self.temps) else { return };
        if self.regs.len() <= k {
            self.regs.resize(k + 1, None);
        }
        self.regs[k] = Some((def, v));
    }
    fn forget(&mut self, w: Span) {
        match w {
            Span::Any => self.regs.clear(),
            Span::From(a) => self.regs.truncate(a.saturating_sub(self.temps)),
            Span::Of(a, n) => {
                for r in a.max(self.temps)..(a + n).max(self.temps) {
                    if let Some(x) = self.regs.get_mut(r - self.temps) {
                        *x = None;
                    }
                }
            }
        }
    }
}

/// Where control goes after an item.
fn successors<L: Lang>(it: &Item<L::Value>, mut to: impl FnMut(usize)) {
    let next = it.pc + it.len;
    match it.act {
        Act::Jump(t) => return to(t),
        Act::Keep => {}
        _ => return to(next),
    }
    let target = if it.i.is_ext() { ext_target::<L>(&it.i) } else { it.i.target(it.pc) };
    if let Some(t) = target {
        to(t);
    }
    if super::operands::falls_through(&it.i) {
        to(next);
    }
}

fn ext_target<L: Lang>(i: &Insn) -> Option<usize> {
    L::ext_target_aux(i).map(|k| if k == 1 { i.aux } else { i.aux2 } as usize)
}

struct Folder<'a, L: Lang> {
    code: &'a [u32],
    consts: &'a mut Vec<L::Value>,
    items: Vec<Item<L::Value>>,
    /// The item starting at each pc (`u32::MAX`: none), and one for the end.
    at: Vec<u32>,
    /// Whether control can arrive at a pc other than from the instruction before it.
    target: Vec<bool>,
    /// Earlier items can only execute without an installed handler.
    protected_from: usize,
}

/// The most instructions looked at to find that nothing reads a register.
const SEARCH: usize = 64;

struct Catch {
    entry: usize,
    slot: usize,
}

impl<L: Lang> Folder<'_, L> {
    /// Rewrite what computes constants. Returns the items whose values that used, and for the
    /// moves of constants the item each copies from.
    fn rewrite(&mut self, temps: usize) -> (BinaryHeap<usize>, Vec<(usize, usize)>) {
        let mut known = Known { temps, regs: Vec::new() };
        let mut used = BinaryHeap::new();
        let mut moves = Vec::new();
        for n in 0..self.items.len() {
            let (pc, i) = (self.items[n].pc, self.items[n].i);
            if self.target[pc] {
                known.forget(Span::Any);
            }
            let (a, b, c) = (i.a(), i.b(), i.c());
            let Some(op) = i.op() else {
                if n != 0 && !self.target[pc] {
                    let prev = &self.items[n - 1].i;
                    if prev.op().is_some() && prev.a() >= temps && L::fold_ext_idle(&i, prev, known.get(prev.a())) {
                        self.items[n].act = Act::Drop;
                        continue;
                    }
                }
                let mut value = None;
                if let Some(u) = L::fold_uses(&i) {
                    let regs: Vec<usize> =
                        u.reads.iter().flat_map(|&(first, n)| first as usize..first as usize + n as usize).collect();
                    if !regs.is_empty() && regs.iter().all(|&r| known.get(r).is_some()) {
                        value = L::fold_ext(&i, &|r| known.get(r));
                        if value.is_some() {
                            used.extend(regs.iter().filter_map(|&r| known.def(r)));
                        }
                    }
                }
                known.forget(writes::<L>(&i));
                if let Some(v) = value {
                    known.set(a, n, v.clone());
                    self.items[n].act = Act::Load(v);
                }
                continue;
            };
            let typed = op.reg_type();
            let op = op.untyped();
            // What the instruction itself loads, and what it turns out to compute from `operands`.
            let (mut loaded, mut value, mut operands) = (None, None, [None, None]);
            match op {
                Op::LoadK => loaded = Some(self.consts[i.du()].clone()),
                Op::LoadKX => loaded = Some(self.consts[i.aux as usize].clone()),
                Op::LoadInt => loaded = Some(L::from_int(i.d() as i64)),
                Op::LoadBool if c == 0 => loaded = Some(L::from_bool(b != 0)),
                Op::Move => {
                    if let Some((def, v)) = known.entry(b) {
                        loaded = Some(v.clone());
                        moves.push((n, *def));
                    }
                }
                Op::Not => {
                    value = known.get(b).and_then(L::truthy).map(|t| L::from_bool(!t));
                    operands[0] = Some(b);
                }
                Op::Neg => {
                    value = known.get(b).and_then(|x| match L::num(x) {
                        Some(x) => Some(L::from_num(-x)),
                        None if L::HAS_INT => L::int(x).and_then(|x| L::arith_int(ArithOp::Sub, 0, x)),
                        None => None,
                    });
                    operands[0] = Some(b);
                }
                Op::JumpIf | Op::JumpIfNot => {
                    if let Some(t) = known.get(a).and_then(L::truthy) {
                        used.extend(known.def(a));
                        self.decide(n, t == (op == Op::JumpIf));
                    }
                }
                Op::JumpIfNil => {
                    if let Some(v) = known.get(a) {
                        let nil = L::is_nil(v) || (i.aux & NIL_NULL != 0 && L::is_null(v));
                        used.extend(known.def(a));
                        self.decide(n, nil != (i.aux & CMP_NEGATE != 0));
                    }
                }
                Op::JumpIfEq | Op::JumpIfNe | Op::JumpIfLt | Op::JumpIfLe | Op::JumpIfGt | Op::JumpIfGe => {
                    if let (Some(x), Some(y), Some(cmp)) =
                        (known.entry(a), known.entry((i.aux & 0xff) as usize), CmpOp::of(op))
                    {
                        if let Some(t) = step::cmp_fast::<L>(cmp, &x.1, &y.1) {
                            used.extend([x.0, y.0]);
                            self.decide(n, t != (i.aux & CMP_NEGATE != 0));
                        }
                    }
                }
                Op::Eq | Op::Ne | Op::Lt | Op::Le | Op::Gt | Op::Ge => {
                    if let (Some(x), Some(y), Some(cmp)) = (known.get(b), known.get(c), CmpOp::of(op)) {
                        value = step::cmp_fast::<L>(cmp, x, y).map(L::from_bool);
                        operands = [Some(b), Some(c)];
                    }
                }
                _ => {
                    // The narrow representations round and wrap in their own way.
                    if let Some(arith) = ArithOp::of(op).filter(|_| !matches!(typed, Some(RegType::I32 | RegType::F32))) {
                        let y = if takes_k(op) { Some(&self.consts[c]) } else { known.get(c) };
                        if let (Some(x), Some(y)) = (known.get(b), y) {
                            value = step::arith_fast::<L>(arith, x, y);
                            operands = [Some(b), (!takes_k(op)).then_some(c)];
                        }
                        if value.is_none() && !takes_k(op) && b != c && typed.is_none() {
                            if let Some(&(def, ref y)) = known.entry(c) {
                                if let Some(k) = self.k_index(def, y) {
                                    used.push(def);
                                    self.items[n].act = Act::K(k_form(arith), k);
                                }
                            }
                        }
                    }
                }
            }
            if value.is_some() {
                used.extend(operands.into_iter().flatten().filter_map(|r| known.def(r)));
            }
            known.forget(writes::<L>(&i));
            if let Some(v) = value {
                known.set(a, n, v.clone());
                self.items[n].act = Act::Load(v);
            } else if let Some(v) = loaded {
                known.set(a, n, v);
            }
        }
        (used, moves)
    }

    /// The conditional jump at item `n` always goes where `taken` says.
    fn decide(&mut self, n: usize, taken: bool) {
        let it = &mut self.items[n];
        it.act = match it.i.target(it.pc) {
            Some(t) if taken => Act::Jump(t),
            _ => Act::Drop,
        };
    }

    /// The index of number `v`, loaded by item `def`, as an operand.
    fn k_index(&mut self, def: usize, v: &L::Value) -> Option<u8> {
        if L::num(v).is_none() && !(L::HAS_INT && L::int(v).is_some()) {
            return None;
        }
        let it = &self.items[def];
        if matches!(it.act, Act::Keep) && it.i.op() == Some(Op::LoadK) {
            return u8::try_from(it.i.du()).ok();
        }
        let k = u8::try_from(self.consts.len()).ok()?;
        self.consts.push(v.clone());
        Some(k)
    }

    /// Whether nothing reads what item `n` writes to `R(A)`. `handlers` are the items where
    /// throws continue.
    fn dead(&self, n: usize, handlers: &[Catch]) -> bool {
        self.dead_after(n, self.items[n].i.a(), handlers)
    }

    fn dead_after(&self, n: usize, r: usize, handlers: &[Catch]) -> bool {
        // A single bounded queue serves as both the visited set and the
        // pending work. Most queries stop within two instructions.
        // A later PushHandler contributes its own exception edge via
        // successors. Only handlers already on the stack need seeding.
        let handlers = if n < self.protected_from { &[][..] } else { handlers };
        if handlers.len() >= SEARCH {
            return false;
        }
        let mut work = [0usize; SEARCH];
        // The unwind path stores the exception before the first instruction
        // of a catch. Only that register loses its incoming value. Normal
        // edges to the same instruction are still visited independently.
        work[0] = n + 1;
        let (mut next, mut end) = (0, 1);
        for catch in handlers {
            if catch.slot != r {
                work[end] = catch.entry;
                end += 1;
            }
        }
        while next < end {
            let k = work[next];
            next += 1;
            let Some(it) = self.items.get(k) else { continue };
            match it.act {
                Act::Drop | Act::Nop | Act::Jump(_) => {}
                Act::Load(_) | Act::K(..) => {
                    if matches!(it.act, Act::K(..)) && it.i.b() == r {
                        return false;
                    }
                    if it.i.a() == r {
                        continue;
                    }
                }
                Act::Keep => {
                    if reads::<L>(&it.i, &self.code[it.pc..it.pc + it.len], r) {
                        return false;
                    }
                    if kills::<L>(&it.i, r) {
                        continue;
                    }
                }
            }
            let mut overflow = false;
            successors::<L>(it, |pc| {
                let target = self.at[pc] as usize;
                if !work[..end].contains(&target) {
                    if end == SEARCH {
                        overflow = true;
                    } else {
                        work[end] = target;
                        end += 1;
                    }
                }
            });
            if overflow {
                return false;
            }
        }
        true
    }

    /// Store a single result directly where the following move puts it.
    /// Neither a branch nor a source-line boundary may split the pair.
    /// These instructions read all their inputs before defining their one
    /// output, so the destination can also be one of the source registers.
    fn coalesce_results(&mut self, temps: usize, lines: &[(u32, u32)]) {
        for n in (1..self.protected_from).rev() {
            let copy = &self.items[n];
            if !matches!(copy.act, Act::Keep) || copy.i.op() != Some(Op::Move)
                || copy.i.b() < temps || self.target[copy.pc]
            {
                continue;
            }
            let (dst, tmp) = (copy.i.a(), copy.i.b());
            // A discarded expression (often a method call) can still have
            // effects. Leave its producer and return convention intact,
            // removing only the copy to an unobserved temporary.
            if dst >= temps && self.dead_after(n, dst, &[]) {
                self.items[n].act = Act::Drop;
                continue;
            }
            let producer = &self.items[n - 1];
            let i = producer.i;
            if i.a() != tmp || dst == tmp {
                continue;
            }
            match producer.act {
                Act::K(..) | Act::Load(_) => {}
                Act::Keep if matches!(i.op(), Some(
                    Op::Move | Op::LoadInt | Op::LoadK | Op::LoadKX | Op::GetField | Op::GetIndex
                    | Op::Neg | Op::Not | Op::IsKind | Op::Len | Op::Add | Op::Sub | Op::Mul | Op::Div | Op::IDiv
                    | Op::Mod | Op::Pow | Op::AddK | Op::SubK | Op::MulK | Op::DivK | Op::IDivK
                    | Op::ModK | Op::PowK | Op::Eq | Op::Ne | Op::Lt | Op::Le | Op::Gt | Op::Ge
                )) => {}
                _ => continue,
            }
            let line = lines.partition_point(|&(pc, _)| pc as usize <= producer.pc);
            if lines.get(line).is_some_and(|l| l.0 as usize <= copy.pc) || !self.dead_after(n, tmp, &[]) {
                continue;
            }
            self.items[n - 1].i.word = insn::abc(i.opcode(), dst as u8, i.b() as u8, i.c() as u8);
            self.items[n].act = Act::Drop;
        }
    }

    /// Forward a copy into one use, or a pair of uses of a private slot
    /// (such as the read and write of a compound field update). Walk
    /// backwards to collapse copy chains. A failed proof restores both
    /// instructions. Never cross a join, source line, call or control transfer.
    fn forward_copies(&mut self, temps: usize, handlers: &[Catch], lines: &[(u32, u32)], copies: Copies) {
        for n in (0..self.items.len()).rev() {
            let from = &self.items[n];
            if !matches!(from.act, Act::Keep) || from.i.op() != Some(Op::Move) || from.i.a() < temps {
                continue;
            }
            let (dst, src) = (from.i.a(), from.i.b());
            let end = lines.partition_point(|&(pc, _)| pc as usize <= from.pc);
            let stop = lines.get(end).map_or(self.code.len(), |l| l.0 as usize);
            let private = copies == Copies::Private;
            // A copy immediately back to the original temporary changes
            // nothing. Installing a handler preserves every slot on its
            // normal edge, but the handler itself can be a branch target.
            if n > 0 && !self.target[from.pc] {
                let prev = &self.items[n - 1];
                let prior = if private && n >= 2 && prev.i.op() == Some(Op::PushHandler) && !self.target[prev.pc] {
                    &self.items[n - 2]
                } else {
                    prev
                };
                if matches!(prior.act, Act::Keep) && prior.i.op() == Some(Op::Move)
                    && (prior.i.a(), prior.i.b()) == (src, dst)
                    && lines[..end].last().is_none_or(|&(pc, _)| pc as usize <= prior.pc)
                {
                    self.items[n].act = Act::Drop;
                    continue;
                }
            }
            let mut pending = None;
            let window = if private { 12 } else { 6 };
            for k in n + 1..self.items.len().min(n + 1 + window) {
                let it = &self.items[k];
                if self.target[it.pc] || it.pc >= stop {
                    break;
                }
                let i = it.i;
                let op = match it.act {
                    Act::Drop | Act::Nop => continue,
                    Act::Load(_) if i.a() != src && i.a() != dst => continue,
                    Act::K(op, _) => op,
                    Act::Keep => match i.op() {
                        Some(op) if op.reg_type().is_none() => op,
                        // A load from outside the frame (e.g. a captured
                        // binding) can sit between a local copy and its
                        // consumer. Do not cross a hidden read or a branch.
                        None if private && L::ext_target_aux(&i).is_none() => {
                            let Some(u) = L::fold_uses(&i) else { break };
                            let out = u.writes.0 as usize;
                            if u.reads.iter().all(|&(_, count)| count == 0)
                                && u.writes.1 == 1 && out >= temps && out != src && out != dst
                            {
                                continue;
                            }
                            break;
                        }
                        _ => break,
                    },
                    _ => break,
                };
                let (mut a, mut b, mut c) = (i.a(), i.b(), i.c());
                let mut aux = i.aux;
                let replace = |r| if r == dst { src } else { r };
                match op {
                    Op::Move | Op::GetField | Op::Neg | Op::Not | Op::IsKind | Op::Len => b = replace(b),
                    op if takes_k(op) => b = replace(b),
                    Op::GetIndex | Op::Add | Op::Sub | Op::Mul | Op::Div | Op::IDiv | Op::Mod | Op::Pow
                    | Op::Eq | Op::Ne | Op::Lt | Op::Le | Op::Gt | Op::Ge => {
                        b = replace(b);
                        c = replace(c);
                    }
                    Op::SetField | Op::SetIndex => {
                        a = replace(a);
                        b = replace(b);
                        if op == Op::SetIndex {
                            c = replace(c);
                        }
                    }
                    Op::JumpIf | Op::JumpIfNot | Op::JumpIfNil => a = replace(a),
                    Op::JumpIfEq | Op::JumpIfNe | Op::JumpIfLt | Op::JumpIfLe | Op::JumpIfGt | Op::JumpIfGe => {
                        a = replace(a);
                        // Keep the negation flag and the branch displacement.
                        aux = (aux & !0xff) | replace((aux & 0xff) as usize) as u32;
                    }
                    Op::Return if b == 2 => a = replace(a),
                    Op::LoadInt | Op::LoadK | Op::LoadKX | Op::LoadNil => {}
                    _ => break,
                }
                if (a, b, c, aux) != (i.a(), i.b(), i.c(), i.aux) {
                    let overwritten = k < self.protected_from && kills::<L>(&i, dst);
                    self.items[k].i.word = insn::abc(i.opcode(), a as u8, b as u8, c as u8);
                    self.items[k].i.aux = aux;
                    if overwritten || self.dead(n, handlers) {
                        self.items[n].act = Act::Drop;
                        pending = None;
                        break;
                    }
                    if !private || pending.is_some() {
                        self.items[k].i = i;
                        break;
                    }
                    pending = Some((k, i));
                }
                let w = writes::<L>(&i);
                if w.has(dst) || w.has(src) || op.has(flags::JUMP) || op.has(flags::TERM)
                    || (!private && !matches!(op, Op::Move | Op::LoadInt | Op::LoadK | Op::LoadKX | Op::LoadNil))
                {
                    break;
                }
            }
            if let Some((at, i)) = pending {
                self.items[at].i = i;
            }
        }
    }

    /// The items that can run.
    fn reachable(&self, entries: &[usize]) -> Vec<bool> {
        let mut live = vec![false; self.items.len()];
        let mut work = entries.to_vec();
        work.push(0);
        while let Some(pc) = work.pop() {
            let n = self.at[pc] as usize;
            if n < live.len() && !std::mem::replace(&mut live[n], true) {
                successors::<L>(&self.items[n], |t| work.push(t));
            }
        }
        live
    }

    /// Drop what cannot run and jumps to what follows them, but leave something of every run of a
    /// source line (`lines`).
    fn prune(&mut self, live: &[bool], lines: &[(u32, u32)]) {
        // A forward jump is redundant if its target comes no later
        // than the next surviving instruction. Many switch arms can
        // share one exit, so never rescan the suffix of removed jumps.
        let mut next = self.items.len();
        for (n, it) in self.items.iter_mut().enumerate().rev() {
            if !live[n] {
                it.act = Act::Drop;
                continue;
            }
            let target = match it.act {
                Act::Drop => continue,
                Act::Jump(t) => Some(t),
                Act::Keep if matches!(it.i.op(), Some(Op::Jump | Op::JumpX)) => it.i.target(it.pc),
                _ => None,
            };
            if let Some(t) = target {
                let to = self.at[t] as usize;
                if n < to && to <= next {
                    it.act = Act::Drop;
                    continue;
                }
            }
            next = n;
        }
        // Languages rely on nothing branching to pc 0.
        if next < self.items.len() && self.items[1..next + 1].iter().any(|it| self.target[it.pc]) {
            self.items[0].act = Act::Nop;
        }
        // Source runs and items both follow bytecode order.
        let mut last = 0;
        for (k, &(start, _)) in lines.iter().enumerate() {
            let end = lines.get(k + 1).map_or(self.code.len(), |l| l.0 as usize);
            while last < self.items.len() && self.items[last].pc < start as usize {
                last += 1;
            }
            let first = last;
            while last < self.items.len() && self.items[last].pc < end {
                last += 1;
            }
            if self.items[first..last].iter().all(|it| matches!(it.act, Act::Drop)) {
                if let Some(n) = (first..last).find(|&n| live[n]) {
                    self.items[n].act = Act::Nop;
                }
            }
        }
    }

    /// The new code, and where everything went.
    fn emit(mut self) -> Option<(Vec<u32>, Moved)> {
        let n = self.code.len();
        let mut moved = Moved { to: vec![0; n + 1], kept: vec![false; n] };
        let mut len = 0;
        for it in &self.items {
            let (words, kept) = match it.act {
                Act::Keep => (it.len, true),
                Act::K(..) => (1, true),
                Act::Drop => (0, false),
                _ => (1, false),
            };
            for w in 0..it.len {
                moved.to[it.pc + w] = (len + w.min(words)) as u32;
                moved.kept[it.pc + w] = kept;
            }
            len += words;
        }
        moved.to[n] = len as u32;
        let mut code: Vec<u32> = Vec::with_capacity(len);
        for it in std::mem::take(&mut self.items) {
            let pc = code.len();
            let a = it.i.a() as u8;
            match it.act {
                Act::Drop => {}
                Act::Nop => code.push(Op::Nop as u32),
                Act::K(op, k) => code.push(insn::abc(op as u8, a, it.i.b() as u8, k)),
                Act::Load(v) => code.push(self.load(a, v)?),
                Act::Jump(t) => {
                    let d = moved.to(t) as i64 - (pc + 1) as i64;
                    let op = if d < 0 { Op::JumpBack } else { Op::Jump };
                    code.push(insn::ad(op as u8, 0, i16::try_from(d).ok()?));
                }
                Act::Keep => {
                    code.push(it.i.word);
                    code.extend_from_slice(&self.code[it.pc + 1..it.pc + it.len]);
                    if let Some(t) = it.i.target(it.pc) {
                        code[pc] = branch(&it.i, moved.to(t) as i64 - (pc + it.i.len as usize) as i64)?;
                        if it.len > 1 {
                            code[pc + 1] = it.i.aux;
                        }
                    } else if let Some(k) = it.i.is_ext().then(|| L::ext_target_aux(&it.i)).flatten() {
                        code[pc + k] = moved.to(code[pc + k] as usize) as u32;
                    }
                }
            }
        }
        Some((code, moved))
    }

    /// The instruction loading `v` into `R(a)`.
    fn load(&mut self, a: u8, v: L::Value) -> Option<u32> {
        if L::HAS_INT {
            if let Some(d) = L::int(&v).and_then(|i| i16::try_from(i).ok()) {
                return Some(insn::ad(Op::LoadInt as u8, a, d));
            }
        }
        // SAFETY: the tag of a value is its first byte.
        let tag = unsafe { *std::ptr::from_ref(&v).cast::<u8>() };
        if tag == <L::Value as VmValue>::BOOL_TAG {
            if let Some(b) = L::truthy(&v) {
                return Some(insn::abc(Op::LoadBool as u8, a, b as u8, 0));
            }
        }
        let k = i16::try_from(self.consts.len()).ok()?;
        self.consts.push(v);
        Some(insn::ad(Op::LoadK as u8, a, k))
    }
}

/// Branch `i` with offset `d`.
pub(super) fn branch(i: &Insn, d: i64) -> Option<u32> {
    let op = i.op()?;
    Some(match op {
        Op::LoadBool => insn::abc(op as u8, i.a() as u8, i.b() as u8, u8::try_from(d).ok()?),
        _ if op.info().format == Format::E => insn::e(op as u8, i32::try_from(d).ok()?),
        _ => insn::ad(op as u8, i.a() as u8, i16::try_from(d).ok()?),
    })
}

impl<L: Lang> Builder<L> {
    /// Fold constants when the prototype is built (see [`Fold`]).
    pub fn fold(&mut self, f: Fold) -> &mut Self {
        self.fold = Some((f, Copies::Off));
        self
    }

    /// Also forward single-use copies straight into core instructions. The
    /// front end guarantees that a register cannot change externally across
    /// adjacent copies and constant loads on the same source line, and that
    /// temporaries have no observable lifetime outside their explicit uses.
    pub fn fold_with_copies(&mut self, f: Fold) -> &mut Self {
        self.fold = Some((f, Copies::Adjacent));
        self
    }

    /// Like [`Self::fold_with_copies`], but also forward across arithmetic
    /// and field reads and into two uses. The frontend guarantees that even
    /// a user-defined getter or conversion cannot write this frame's slots
    /// except through the instruction's explicit destinations. For an
    /// extension reporting only an output via [`Lang::fold_uses`], that
    /// output must be its only write, including to a local.
    pub fn fold_with_private_locals(&mut self, f: Fold) -> &mut Self {
        self.fold = Some((f, Copies::Private));
        self
    }

    /// Whether some operation could have a constant operand to fold: an overestimate, so that
    /// other code costs one walk.
    fn foldable(&self, temps: usize, copies: bool) -> bool {
        // A register once loaded keeps its mark: it may hold the constant on another path.
        let mut loaded = [false; 256];
        let mut pc = 0;
        while let Some(i) = decode::<L>(&self.code, pc) {
            let (a, b, c) = (i.a(), i.b(), i.c());
            pc += i.len as usize;
            let Some(op) = i.op() else {
                let mut regs = L::fold_uses(&i)
                    .into_iter()
                    .flat_map(|u| u.reads)
                    .flat_map(|(first, n)| first as usize..first as usize + n as usize)
                    .peekable();
                if regs.peek().is_some() && regs.all(|r| loaded.get(r) == Some(&true)) {
                    return true;
                }
                continue;
            };
            let op = op.untyped();
            let hit = match op {
                Op::LoadK | Op::LoadKX | Op::LoadInt | Op::LoadBool => {
                    loaded[a] |= a >= temps;
                    false
                }
                Op::Move => {
                    loaded[a] |= a >= temps && loaded[b];
                    copies && (a >= temps || b >= temps)
                }
                Op::JumpIf | Op::JumpIfNot | Op::JumpIfNil => loaded[a],
                Op::JumpIfEq | Op::JumpIfNe | Op::JumpIfLt | Op::JumpIfLe | Op::JumpIfGt | Op::JumpIfGe => {
                    loaded[a] && loaded[(i.aux & 0xff) as usize]
                }
                Op::Neg | Op::Not => loaded[b],
                Op::Eq | Op::Ne | Op::Lt | Op::Le | Op::Gt | Op::Ge => loaded[b] && loaded[c],
                _ if takes_k(op) => loaded[b],
                _ => ArithOp::of(op).is_some() && loaded[c],
            };
            if hit {
                return true;
            }
            if op == Op::NewClosure {
                pc += self.protos.get(i.du()).map_or(0, |p| p.nupvals as usize);
            }
        }
        false
    }

    /// Run the pass. Code it cannot follow stays as it is, for the verifier to judge.
    pub(super) fn run_fold(&mut self, data: &mut L::ProtoData) {
        let Some((f, copies)) = self.fold.take() else { return };
        let consts = self.consts.len();
        if self.foldable(f.temps, copies != Copies::Off) && self.fold_with(&f, data, copies).is_none() {
            self.consts.truncate(consts);
        }
    }

    fn fold_with(&mut self, f: &Fold, data: &mut L::ProtoData, copies: Copies) -> Option<()> {
        let n = self.code.len();
        let mut items = Vec::new();
        let mut at = vec![u32::MAX; n + 1];
        let mut pc = 0;
        while pc < n {
            let i = decode::<L>(&self.code, pc)?;
            let mut len = i.len as usize;
            match i.op() {
                Some(Op::NewClosure) => len += self.protos.get(i.du())?.nupvals as usize,
                Some(Op::LoadK) if i.du() >= self.consts.len() => return None,
                Some(Op::LoadKX) if i.aux as usize >= self.consts.len() => return None,
                Some(op) if takes_k(op) && i.c() >= self.consts.len() => return None,
                _ => {}
            }
            at[pc] = items.len() as u32;
            items.push(Item { pc, i, len, act: Act::Keep });
            pc += len;
        }
        if pc != n {
            return None;
        }
        at[n] = items.len() as u32;
        let mut target = vec![false; n + 1];
        let mut handlers = Vec::new();
        let mut arrive = |pc: usize| -> Option<usize> {
            let k = *at.get(pc)?;
            target[pc] = true;
            (k != u32::MAX).then_some(k as usize)
        };
        for &e in &f.entries {
            arrive(e)?;
        }
        let mut protected_from = items.len();
        for (index, it) in items.iter().enumerate() {
            match it.i.op() {
                None => {
                    if let Some(t) = ext_target::<L>(&it.i) {
                        arrive(t)?;
                    }
                }
                Some(Op::LoadBool) if it.i.c() == 0 => {}
                Some(op) if op.has(flags::JUMP) => {
                    let to = arrive(it.i.target(it.pc)?)?;
                    if op == Op::PushHandler {
                        protected_from = protected_from.min(index);
                        handlers.push(Catch { entry: to, slot: it.i.a() });
                    }
                }
                _ => {}
            }
        }

        // A catch late in a function need not disable folding in an
        // earlier loop. Include every side entry and close the suffix
        // under backwards edges. Scanning in reverse visits newly added
        // items too, even when several jumps lead back into the prefix.
        if !handlers.is_empty() {
            for &pc in &f.entries {
                protected_from = protected_from.min(at[pc] as usize);
            }
            for (index, it) in items.iter().enumerate().rev() {
                if index < protected_from {
                    break;
                }
                successors::<L>(it, |pc| protected_from = protected_from.min(at[pc] as usize));
            }
        }
        let mut w = Folder::<L> { code: &self.code, consts: &mut self.consts, items, at, target, protected_from };
        let (mut used, moves) = w.rewrite(f.temps);
        // The last first: a load that is gone reads nothing.
        while let Some(n) = used.pop() {
            if matches!(w.items[n].act, Act::Drop) || !w.dead(n, &handlers) {
                continue;
            }
            w.items[n].act = Act::Drop;
            if let Ok(m) = moves.binary_search_by_key(&n, |m| m.0) {
                used.push(moves[m].1);
            }
        }
        if copies != Copies::Off {
            w.forward_copies(f.temps, &handlers, &self.lines, copies);
            w.coalesce_results(f.temps, &self.lines);
        }
        if w.items.iter().all(|it| matches!(it.act, Act::Keep)) {
            return None;
        }
        let live = w.reachable(&f.entries);
        w.prune(&live, &self.lines);
        let (code, moved) = w.emit()?;

        self.code = code;
        self.remap_lines(&moved.to);
        L::fold_moved(data, &moved);
        Some(())
    }

    pub(super) fn remap_lines(&mut self, to: &[u32]) {
        let n = to.len() - 1;
        let mut lines: Vec<(u32, u32)> = Vec::with_capacity(self.lines.len());
        for &(pc, line) in &self.lines {
            let pc = to[(pc as usize).min(n)];
            if lines.last().is_some_and(|l| l.0 == pc) {
                lines.pop();
            }
            if pc < to[n] && lines.last().is_none_or(|l| l.1 != line) {
                lines.push((pc, line));
            }
        }
        self.lines = lines;
        for l in &mut self.locals {
            l.start = to[(l.start as usize).min(n)];
            l.end = to[(l.end as usize).min(n)];
        }
    }
}
