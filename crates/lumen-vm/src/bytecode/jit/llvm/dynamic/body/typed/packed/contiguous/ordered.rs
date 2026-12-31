//! Scalar version for loops with dependent reads and one commit point.
//! Every speculative read is checked. Both arms of a choice must be
//! pure, and a miss retries just the current iteration, before its store.
use super::*;
use super::super::{check_store, store_bits};
use crate::ir;
use abi::Intrinsic;

#[derive(Clone, Copy)]
pub(super) enum Scalar {
    Read { on: u32, key: Arg },
    Choose { test: (CmpOp, Arg, Arg), yes: Arg, no: Arg },
    Call { field: usize, x: Arg, y: Option<Arg> },
}

/// A forward diamond. Snapshot the inputs for the second arm and merge
/// only results which the continuation can read.
pub(super) struct Choice {
    test: (CmpOp, Arg, Arg),
    when: bool,
    jump: usize,
    join: usize,
    regs: BTreeMap<u32, Term>,
}

impl Choice {
    pub(super) fn new(t: &Typed, p: &Plan, test: Term, when: bool, pc: usize, to: usize, end: usize) -> Option<Self> {
        let Term::Compare(op, x, y) = test else { return None };
        if to <= pc + 1 || to >= end { return None; }
        let [Act::Goto(join)] = t.acts.get(&(to - 1))?.as_slice() else { return None };
        if *join <= to || *join > end { return None; }
        Some(Self { test: (op, x, y), when, jump: to - 1, join: *join, regs: p.regs.clone() })
    }

    pub(super) fn advance(branch: &mut Option<Self>, p: &mut Plan, t: &Typed, pc: usize) -> Option<bool> {
        let Some(side) = branch.as_mut() else { return Some(false) };
        if pc == side.jump {
            std::mem::swap(&mut p.regs, &mut side.regs);
            return Some(true);
        }
        if pc != side.join { return Some(false); }
        let side = branch.take()?;
        let live = t.live.get(&pc)?;
        let before = p.actions.len();
        let keys: BTreeSet<u32> = side.regs.keys().chain(p.regs.keys()).copied().collect();
        for r in keys {
            let first = side.regs.get(&r).copied().unwrap_or(Term::Scalar(Arg::Input(r)));
            let second = p.get(r);
            let merged = if !live.contains(&r) {
                Term::Empty
            } else if let (Term::Scalar(a), Term::Scalar(b)) = (first, second) {
                let (yes, no) = if side.when { (b, a) } else { (a, b) };
                // Even two literal zeros can have different signs.
                if matches!((yes, no), (Arg::Input(x), Arg::Input(y)) if x == y)
                    || matches!((yes, no), (Arg::Result(x), Arg::Result(y)) if x == y) { first }
                else {
                    if [yes, no].iter().any(|a| matches!(a, Arg::Input(r) if Some(*r) == p.counter)) { return None; }
                    p.record(Action::Scalar(Scalar::Choose { test: side.test, yes, no }))
                }
            } else if first == second { first } else { return None };
            p.regs.insert(r, merged);
        }
        // A dead choice could otherwise discard a comparison that had
        // to perform an observable conversion on one of its operands.
        if p.actions.len() == before { return None; }
        Some(false)
    }
}

impl Action {
    fn arguments(self) -> impl Iterator<Item = Arg> {
        use Scalar::*;
        match self {
            Self::Memory { base, store, .. } => [Some(base), store, None, None],
            Self::Math(_, x, y) => [Some(x), Some(y), None, None],
            Self::Scalar(Read { key, .. }) => [Some(key), None, None, None],
            Self::Scalar(Choose { test: (_, x, y), yes, no }) => [Some(x), Some(y), Some(yes), Some(no)],
            Self::Scalar(Call { x, y, .. }) => [Some(x), y, None, None],
        }.into_iter().flatten()
    }
}

impl Plan {
    pub(super) fn condition(&self, op: CmpOp, x: u32, y: u32) -> Option<Term> {
        Some(Term::Compare(op, self.scalar(self.get(x))?, self.scalar(self.get(y))?))
    }

    pub(super) fn validate_ordered(&mut self, t: &Typed, node: Node, exit: usize, stride: Arg) -> Option<()> {
        let i = self.counter?;
        let rules = t.policy_at(node.1).rules;
        let known = &t.states[&node];
        if !rules.has(abi::Rules::DOUBLE_NUMBERS) || rules.index() != crate::aot_abi::ZERO_BASED
            || rules.has(abi::Rules::FIELD_ROLES) || known.get(&i) != Some(&Kind::Num)
            || matches!(stride, Arg::Result(_)) || self.actions.len() > 32 { return None; }
        self.stride = Some(stride);
        if self.actions.iter().any(|op| matches!(op, Action::Memory { base: Arg::Result(_), .. })) { return None; }
        // No effects or possibly-failing operations may follow the store.
        if !matches!(self.actions.last(), Some(Action::Memory { store: Some(_), .. }))
            || self.actions[..self.actions.len() - 1].iter().any(|op| matches!(op, Action::Memory { store: Some(_), .. })) {
            return None;
        }
        if self.actions.iter().any(|a| matches!(a, Action::Math(BinaryOp::Fdiv, _, _)))
            && (!rules.has(abi::Rules::TRUE_DIVISION) || rules.has(abi::Rules::ZERO_DIVISION_THROWS)) { return None; }
        for arg in self.actions.iter().flat_map(|a| a.arguments()).chain([stride]) {
            if let Arg::Input(r) = arg {
                if r == i || known.get(&r).is_some_and(|&k| k.ty().is_some() && k != Kind::Num) { return None; }
            }
        }
        // One independent carried number is allowed, e.g. the old element
        // of a row after the loop has replaced that element in place.
        let after = t.live.get(&exit)?;
        for (&r, &term) in &self.regs {
            if r == i || !(t.live[&node.1].contains(&r) || after.contains(&r)) { continue; }
            let Term::Scalar(Arg::Result(def)) = term else { return None };
            if self.fold.is_some() || known.get(&r) != Some(&Kind::Num) || self.bound == Some(Bound::Numeric(Arg::Input(r)))
                || stride == Arg::Input(r) || self.actions.iter().any(|op| matches!(op,
                    Action::Memory { base: Arg::Input(k), .. } if r == *k)) { return None; }
            self.fold = Some((r, def));
        }
        Some(())
    }
}

/// All global and member operations have to succeed without guest code.
/// Once checked, they cannot change during a numeric region.
#[derive(Default)]
pub(super) struct Library {
    entries: BTreeMap<usize, (usize, Intrinsic)>,
    direct: BTreeMap<usize, Intrinsic>,
}

impl Library {
    pub(super) fn of(m: &ir::Module, f: &ir::Function, p: &Plan) -> Option<Self> {
        let mut entries = BTreeMap::new();
        if p.globals != p.members.values().copied().collect() { return None; }
        for (&field, &origin) in &p.members {
            let Op::GetGlobal { name: Const::Text(global), .. } = &f.code[origin].op else { return None };
            let Op::GetField { name: Const::Text(key), .. } = &f.code[field].op else { return None };
            let namespace = twin::namespace(m, global)?;
            let id = twin::member(m, f, field, namespace, key)?;
            entries.insert(field, (origin, id));
        }
        for act in &p.actions {
            if let Action::Scalar(Scalar::Call { field, y, .. }) = act {
                let id = p.direct.get(field).copied().or_else(|| Some(entries.get(field)?.1))?;
                if !native::allowed(id, m.rules_at(f, *field)) { return None; }
                match id {
                    Intrinsic::Min | Intrinsic::Max => {}
                    Intrinsic::Abs | Intrinsic::Ceil | Intrinsic::Floor | Intrinsic::Truncate if y.is_none() => {}
                    _ => return None,
                }
            }
        }
        Some(Self { entries, direct: p.direct.clone() })
    }

    fn id(&self, field: usize) -> Intrinsic { self.direct.get(&field).copied().unwrap_or_else(|| self.entries[&field].1) }
}

impl Lower<'_, '_, '_> {
    /// All pointers are held by untouched frame registers. The checked
    /// region contains no call through which the backing store can move.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn ordered_range(&mut self, t: &Typed, node: Node, p: &Plan, library: Library,
        start: Value, stop: Value, slow: Block) -> Result<(), String> {
        #[cfg(target_pointer_width = "64")]
        for (&pc, &(origin, id)) in &library.entries {
            let Op::GetGlobal { name, .. } = &self.f.code[origin].op else { unreachable!() };
            let name = self.build.pool.add(name);
            let site = self.build.field_site(self.unit, pc);
            self.check_library(&twin::LibraryGuard { name, fields: vec![(site, id as u32)], hooks: vec![] }, slow);
        }
        let empty = BTreeMap::new();
        let stride = self.argument(t, node, p.stride.unwrap(), &empty, slow)?;
        let stride = self.positive_stride(stride, slow);
        let one = self.b.iconst(Type::I64, 1);
        let last = self.b.binary(BinaryOp::Isub, stop, one);
        let mut spans = BTreeMap::new();
        let mut inputs = BTreeMap::new();
        let mut bases = BTreeMap::new();
        for (n, &op) in p.actions.iter().enumerate() {
            for arg in op.arguments() {
                if let Arg::Input(r) = arg {
                    if inputs.contains_key(&r) { continue; }
                    inputs.insert(r, self.argument(t, node, arg, &empty, slow)?);
                }
            }
            let on = match op {
                Action::Memory { on, .. } | Action::Scalar(Scalar::Read { on, .. }) => on,
                _ => continue,
            };
            let (view, (_, count, kind)) = *spans.entry(on).or_insert_with(|| {
                let v = self.packed_parameter(on, slow);
                (v, self.scan_span(v, slow))
            });
            if let Action::Memory { base, store, .. } = op {
                if store.is_some() { check_store(&mut self.b, view, kind, slow); }
                // Addition with a signed offset is exact in this range.
                // Checking both ends also catches negative first indices.
                let base = self.argument(t, node, base, &empty, slow)?;
                let delta = self.b.index_from_f64(base, Type::I64, slow);
                let lo = self.b.binary(BinaryOp::Iadd, start, delta);
                let hi = self.b.binary(BinaryOp::Iadd, last, delta);
                self.b.guard_in_bounds(lo, count, slow);
                self.b.guard_in_bounds(hi, count, slow);
                bases.insert(n, delta);
            }
        }

        let [body, miss, done] = std::array::from_fn(|_| self.b.create_block());
        let index = self.b.append_block_param(body, Type::I64);
        let end = self.b.append_block_param(done, Type::I64);
        let mut initial = vec![start];
        let mut retry = vec![index];
        let carried = if let Some((r, def)) = p.fold {
            initial.push(self.numbers(slow)?.get(r, Type::F64));
            let current = self.b.append_block_param(body, Type::F64);
            let result = self.b.append_block_param(done, Type::F64);
            inputs.insert(r, current);
            retry.push(current);
            Some((r, def, result))
        } else { None };
        self.b.jump(body, &initial);
        self.b.switch_to_block(body);
        let mut values = Vec::with_capacity(p.actions.len());
        for (n, &op) in p.actions.iter().enumerate() {
            let arg = |l: &mut Self, a| match a {
                Arg::Input(r) => inputs[&r],
                Arg::Literal(v) => l.b.f64const(v),
                Arg::Result(k) => values[k],
            };
            let v = match op {
                Action::Math(op, x, y) => {
                    let (x, y) = (arg(self, x), arg(self, y));
                    self.b.binary(op, x, y)
                }
                Action::Scalar(Scalar::Call { field, x, y }) => {
                    let mut args = vec![arg(self, x)];
                    if let Some(y) = y { args.push(arg(self, y)); }
                    native::floating(&mut self.b, library.id(field), &args, miss)
                }
                Action::Scalar(Scalar::Choose { test: (op, x, y), yes, no }) => {
                    let (x, y) = (arg(self, x), arg(self, y));
                    let test = emit::compare(&mut self.b, op, x, y);
                    let (yes, no) = (arg(self, yes), arg(self, no));
                    self.b.select(test, yes, no)
                }
                Action::Scalar(Scalar::Read { on, key }) => {
                    let (start, count, kind) = spans[&on].1;
                    let raw = arg(self, key);
                    let at = self.b.index_from_f64(raw, Type::I64, miss);
                    self.b.guard_in_bounds(at, count, miss);
                    self.scan_number(start, kind, at, miss)
                }
                Action::Memory { on, store, .. } => {
                    let (start, _, kind) = spans[&on].1;
                    let at = self.b.binary(BinaryOp::Iadd, index, bases[&n]);
                    if let Some(src) = store {
                        let value = arg(self, src);
                        let committed = self.b.create_block();
                        self.store_kinds(kind, miss, |l, mem| {
                            let bits = store_bits(&mut l.b, mem, value);
                            let address = l.b.scaled_addr(start, at, i64::from(mem.bytes()));
                            l.b.store_with(mem, address, bits, 0, MemFlags::DEFAULT.loose());
                            l.b.jump(committed, &[]);
                        });
                        self.b.switch_to_block(committed);
                        break;
                    }
                    self.scan_number(start, kind, at, miss)
                }
            };
            values.push(v);
        }
        let next = self.b.binary(BinaryOp::Iadd, index, stride);
        let more = self.b.icmp(IntCC::Ult, next, stop);
        let mut advance = vec![next];
        if let Some((_, def, _)) = carried { advance.push(values[def]); }
        self.b.brif(more, body, &advance, done, &advance);
        self.b.switch_to_block(miss);
        self.b.jump(done, &retry);
        self.b.switch_to_block(done);
        if let Some((r, _, result)) = carried { self.numbers(slow)?.set(r, result, Type::F64); }
        self.finish_range(p, Kind::Num, end, slow)
    }
}
