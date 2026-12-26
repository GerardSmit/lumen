//! Run a private value cursor in registers while the body consists solely
//! of checked numeric work. A miss resumes Next at the first unconsumed
//! position. All potentially failing work precedes the first store of a step.
use super::{abi, emit, twin, Arg, BinaryOp, Block, BTreeMap, BTreeSet, CmpOp, Const, IntCC, Kind, Lower, MemKind, Node, Op, Type, Typed, Value};
use super::super::{check_store, store_bits};
use super::super::super::super::{exhausted_items, item_view};
use crate::ir::{self, Compare, Operand};
use lumen_codegen::{ConvOp, FunctionBuilder};
use std::mem::offset_of;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Owner { Slot(u32), Capture(u32) }

#[derive(Clone)]
enum Term {
    Number(Arg),
    Borrow(Owner),
    Text(Vec<u8>),
    Truth(bool),
    Empty,
}

#[derive(Clone, Copy)]
enum Step {
    Math(BinaryOp, Arg, Arg),
    Read(Owner, Arg),
    Skip(CmpOp, Arg, Arg, bool),
}

#[derive(Default)]
struct Iteration {
    regs: BTreeMap<u32, Term>,
    inputs: BTreeSet<u32>,
    views: BTreeMap<Owner, bool>,
    before_skip: BTreeSet<u32>,
    steps: Vec<Step>,
    stores: Vec<(Owner, Arg, Arg)>,
    carry: Option<(u32, Arg)>,
}

impl Iteration {
    // Only the subscript and the length are invariant. A store through
    // this or any overlapping view can change the value at that index.
    fn invariant_keys(&self) -> impl Iterator<Item = (Owner, u32)> + '_ {
        let reads = self.steps.iter().filter_map(|&step| match step {
            Step::Read(on, key) => Some((on, key)),
            _ => None,
        });
        let stores = self.stores.iter().map(|&(on, key, _)| (on, key));
        reads.chain(stores).filter_map(move |(on, key)| match key {
            Arg::Input(r) if !self.carry.is_some_and(|(c, _)| c == r) => Some((on, r)),
            _ => None,
        })
    }

    fn number(&mut self, r: usize) -> Option<Arg> {
        let r = r as u32;
        match self.regs.get(&r) {
            Some(Term::Number(a)) => Some(*a),
            None => { self.inputs.insert(r); Some(Arg::Input(r)) }
            _ => None,
        }
    }

    fn owner(&mut self, r: usize, write: bool) -> Option<Owner> {
        let owner = match self.regs.get(&(r as u32)) {
            Some(Term::Borrow(owner)) => *owner,
            None => Owner::Slot(r as u32),
            _ => return None,
        };
        *self.views.entry(owner).or_default() |= write;
        Some(owner)
    }

    fn result(&mut self, step: Step) -> Term {
        self.steps.push(step);
        // Result zero is the current item.
        Term::Number(Arg::Result(self.steps.len()))
    }

    // A skip may leave a cleanup scope but cannot run its error handler
    // or bypass any observable instruction on its way back to Next.
    fn latch(f: &ir::Function, t: &Typed, mut at: Node, end: usize, head: Node) -> Option<()> {
        while at.1 <= end {
            let out = t.nodes.get(&at)?.0;
            let pc = at.1;
            let next = match f.code.get(pc)?.op {
                Op::Nop | Op::Reached | Op::Leave => pc + 1,
                Op::Jump { to } if pc == end => return ((out, to) == head && t.clean.entering(pc, to).is_none()).then_some(()),
                Op::Jump { to } if to > pc => to,
                _ => return None,
            };
            if t.clean.entering(pc, next).is_some() { return None; }
            at = (out, next);
        }
        None
    }

    /// The failed Next writes its outputs and closes the cursor. Only
    /// skip that instruction when no other temporary is live on exit.
    fn exit(&self, t: &Typed, node: Node, end: usize, dst: u32, it: u32, has: u32) -> Option<super::super::super::Regs> {
        let next = (node.0, end + 1);
        let live = t.live.get(&next.1)?;
        if !t.states.contains_key(&next) || t.clean.entering(node.1 + 1, next.1).is_some()
            || t.nodes.get(&node)?.0 != node.0 || t.nodes.get(&(node.0, node.1 + 1))?.0 != node.0 { return None; }
        let mut regs = t.states.get(&node)?.clone();
        for &r in self.regs.keys() {
            if self.carry.is_some_and(|(c, _)| c == r) { continue; }
            if r != dst && r != has && live.contains(&r) { return None; }
            regs.remove(&r);
        }
        regs.remove(&it);
        Some(regs)
    }

    fn find(f: &ir::Function, t: &Typed, node: Node, end: usize, number_name: Option<&[u8]>) -> Option<Self> {
        let (mut state, head) = node;
        let rules = t.policy_at(head).rules;
        if !t.policy.packed || rules.index() != crate::aot_abi::ZERO_BASED || !rules.has(abi::Rules::DOUBLE_NUMBERS)
            || rules.has(abi::Rules::FIELD_ROLES) || !t.nodes.get(&node)?.1.is_empty()
            || end < head + 2 || end - head > 64 || (head..=end).any(|at| t.policy_at(at).rules != rules)
            || t.clean.entering(head, head + 1).is_some() || t.clean.entering(head + 1, head + 2).is_some() {
            return None;
        }
        let Op::Next { dst, iterator, has } = f.code.get(head)?.op else { return None };
        if dst == has || dst == iterator || has == iterator || !matches!(f.code.get(head + 1)?.op,
            Op::Branch { test, when: false, to } if test == has && to == end + 1) { return None; }
        let mut p = Self::default();
        p.regs.insert(dst as u32, Term::Number(Arg::Result(0)));
        p.regs.insert(has as u32, Term::Empty);
        let mut pc = head + 2;
        while pc < end {
            let out = t.nodes.get(&(state, pc))?.0;
            let op = &f.code.get(pc)?.op;
            let mut next = pc + 1;
            let assignment = match *op {
                Op::Nop | Op::Reached | Op::Leave => None,
                Op::Enter { cleanup: true, handler, .. } if state == node.0 && handler > pc && handler <= end => None,
                Op::Jump { to } if to > pc && to <= end => { next = to; None }
                Op::Const { dst, value: Const::Num(x) } => Some((dst, Term::Number(Arg::Literal(x)))),
                Op::Const { dst, value: Const::Text(ref s) } if s.is_ascii() && s.len() <= abi::SHORT_BYTES =>
                    Some((dst, Term::Text(s.clone()))),
                Op::Const { dst, value: Const::Nil } | Op::Release { src: dst } => Some((dst, Term::Empty)),
                Op::Clear { first, count } if count <= 32 => {
                    if !super::unnamed_range(f, first as u32, (first + count) as u32) { return None; }
                    for r in first..first + count { p.regs.insert(r as u32, Term::Empty); }
                    None
                }
                Op::Copy { dst, src } => {
                    let term = match p.regs.get(&(src as u32)) {
                        Some(term) => term.clone(),
                        None => Term::Number(p.number(src)?),
                    };
                    Some((dst, term))
                }
                Op::GetCapturedCell { dst, index } if index < f.captures => {
                    let owner = Owner::Capture(index as u32);
                    // Even an unused capture must be initialized and readable.
                    p.views.entry(owner).or_default();
                    Some((dst, Term::Borrow(owner)))
                }
                Op::GetStatic { dst, index, .. } => {
                    let owner = Owner::Capture((index | crate::ir::STATIC) as u32);
                    p.views.entry(owner).or_default();
                    Some((dst, Term::Borrow(owner)))
                }
                Op::GetIndex { dst, on, key } if p.stores.is_empty() => {
                    let (owner, key) = (p.owner(on, false)?, p.number(key)?);
                    Some((dst, p.result(Step::Read(owner, key))))
                }
                Op::SetIndex { on, key, src } if p.stores.len() < 2 => {
                    let (owner, key, value) = (p.owner(on, true)?, p.number(key)?, p.number(src)?);
                    p.stores.push((owner, key, value));
                    None
                }
                Op::Binary { dst, op, lhs, ref rhs, in_place: false } => {
                    let x = p.number(lhs)?;
                    let y = match *rhs {
                        Operand::Reg(r) => p.number(r)?,
                        Operand::Const(Const::Num(y)) => Arg::Literal(y),
                        _ => return None,
                    };
                    if twin::arith_kind(rules, op, Kind::Num, Kind::Num) != Some(Kind::Num) { return None; }
                    let op = emit::float_op(op.number()?)?;
                    if op == BinaryOp::Fdiv && (!rules.has(abi::Rules::TRUE_DIVISION)
                        || rules.has(abi::Rules::ZERO_DIVISION_THROWS)) { return None; }
                    Some((dst, p.result(Step::Math(op, x, y))))
                }
                Op::Increment { dst, src, by } => {
                    let x = p.number(src)?;
                    Some((dst, p.result(Step::Math(BinaryOp::Fadd, x, Arg::Literal(crate::ir::float_step(by))))))
                }
                Op::Library { dst, id: abi::Intrinsic::TypeName, ref args } if args.len() == 1 => {
                    p.number(args[0])?;
                    let name = number_name?;
                    if !name.is_ascii() || name.len() > abi::SHORT_BYTES { return None; }
                    Some((dst, Term::Text(name.to_vec())))
                }
                Op::IsKind { dst, src, kinds, negate } => {
                    p.number(src)?;
                    Some((dst, Term::Truth(kinds.has(abi::ON_NUMBER) != negate)))
                }
                Op::Branch { test, when, to } if to > pc && to <= end => {
                    let Some(Term::Truth(is)) = p.regs.get(&(test as u32)) else { return None };
                    if *is == when { next = to; }
                    None
                }
                Op::BranchCompare { op, lhs, rhs, when, to } if to > pc && to <= end => {
                    if let (Compare::Strict, Some(Term::Text(x)), Some(Term::Text(y))) =
                        (op, p.regs.get(&(lhs as u32)), p.regs.get(&(rhs as u32))) {
                        // Only the guarded primitive spelling and literal bytes
                        // participate. No assumption about a frontend's names.
                        if (x == y) == when { next = to; }
                    } else {
                        if !p.stores.is_empty() { return None; }
                        if t.clean.entering(pc, to).is_some() { return None; }
                        Self::latch(f, t, (out, to), end, node)?;
                        let (x, y) = (p.number(lhs)?, p.number(rhs)?);
                        p.before_skip.extend(p.regs.keys().copied());
                        p.steps.push(Step::Skip(op.number()?, x, y, when));
                    }
                    None
                }
                _ => return None,
            };
            if let Some((r, term)) = assignment {
                let r = r as u32;
                // free_at checks the current scope only. A later debugger
                // local still needs the actual NIL of a bypassed definition.
                if matches!(term, Term::Empty) && !super::unnamed_range(f, r, r + 1) { return None; }
                p.regs.insert(r, term);
            }
            if t.clean.entering(pc, next).is_some() { return None; }
            state = out;
            pc = next;
        }
        Self::latch(f, t, (state, pc), end, node)?;
        if p.regs.contains_key(&(iterator as u32)) || p.views.len() > 4 || p.steps.len() > 20
            || p.steps.iter().filter(|s| matches!(s, Step::Read(..))).count() > 4 { return None; }
        let live = t.live.get(&head)?;
        let known = t.states.get(&node)?;
        for (&r, term) in &p.regs {
            if !live.contains(&r) { continue; }
            // A skipped step keeps the old value. A miss always retries
            // with the carry as it was before the current step.
            if p.before_skip.contains(&r) || p.carry.is_some() { return None; }
            let Term::Number(a) = term else { return None };
            p.carry = Some((r, *a));
            p.inputs.insert(r);
        }
        if p.stores.is_empty() && p.carry.is_none() { return None; }
        // Never consult a stale frame word for an unboxed input of another
        // width, nor borrow through a register the loop can overwrite.
        if p.inputs.iter().any(|r| !live.contains(r) || known.get(r).is_some_and(|k| *k != Kind::Num)) { return None; }
        for owner in p.views.keys() {
            if let Owner::Slot(r) = owner {
                if !live.contains(r) || p.regs.contains_key(r) || known.get(r).is_some_and(|k| k.ty().is_some()) { return None; }
            }
        }
        Some(p)
    }
}

fn checked_index(seen: &[(Arg, Value, Value)], key: Arg) -> Option<Value> {
    seen.iter().find(|&&(k, _, _)| k == key).map(|&(_, i, _)| i)
}

fn item_index(b: &mut FunctionBuilder<'_>, seen: &mut Vec<(Arg, Value, Value)>, key: Arg, value: Value, count: Value, miss: Block) -> Value {
    let index = checked_index(seen, key).unwrap_or_else(|| b.index_from_f64(value, Type::I64, miss));
    if !seen.iter().any(|&(_, i, n)| i == index && n == count) {
        b.guard_in_bounds(index, count, miss);
        seen.push((key, index, count));
    }
    index
}

struct Write {
    base: Value,
    index: Value,
    number: Value,
    // The value itself can also be a previously checked array key.
    exact: Option<Value>,
}

/// Precompute every conversion and address. The commit itself consists
/// of only the ordered stores, even if two views overlap.
fn commit_group(b: &mut FunctionBuilder<'_>, mem: MemKind, pending: &[Write]) {
    let prepared: Vec<_> = pending.iter().map(|w| {
        let address = b.scaled_addr(w.base, w.index, i64::from(mem.bytes()));
        // item_index proved the exact I64. Its low bits already implement
        // lenient integer conversion. Floating stores must retain -0.
        let bits = match w.exact {
            Some(i) if mem.ty() == Type::I32 => b.convert(ConvOp::Wrap, Type::I32, i),
            _ => store_bits(b, mem, w.number),
        };
        (address, bits)
    }).collect();
    for (address, bits) in prepared { b.store(mem, address, bits, 0); }
}

impl Lower<'_, '_, '_> {
    /// Borrow the current private cursor. The owner is never overwritten by
    /// the region. Only a precise word count can certify exhaustion.
    /// A partial prefix and a packed cursor still go through Next.
    fn item_span(&mut self, it: u32, scalar: Block) -> (Value, Value, Value, Value) {
        let view = item_view(&mut self.b, self.base, it, scalar);
        self.even(view, true, scalar);
        let (words, ready) = (self.b.create_block(), self.b.create_block());
        let data = self.b.append_block_param(ready, Type::I64);
        let count = self.b.append_block_param(ready, Type::I64);
        let kind = self.b.append_block_param(ready, Type::I32);
        let complete = self.b.append_block_param(ready, Type::I32);
        self.check_packed(view, words);
        let (start, n, k) = self.scan_span(view, scalar);
        let unknown = self.int(0);
        self.b.jump(ready, &[start, n, k, unknown]);
        self.b.switch_to_block(words);
        let n = self.b.load(MemKind::I64U32, view, offset_of!(abi::Direct, readable) as i32);
        let start = self.b.load(MemKind::I64, view, offset_of!(abi::Direct, data) as i32);
        // No validated packed kind uses this sentinel.
        let word = self.int(u32::MAX);
        let ended = exhausted_items(&mut self.b, view, n);
        self.b.jump(ready, &[start, n, word, ended]);
        self.b.switch_to_block(ready);
        (data, count, kind, complete)
    }

    fn item_number(&mut self, data: Value, kind: Value, pos: Value, miss: Block) -> Value {
        let (packed, ready) = (self.b.create_block(), self.b.create_block());
        let number = self.b.append_block_param(ready, Type::F64);
        let word = self.int(u32::MAX);
        let ordinary = self.b.icmp(IntCC::Eq, kind, word);
        self.check(ordinary, packed);
        let address = self.b.scaled_addr(data, pos, i64::from(abi::WORD_BYTES));
        // Holes and every other tag retry at the original position.
        let v = self.numeric_word(address, miss);
        self.b.jump(ready, &[v]);
        self.b.switch_to_block(packed);
        let v = self.scan_number(data, kind, pos, miss);
        self.b.jump(ready, &[v]);
        self.b.switch_to_block(ready);
        number
    }

    pub(super) fn iteration(&mut self, t: &Typed, node: Node, end: usize) -> Result<(), String> {
        let Some(prev) = node.1.checked_sub(1) else { return Ok(()) };
        let Op::Iterate { dst, over, .. } = self.f.code[prev].op else { return Ok(()) };
        let it = dst as u32;
        if self.iterators.get(&prev) != Some(&it) || !t.policy_at(prev).rules.item_values(over as u32)
            || !matches!(self.f.code[node.1].op, Op::Next { iterator, .. } if iterator == dst)
            || self.f.code[..node.1].iter().any(|i| i.op.target() == Some(node.1)) { return Ok(()); }
        let Some(&at) = self.ranges.get(&it) else { return Ok(()) };
        let names = &self.build.ir.library.kinds;
        let name = abi::declared_type_name(abi::ON_NUMBER, abi::NUM, |kind| {
            names.iter().find(|(k, _)| *k == kind).map(|(_, text)| text.as_bytes())
        });
        let Some(p) = Iteration::find(self.f, t, node, end, name) else { return Ok(()) };
        if p.regs.keys().any(|&r| !p.carry.is_some_and(|(c, _)| c == r) && !self.ends.free_at(node.1, r as usize)) {
            return Ok(());
        }
        let scalar = self.b.create_block();
        // A dead word can still own the last reference. Never skip its
        // release or invoke a service while holding borrowed pointers.
        let check = p.regs.keys().copied().filter(|&r| !t.clean.at(node.1, r as usize));
        let counted = self.any_counted(check);
        let clean = self.b.unary(lumen_codegen::UnaryOp::Eqz, counted);
        self.check(clean, scalar);
        let tag = self.b.load(MemKind::I32, self.base, (at * abi::WORD_BYTES + abi::TAG_OFFSET) as i32);
        let int = self.int(abi::INT);
        let saved = self.b.icmp(IntCC::Eq, tag, int);
        self.check(saved, scalar);
        let start = self.bits(MemKind::I64, at);
        let (data, count, item_kind, complete) = self.item_span(it, scalar);
        self.b.guard_in_bounds(start, count, scalar);
        let cap = self.b.iconst(Type::I64, 1 << 32);
        self.b.guard_in_bounds(count, cap, scalar);

        let mut inputs = BTreeMap::new();
        let empty = BTreeMap::new();
        for &r in &p.inputs {
            inputs.insert(r, self.argument(t, node, Arg::Input(r), &empty, scalar)?);
        }
        let mut spans = BTreeMap::new();
        let mut store_kind = None;
        for (&owner, &write) in &p.views {
            let view = match owner {
                Owner::Slot(r) => self.packed_parameter(r, scalar),
                Owner::Capture(index) => {
                    let cell = self.captured_cell(index, scalar);
                    let tag = self.b.load(MemKind::I32, cell, abi::TAG_OFFSET as i32);
                    let reference = self.int(abi::REF);
                    let held = self.b.icmp(IntCC::Eq, tag, reference);
                    self.check(held, scalar);
                    let handle = self.b.load(MemKind::I64, cell, abi::BITS_OFFSET as i32);
                    let view = self.b.load(MemKind::I64, handle, abi::VIEW_OFFSET as i32);
                    self.even(view, true, scalar);
                    self.check_packed(view, scalar);
                    view
                }
            };
            let span = self.scan_span(view, scalar);
            self.b.guard_in_bounds(span.1, cap, scalar);
            if write {
                check_store(&mut self.b, view, span.2, scalar);
                if let Some(first) = store_kind {
                    // One dispatch covers all writes. Never branch back to
                    // the scalar path between two committed stores.
                    let same = self.b.icmp(IntCC::Eq, first, span.2);
                    self.check(same, scalar);
                }
                store_kind = Some(span.2);
            }
            spans.insert(owner, span);
        }

        // An invalid input key on a conditional path declines the region
        // before any effect. Scalar execution still decides whether to use it.
        let mut indices = Vec::new();
        for (on, r) in p.invariant_keys() {
            item_index(&mut self.b, &mut indices, Arg::Input(r), inputs[&r], spans[&on].1, scalar);
        }
        let [body, advance, miss, done] = std::array::from_fn(|_| self.b.create_block());
        let pos = self.b.append_block_param(body, Type::I64);
        let stop = self.b.append_block_param(done, Type::I64);
        let mut initial = vec![start];
        let mut old = Vec::new();
        let mut carried = None;
        if let Some((r, _)) = p.carry {
            initial.push(inputs[&r]);
            let current = self.b.append_block_param(body, Type::F64);
            old.push(current);
            inputs.insert(r, current);
            let updated = self.b.append_block_param(advance, Type::F64);
            let result = self.b.append_block_param(done, Type::F64);
            carried = Some((r, updated, result));
        }
        self.b.jump(body, &initial);
        self.b.switch_to_block(body);
        let mut values = vec![self.item_number(data, item_kind, pos, miss)];
        let arg = |l: &mut Self, values: &[Value], a: Arg| match a {
            Arg::Input(r) => inputs[&r],
            Arg::Result(i) => values[i],
            Arg::Literal(v) => l.b.f64const(v),
        };
        for &step in &p.steps {
            let v = match step {
                Step::Math(op, x, y) => {
                    let (x, y) = (arg(self, &values, x), arg(self, &values, y));
                    self.b.binary(op, x, y)
                }
                Step::Read(on, key) => {
                    let (base, n, kind) = spans[&on];
                    let raw = arg(self, &values, key);
                    let i = item_index(&mut self.b, &mut indices, key, raw, n, miss);
                    self.scan_number(base, kind, i, miss)
                }
                Step::Skip(op, x, y, when) => {
                    let (x, y) = (arg(self, &values, x), arg(self, &values, y));
                    let test = emit::compare(&mut self.b, op, x, y);
                    let next = self.b.create_block();
                    if when { self.b.brif(test, advance, &old, next, &[]); }
                    else { self.b.brif(test, next, &[], advance, &old); }
                    self.b.switch_to_block(next);
                    test
                }
            };
            values.push(v);
        }
        let mut pending = Vec::new();
        for &(on, key, value) in &p.stores {
            let (base, n, _) = spans[&on];
            let raw = arg(self, &values, key);
            let i = item_index(&mut self.b, &mut indices, key, raw, n, miss);
            pending.push(Write {
                base, index: i, number: arg(self, &values, value), exact: checked_index(&indices, value),
            });
        }
        let update: Vec<Value> = p.carry.map(|(_, a)| arg(self, &values, a)).into_iter().collect();
        if let Some(kind) = store_kind {
            self.store_kinds(kind, miss, |l, mem| {
                commit_group(&mut l.b, mem, &pending);
                l.b.jump(advance, &update);
            });
        } else { self.b.jump(advance, &update); }

        self.b.switch_to_block(advance);
        let one = self.b.iconst(Type::I64, 1);
        let next = self.b.binary(BinaryOp::Iadd, pos, one);
        let more = self.b.icmp(IntCC::Ult, next, count);
        let mut args = vec![next];
        if let Some((_, updated, _)) = carried { args.push(updated); }
        self.b.brif(more, body, &args, done, &args);
        self.b.switch_to_block(miss);
        let mut retry = vec![pos];
        retry.extend(old);
        self.b.jump(done, &retry);
        self.b.switch_to_block(done);
        self.b.store(MemKind::I64, self.base, stop, (at * abi::WORD_BYTES + abi::BITS_OFFSET) as i32);
        if let Some((r, _, result)) = carried {
            if t.states[&node].get(&r) == Some(&Kind::Num) {
                self.numbers(scalar)?.set(r, result, Type::F64);
            } else {
                // A comparison can borrow a double without promoting the
                // original slot. Our entry guard checked the actual NUM tag.
                let num = self.int(abi::NUM);
                self.put(r, num, MemKind::F64, result);
            }
        }
        if let Op::Next { dst, has, .. } = self.f.code[node.1].op {
            let (dst, has) = (dst as u32, has as u32);
            if let Some(regs) = p.exit(t, node, end, dst, it, has) {
                // A failed guard before any committed write leaves stop
                // pointing at the unconsumed item, even on the last step.
                let at_end = self.b.icmp(IntCC::Eq, stop, count);
                let closed = self.b.binary(BinaryOp::Band, complete, at_end);
                self.check(closed, scalar);
                self.finish_items(dst, it, has)?;
                let saved = std::mem::replace(&mut self.overlay()?.regs, regs);
                let out = self.reach(node.0, end + 1)?;
                self.overlay()?.regs = saved;
                self.b.jump(out, &[]);
                self.known.clear();
                self.b.switch_to_block(scalar);
                return Ok(());
            }
        }
        self.b.jump(scalar, &[]);
        self.b.switch_to_block(scalar);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::super::super::Policy;
    use lumen_codegen::{interp::{run, BufferEnv, Env}, Function, Signature};

    fn sample() -> (ir::Function, Typed, Node) {
        let ops = [
            Op::Iterate { dst: 5, src: 0, over: ir::Over::Values },
            Op::Next { dst: 6, iterator: 5, has: 7 },
            Op::Branch { test: 7, when: false, to: 19 },
            Op::Enter { handler: 16, value: 8, cleanup: true },
            Op::GetIndex { dst: 9, on: 1, key: 6 },
            Op::BranchCompare { op: Compare::Lt, lhs: 9, rhs: 2, when: true, to: 14 },
            Op::Binary { dst: 10, op: ir::Arith::Mul, lhs: 9, rhs: Operand::Const(Const::Num(2.5)), in_place: false },
            Op::SetIndex { on: 1, key: 6, src: 10 },
            Op::GetCapturedCell { dst: 9, index: 0 },
            Op::library(11, abi::Intrinsic::TypeName, [3]),
            Op::Const { dst: 12, value: Const::text("wide") },
            Op::BranchCompare { op: Compare::Strict, lhs: 11, rhs: 12, when: true, to: 13 },
            Op::Increment { dst: 3, src: 3, by: -1 },
            Op::SetIndex { on: 9, key: 3, src: 6 },
            Op::Leave,
            Op::Jump { to: 18 },
            Op::CloseIterator { iterator: 5, result: None },
            Op::Throw { value: 8, keeps_frames: true },
            Op::Jump { to: 1 },
            Op::Return { values: [3].into() },
        ];
        let f = ir::Function {
            params: 4, regs: 13, captures: 1,
            code: ops.into_iter().map(|op| ir::Inst { op, at: Default::default(), rules: None }).collect(),
            ..Default::default()
        };
        let flow = ir::Flow::of(&f).unwrap();
        let node = (flow.start(), 1);
        let t = Typed { counts: Default::default(), elements: Default::default(), expected: Default::default(), whole: Default::default(), loans: Default::default(), fields: Default::default(), shapes: Default::default(), straight: Default::default(), busy: Default::default(), lends: false, spans: Default::default(),
            acts: BTreeMap::new(), first: flow.start(), end: None,
            nodes: flow.nodes.iter().map(|&((state, pc), out)| {
                ((state, pc), (out, flow.handlers(state).iter().map(|h| h.at).collect()))
            }).collect(),
            states: BTreeMap::from([(node, BTreeMap::from([(5, Kind::Object)]))]),
            live: BTreeMap::from([(1, BTreeSet::from([1, 2, 3, 5, 8]))]),
            held: BTreeMap::new(), falls_back: BTreeSet::new(), special: BTreeMap::new(),
            policy: Policy { rules: abi::Rules::DOUBLE_NUMBERS, guess: Kind::Num, suspends: false, packed: true, expects: false },
            clean: Default::default(),
        };
        (f, t, node)
    }

    #[test]
    fn private_next_exit_requires_a_complete_typed_successor() {
        let (f, mut t, node) = sample();
        let p = Iteration::find(&f, &t, node, 18, Some(b"scalar")).unwrap();
        assert!(p.exit(&t, node, 18, 6, 5, 7).is_none());
        t.states.insert((node.0, 19), BTreeMap::new());
        t.states.get_mut(&node).unwrap().insert(3, Kind::Num);
        t.live.insert(19, BTreeSet::from([3, 5, 6, 7]));
        let carried = p.exit(&t, node, 18, 6, 5, 7).unwrap();
        assert_eq!(carried, BTreeMap::from([(3, Kind::Num)]));
        t.live.get_mut(&19).unwrap().insert(10);
        assert!(p.exit(&t, node, 18, 6, 5, 7).is_none());
    }

    #[test]
    fn private_next_tracks_the_carried_width_and_the_declared_type_spelling() {
        let (f, mut t, node) = sample();
        let find = |t: &Typed| Iteration::find(&f, t, node, 18, Some(b"scalar"));
        let p = find(&t).unwrap();
        assert_eq!(p.stores.len(), 2);
        assert!(p.inputs.contains(&3) && matches!(p.carry, Some((3, Arg::Result(_)))));
        assert!(matches!(p.stores[1], (Owner::Capture(0), _, Arg::Result(0))));
        assert!(Iteration::find(&f, &t, node, 18, None).is_none());
        let alternate = Iteration::find(&f, &t, node, 18, Some(b"wide")).unwrap();
        assert!(alternate.carry.is_none());
        t.states.get_mut(&node).unwrap().insert(3, Kind::Num);
        assert!(find(&t).is_some());
        t.states.get_mut(&node).unwrap().insert(3, Kind::Int);
        assert!(find(&t).is_none());
        t.states.get_mut(&node).unwrap().remove(&3);
        t.live.get_mut(&1).unwrap().insert(9);
        assert!(find(&t).is_none());
    }

    #[test]
    fn private_next_keeps_a_reset_for_a_future_debugger_scope() {
        let (mut f, t, node) = sample();
        let dst = f.regs;
        f.regs += 1;
        let find = |f: &ir::Function| Iteration::find(f, &t, node, 18, Some(b"scalar"));
        for op in [Op::Release { src: dst }, Op::Const { dst, value: Const::Nil }, Op::Clear { first: dst, count: 1 }] {
            f.code[12].op = op;
            f.locals.clear();
            assert!(find(&f).is_some());
            f.locals.push(ir::Local { name: "later".into(), reg: dst, from: 19, to: 20 });
            let ends = ir::live::Ends::of(&f);
            // Release reads the old word before resetting it. The two
            // pure writes do not need that word at loop entry.
            assert_eq!(ends.free_at(node.1, dst), !matches!(f.code[12].op, Op::Release { .. }));
            assert!(!ends.ends(12, dst));
            assert!(find(&f).is_none());
        }
    }

    #[test]
    fn private_next_refuses_partial_effects_and_escaping_control() {
        let (mut f, mut t, node) = sample();
        let find = |f: &ir::Function, t: &Typed| Iteration::find(f, t, node, 18, Some(b"scalar"));
        t.special.insert(7, abi::Rules::default());
        assert!(find(&f, &t).is_none());
        t.special.clear();
        let saved = f.code[5].op.clone();
        f.code[5].op = Op::BranchCompare { op: Compare::Ge, lhs: 9, rhs: 2, when: false, to: 13 };
        assert!(find(&f, &t).is_none());
        f.code[5].op = saved;
        for effect in [
            Op::GetIndex { dst: 9, on: 1, key: 6 },
            Op::Call { callee: 2, receiver: None, args: [6].into(), results: ir::Results::To { first: 9, count: 1 } },
            Op::BranchCompare { op: Compare::Eq, lhs: 3, rhs: 6, when: true, to: 14 },
            Op::SetCapturedCell { index: 0, src: 9 },
        ] {
            f.code[8].op = effect;
            assert!(find(&f, &t).is_none());
        }
    }

    #[test]
    fn private_next_hoists_only_immutable_input_keys() {
        let (mut f, t, node) = sample();
        let keys = |f: &ir::Function| Iteration::find(f, &t, node, 18, Some(b"scalar"))
            .unwrap().invariant_keys().collect::<Vec<_>>();
        // The original uses the current item and the updated carry.
        assert!(keys(&f).is_empty());
        f.code[4].op = Op::GetIndex { dst: 9, on: 1, key: 2 };
        f.code[7].op = Op::SetIndex { on: 1, key: 3, src: 10 };
        f.code[13].op = Op::SetIndex { on: 9, key: 2, src: 6 };
        // Input 2 needs separate bounds for both spans. Input 3 appears
        // before its update but changes on every committed iteration.
        assert_eq!(keys(&f), [(Owner::Slot(1), 2), (Owner::Capture(0), 2)]);
    }

    #[test]
    fn private_next_reuses_checked_keys_only_for_integer_stores() {
        use lumen_codegen::InstData;
        for mem in [MemKind::I32U8, MemKind::I32S16, MemKind::I32, MemKind::F32, MemKind::F64] {
            let mut f = Function::new("save_key", Signature::new(vec![Type::F64, Type::I64], vec![Type::I32]));
            let mut b = FunctionBuilder::new(&mut f);
            let entry = b.create_entry_block();
            let (x, count) = (b.block_params(entry)[0], b.block_params(entry)[1]);
            let miss = b.create_block();
            let (zero, max) = (b.iconst(Type::I64, 0), b.iconst(Type::I64, i64::from(u32::MAX)));
            let key = Arg::Result(1);
            let mut seen = Vec::new();
            let first = item_index(&mut b, &mut seen, key, x, max, miss);
            assert_eq!(item_index(&mut b, &mut seen, key, x, count, miss), first);
            assert_eq!(checked_index(&seen, key), Some(first));
            assert_eq!(checked_index(&seen, Arg::Input(1)), None);
            commit_group(&mut b, mem, &[Write { base: zero, index: zero, number: x, exact: checked_index(&seen, key) }]);
            let yes = b.iconst(Type::I32, 1);
            b.ret(&[yes]);
            b.switch_to_block(miss);
            let no = b.iconst(Type::I32, 0);
            b.ret(&[no]);
            b.finish();
            lumen_codegen::verify::verify(&f).unwrap();
            let conversions = f.insts.iter().filter(|i| matches!(i,
                InstData::Convert { op: ConvOp::ToSintAny | ConvOp::ToSintSat | ConvOp::ToSint | ConvOp::ToInt32Modulo, .. })).count();
            assert_eq!(conversions, 1);
            let mut env = BufferEnv { mem: vec![0x55; 8] };
            let initial = env.mem.clone();
            for bad in [2.0_f64, -1.0, 0.5, f64::NAN, f64::INFINITY] {
                assert_eq!(run(&f, &mut env, &[bad.to_bits(), 2]).unwrap(), [0]);
                assert_eq!(env.mem, initial);
            }
            for x in [-0.0_f64, 65_795.0, 4_294_967_294.0] {
                assert_eq!(run(&f, &mut env, &[x.to_bits(), u64::from(u32::MAX)]).unwrap(), [1]);
                let expected = match mem {
                    MemKind::F64 => x.to_bits(),
                    MemKind::F32 => u64::from((x as f32).to_bits()),
                    _ => (x as u64) & ((1u64 << (8 * mem.bytes())) - 1),
                };
                assert_eq!(env.load(0, mem.bytes()), expected);
            }
        }
    }

    #[test]
    fn private_next_checks_both_keys_before_committing_in_order() {
        let mut f = Function::new("ordered_pair", Signature::new(vec![Type::F64; 2], vec![Type::I32]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let (x, y) = (b.block_params(entry)[0], b.block_params(entry)[1]);
        let miss = b.create_block();
        let (base, count) = (b.iconst(Type::I64, 0), b.iconst(Type::I64, 3));
        let mut seen = Vec::new();
        let i = item_index(&mut b, &mut seen, Arg::Input(0), x, count, miss);
        let j = item_index(&mut b, &mut seen, Arg::Input(1), y, count, miss);
        let (first, last) = (b.f64const(11.0), b.f64const(23.0));
        commit_group(&mut b, MemKind::I32, &[
            Write { base, index: i, number: first, exact: None },
            Write { base, index: j, number: last, exact: None },
        ]);
        let yes = b.iconst(Type::I32, 1);
        b.ret(&[yes]);
        b.switch_to_block(miss);
        let no = b.iconst(Type::I32, 0);
        b.ret(&[no]);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let mut env = BufferEnv { mem: vec![0x55; 12] };
        let initial = env.mem.clone();
        for bad in [-1.0, 3.0, 1.5, f64::NAN, f64::INFINITY] {
            assert_eq!(run(&f, &mut env, &[1.0_f64.to_bits(), bad.to_bits()]).unwrap(), [0]);
            assert_eq!(env.mem, initial);
        }
        assert_eq!(run(&f, &mut env, &[(-0.0_f64).to_bits(), 0]).unwrap(), [1]);
        assert_eq!(env.load(0, 4), 23);
        assert_eq!(run(&f, &mut env, &[2.0_f64.to_bits(), 1.0_f64.to_bits()]).unwrap(), [1]);
        assert_eq!((env.load(8, 4), env.load(4, 4)), (11, 23));
    }
}
