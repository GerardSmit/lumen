//! Scalar replacement of call arguments and fresh, nonescaping numeric object literals.
//! The private return type carries status followed by one F64 per field.
//! A tagged caller may use it only if all aliases die after plain reads.
//! Otherwise that call still constructs and returns the original object.
use super::{abi, ir, Analysis, BTreeMap, BTreeSet, Const, Kind, Numbers, Op, Regs, Results, Rules, Type, Value};

const MAX_FIELDS: usize = super::MAX_ARGS / 2;

#[derive(PartialEq, Eq)]
pub(super) struct Layout<'a> {
    rules: Rules,
    names: Vec<&'a [u8]>,
}

impl Layout<'_> {
    /// A caller constructing an escaping result must use the producer's
    /// rules. The temporary area only stores immediate names and doubles.
    pub(super) fn materialize(&self, rules: Rules, mut name: impl FnMut(&Const) -> u32) -> Option<Vec<u32>> {
        if rules != self.rules || self.names.iter().any(|key| key.len() > abi::SHORT_BYTES || !key.is_ascii()) {
            return None;
        }
        Some(self.names.iter().map(|key| name(&Const::Text(key.to_vec()))).collect())
    }


    pub(super) fn field(&self, rules: Rules, op: &Op) -> Option<usize> {
        let name = match op {
            Op::GetField { name: Const::Text(name), called: false, .. } => name,
            Op::SetField { name: Const::Text(name), .. } if rules == self.rules => name,
            _ => return None,
        };
        if rules.has(Rules::FIELD_ROLES) || rules.units() != self.rules.units() { return None; }
        self.names.iter().position(|&n| n == name.as_slice())
    }
}

impl<'a> Analysis<'a> {
    /// Each key must still be the literal seen on every incoming path.
    /// No accessors, computed/coercible keys, duplicates or missing values.
    pub(super) fn literal(&mut self, unit: u32, pc: usize, regs: &Regs) -> Option<(u32, Kind)> {
        let f = self.unit(unit);
        let Op::New { dst, kind: abi::OBJECT, items } = &f.code[pc].op else { return None };
        let rules = self.ir.rules_at(f, pc);
        if rules.has(Rules::FIELD_ROLES) || items.is_empty() || items.len() % 2 != 0
            || items.len() > MAX_FIELDS * 2 { return None; }
        let mut names = Vec::new();
        for pair in items.chunks_exact(2) {
            let &Kind::Name(source) = regs.get(&(pair[0] as u32))? else { return None };
            let Op::Const { value: Const::Text(name), .. } = &f.code.get(source)?.op else { return None };
            let name = name.as_slice();
            if self.ir.rules_at(f, source).units() != rules.units()
                || !name.first().is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_')
                || !name.is_ascii() || names.contains(&name)
                || regs.get(&(pair[1] as u32)) != Some(&Kind::Num) { return None; }
            names.push(name);
        }
        let width = names.len() as u8;
        let layout = Layout { rules, names };
        let id = self.layouts.iter().position(|l| *l == layout).unwrap_or_else(|| {
            self.layouts.push(layout);
            self.layouts.len() - 1
        });
        Some((*dst as u32, Kind::Fields { layout: id as u32, width }))
    }
}

/// Registers that own a fresh literal exclusively on every incoming path.
/// Arguments start shared. A move can pass ownership, a live copy loses
/// it for both sides, and a call can return any of the values it received.
/// Only otherwise pure, nonescaping record operations are admitted by apply.
fn owners(f: &ir::Function, fresh_calls: &BTreeSet<usize>) -> BTreeMap<usize, BTreeSet<usize>> {
    let ends = ir::live::Ends::of(f);
    let mut before = BTreeMap::from([(0, BTreeSet::new())]);
    let mut work = vec![0];
    while let Some(pc) = work.pop() {
        let Some(inst) = f.code.get(pc) else { continue };
        let mut own = before[&pc].clone();
        let op = &inst.op;
        let transfer = match op {
            Op::New { dst, kind: abi::OBJECT, .. } => Some(*dst),
            Op::Copy { dst, src } if own.remove(src) && (dst == src || ends.ends(pc, *src)) => Some(*dst),
            Op::Call { results: Results::To { first, count: 1 }, .. } if fresh_calls.contains(&pc) => Some(*first),
            _ => None,
        };
        op.visit(&mut |reg, written| {
            if written || matches!(op, Op::Call { .. }) { own.remove(&reg); }
        });
        own.extend(transfer);
        for to in ir::successors(pc, op) {
            if let Some(inputs) = before.get_mut(&to) {
                let prior = inputs.len();
                inputs.retain(|r| own.contains(r));
                if inputs.len() != prior { work.push(to); }
            } else {
                before.insert(to, own.clone());
                work.push(to);
            }
        }
    }
    before
}

/// An unboxed child result is a new allocation if all successful
/// returns own it locally, without relying on any other call summary.
fn fresh_result(f: &ir::Function) -> bool {
    let before = owners(f, &BTreeSet::new());
    let mut seen = false;
    for (pc, inst) in f.code.iter().enumerate() {
        if let Op::Return { values } = &inst.op {
            let [r] = values.regs.as_slice() else { return false };
            if values.open || !before.get(&pc).is_some_and(|own| own.contains(r)) { return false; }
            seen = true;
        }
    }
    seen
}

impl Analysis<'_> {
    pub(super) fn private_writes(&self, u: u32, states: &BTreeMap<usize, Regs>) -> Result<(), ()> {
        let f = self.unit(u);
        let mut writes = states.keys().filter_map(|&pc| match f.code[pc].op {
            Op::SetField { on, .. } => Some((pc, on)),
            _ => None,
        }).peekable();
        if writes.peek().is_none() { return Ok(()); }
        let mut results = BTreeMap::new();
        let mut fresh_calls = BTreeSet::new();
        for (&pc, regs) in states {
            let Op::Call { callee, results: Results::To { count: 1, .. }, .. } = f.code[pc].op else { continue };
            let Some(&(Kind::Func(child) | Kind::Global { unit: child, .. } | Kind::Child { unit: child, .. }))
                = regs.get(&(callee as u32)) else { continue };
            if *results.entry(child).or_insert_with(|| fresh_result(self.unit(child))) { fresh_calls.insert(pc); }
        }
        let owned = owners(f, &fresh_calls);
        for (pc, on) in writes {
            if !owned.get(&pc).is_some_and(|own| own.contains(&on)) { return Err(()); }
        }
        Ok(())
    }
}

/// The value of a prepared argument at the start of the skipped
/// instructions. Copies never chase a slot after it has been overwritten.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(in super::super) enum Argument {
    Slot(u32),
    Fresh,
    Capture { index: u32, by_value: bool },
    Nil,
}

impl Argument {
    pub(in super::super) fn read(writes: &BTreeMap<u32, Self>, r: u32) -> Self {
        writes.get(&r).copied().unwrap_or(Self::Slot(r))
    }

    pub(in super::super) fn slot(self) -> Option<u32> {
        match self { Self::Slot(r) => Some(r), _ => None }
    }

    pub(in super::super) fn copy(writes: &mut BTreeMap<u32, Self>, dst: ir::Reg, src: ir::Reg) {
        let value = Self::read(writes, src as u32);
        writes.insert(dst as u32, value);
    }
}

/// A call prepared with copies and, optionally, a fresh numeric
/// literal. The caller releases overwritten slots and stores the result.
/// A failed guard has made no writes, so it can still allocate normally.
#[derive(Clone, Debug)]
pub(in super::super) struct Pack {
    pub start: usize,
    pub call: usize,
    pub next: usize,
    pub function: u32,
    pub capture: Option<(u32, bool)>,
    /// The function is what the lookup at this instruction finds on this register, and `start` is there.
    pub method: Option<(u32, usize)>,
    pub receiver: Option<u32>,
    pub nil_receiver: bool,
    pub result: u32,
    pub dead: Vec<u32>,
    pub values: Vec<u32>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Prefix { Copies, Inputs, Literal }

impl Pack {
    /// A temporary that the consumer overwrites receives the final
    /// value once. Don't clear it a second time on the way out.
    pub(super) fn consumed_by(&mut self, u: &Unpack) {
        self.dead.retain(|r| !u.writes.contains_key(r) && !u.called.is_some_and(|c| c.dst == *r));
    }

    /// A projected scalar is already available in a machine register.
    /// If the original result dies in its first copy, publish it once
    /// into the final slot. A miss still executes both instructions.
    pub(super) fn forward_result(&mut self, m: &ir::Module, f: &ir::Function, ends: &ir::live::Ends, clean: &ir::live::Clean) {
        let next = self.call + 1;
        if next + 1 >= f.code.len() { return; }
        let Op::Copy { dst, src } = f.code[next].op else { return };
        if src != self.result as usize || src == dst || src < f.params
            || !super::super::body::unnamed_range(f, self.result, self.result + 1)
            || !ends.ends(next, src) || clean.entering(self.call, next).is_some()
            || clean.entering(next, next + 1).is_some()
            || m.rules_at(f, self.call) != m.rules_at(f, next) { return; }
        self.dead.retain(|&r| r != dst as u32);
        self.dead.push(self.result);
        self.result = dst as u32;
        self.next = next + 1;
    }

    /// This call begun at the lookup of its function right before it, so that a hit neither keeps the
    /// function nor writes the register it is looked up into. The lookup of a hit runs no code of the
    /// program. `from` are the registers the arguments come from.
    pub(super) fn looked_up(
        &self, m: &ir::Module, f: &ir::Function, from: &[u32], ends: &ir::live::Ends, clean: &ir::live::Clean,
    ) -> Option<Self> {
        if self.capture.is_some() || self.method.is_some() || self.nil_receiver { return None; }
        let at = self.start.checked_sub(1)?;
        let Op::GetField { dst, on, name: Const::Text(_), called: true } = &f.code[at].op else { return None };
        let (reg, on) = (*dst as u32, *on as u32);
        let private = reg == self.result || *dst >= f.params && ends.ends(self.call, *dst)
            && super::super::body::unnamed_range(f, reg, reg + 1);
        if reg != self.function || reg == on || !private || self.receiver == Some(reg)
            || from.contains(&reg) || self.values.contains(&reg)
            || m.rules_at(f, at) != m.rules_at(f, self.call) || clean.entering(at, self.start).is_some() { return None; }
        let mut plan = self.clone();
        (plan.start, plan.method) = (at, Some((on, at)));
        if reg != self.result && !plan.dead.contains(&reg) { plan.dead.push(reg); }
        Some(plan)
    }

    /// Resolve a call against the incoming frame. A private argument
    /// can precede a captured function load and literal NIL receiver.
    /// No source is released before the checks are complete.
    fn path(
        m: &ir::Module, f: &ir::Function, call: usize, ends: &ir::live::Ends,
        clean: &ir::live::Clean, prefix: Prefix,
    ) -> Option<(Self, BTreeMap<u32, Argument>)> {
        let fresh = prefix == Prefix::Literal;
        let Op::Call { callee, receiver, args, results: Results::To { first, count: 1 } } = &f.code.get(call)?.op else { return None };
        if callee != first || args.open || call + 1 >= f.code.len() { return None; }
        let rules = m.rules_at(f, call);
        if rules.has(Rules::FIELD_ROLES) { return None; }
        let safe = |dst: usize| dst == *first || (dst >= f.params && ends.ends(call, dst)
            && super::super::body::unnamed_range(f, dst as u32, dst as u32 + 1));
        if fresh && std::env::var_os("LUMEN_VM_JIT_LOG").is_some() {
            let at = (call.saturating_sub(2 * super::MAX_ARGS + 1)..call).rev()
                .find(|&pc| !matches!(f.code[pc].op, Op::Copy { .. }));
            if let Some(at) = at.filter(|&pc| matches!(f.code[pc].op, Op::New { kind: abi::OBJECT, .. })) {
                let blocked: Vec<_> = (at..call).filter_map(|i| match f.code[i].op {
                    Op::New { dst, .. } | Op::Copy { dst, .. } if !safe(dst) =>
                        Some((dst, ends.free_at(call + 1, dst), f.locals.iter().any(|l| l.reg == dst))),
                    _ => None,
                }).collect();
                if !blocked.is_empty() { eprintln!("[llvm] private inputs {} at {call} kept (reg, unused, named) {blocked:?}", f.name); }
            }
        }
        let mut start = call;
        while start > 0 && call - start < 2 * super::MAX_ARGS {
            let at = start - 1;
            let dst = match f.code[at].op {
                Op::Copy { dst, .. } => dst,
                Op::GetCapture { dst, .. } | Op::GetCapturedCell { dst, .. } | Op::GetStatic { dst, .. }
                | Op::Const { dst, value: Const::Nil } if prefix != Prefix::Copies => dst,
                _ => break,
            };
            if m.rules_at(f, at) != rules || clean.entering(at, start).is_some() { break; }
            if !safe(dst) { break; }
            start = at;
        }
        let mut writes = BTreeMap::new();
        let copies = start;
        if fresh {
            let at = start.checked_sub(1)?;
            let Op::New { dst, kind: abi::OBJECT, .. } = f.code[at].op else { return None };
            if m.rules_at(f, at) != rules || clean.entering(at, start).is_some() { return None; }
            if !safe(dst) { return None; }
            writes.insert(dst as u32, Argument::Fresh);
            start = at;
        } else if call - start < 2 {
            return None;
        }
        let mut loaded = false;
        for inst in &f.code[copies..call] {
            match inst.op {
                Op::Copy { dst, src } => Argument::copy(&mut writes, dst, src),
                Op::GetCapture { dst, index } | Op::GetCapturedCell { dst, index } if !loaded => {
                    let by_value = matches!(inst.op, Op::GetCapture { .. });
                    writes.insert(dst as u32, Argument::Capture { index: index as u32, by_value });
                    loaded = true;
                }
                Op::GetStatic { dst, index, .. } if !loaded => {
                    writes.insert(dst as u32, Argument::Capture { index: (index | ir::STATIC) as u32, by_value: false });
                    loaded = true;
                }
                Op::Const { dst, value: Const::Nil } => { writes.insert(dst as u32, Argument::Nil); }
                _ => return None,
            }
        }
        let result = *first as u32;
        // A discarded load could have thrown. It must supply precisely
        // the checked function, never an argument or receiver.
        let (function, capture) = match Argument::read(&writes, *callee as u32) {
            Argument::Slot(r) if !loaded => (r, None),
            Argument::Capture { index, by_value } => (*callee as u32, Some((index, by_value))),
            _ => return None,
        };
        let (receiver, nil_receiver) = match receiver {
            None => (None, false),
            Some(r) => match Argument::read(&writes, *r as u32) {
                Argument::Slot(s) => (Some(s), false),
                Argument::Nil => (Some(*r as u32), true),
                _ => return None,
            }
        };
        if args.regs.iter().any(|&r| !matches!(Argument::read(&writes, r as u32),
            Argument::Slot(_) | Argument::Fresh)) { return None; }
        let dead = writes.keys().copied().filter(|&r| r != result).collect();
        Some((Self { start, call, next: call + 1, function, capture, receiver, nil_receiver, method: None, result, dead, values: vec![] }, writes))
    }

    pub(super) fn copies(
        m: &ir::Module, f: &ir::Function, call: usize, from: &[u32], nil_allowed: bool, ends: &ir::live::Ends, clean: &ir::live::Clean,
    ) -> Option<(Self, Vec<u32>)> {
        // An unrelated capture or a dynamic receiver can block the longer
        // prefix. The trailing copies alone still have a valid projection.
        [Prefix::Inputs, Prefix::Copies].into_iter().find_map(|prefix| {
            let (p, writes) = Self::path(m, f, call, ends, clean, prefix)?;
            let original = from.iter().map(|&r| match Argument::read(&writes, r) {
                Argument::Nil if p.nil_receiver && p.receiver == Some(r) && nil_allowed => Some(r),
                value => value.slot(),
            }).collect::<Option<_>>()?;
            Some((p, original))
        })
    }
}

impl Analysis<'_> {
    /// Only a literal with an unobservable identity can become scalar
    /// inputs. A failed projection resumes at its original allocation.
    pub(super) fn pack(
        &mut self, u: u32, call: usize, flow: &super::Known, key: &super::Key, from: &[u32],
        ends: &ir::live::Ends, clean: &ir::live::Clean,
    ) -> Option<(Pack, super::Key, Vec<u32>)> {
        let f = self.unit(u);
        let (mut plan, writes) = Pack::path(self.ir, f, call, ends, clean, Prefix::Literal)?;
        if !from.iter().any(|&r| Argument::read(&writes, r) == Argument::Fresh) { return None; }
        let start = plan.start;
        let Op::New { dst, items, .. } = &f.code[start].op else { return None };

        // The layout is proven over all incoming paths. The actual field
        // values are checked at the caller along with every other argument.
        let mut regs = flow.states.get(&start)?.clone();
        let values = items.chunks_exact(2).map(|p| p[1] as u32).collect::<Vec<_>>();
        for &v in &values { regs.insert(v, Kind::Num); }
        let (_, fields) = self.literal(u, start, &regs)?;
        let mut key = key.clone();
        let from = from.iter().zip(&mut key.args).map(|(&r, k)| match Argument::read(&writes, r) {
            Argument::Slot(original) => Some(original),
            Argument::Fresh => {
                *k = Some(fields);
                Some(*dst as u32)
            }
            Argument::Nil if plan.nil_receiver && plan.receiver == Some(r) => {
                // Nil has a compile-time tag and no machine argument.
                *k = Some(Kind::Nil);
                Some(r)
            }
            _ => None,
        }).collect::<Option<_>>()?;
        plan.values = values;
        Some((plan, key, from))
    }
}

/// A checked numeric calculation interleaved with field reads. Indices
/// address return columns first, followed by earlier derived values.
#[derive(Clone, Copy, Debug)]
pub(in super::super) enum Derived {
    Register(u32),
    Capture { index: u32, by_value: bool },
    Constant(f64),
    Binary(super::Bin, usize, usize),
}

/// Reuse the same arithmetic for a fresh result and an argument
/// expression. The caller controls which registers can supply operands.
fn calculation(
    op: &Op, rules: Rules, width: usize, code: &mut Vec<Derived>,
    mut read: impl FnMut(u32, &mut Vec<Derived>) -> Option<usize>,
) -> Option<(u32, usize)> {
    let (dst, step) = match op {
        Op::GetCapture { dst, index } | Op::GetCapturedCell { dst, index } =>
            (*dst, Derived::Capture { index: *index as u32, by_value: matches!(op, Op::GetCapture { .. }) }),
        Op::GetStatic { dst, index, .. } => (*dst, Derived::Capture { index: (*index | ir::STATIC) as u32, by_value: false }),
        Op::Const { dst, value: Const::Num(x) } => (*dst, Derived::Constant(*x)),
        Op::Binary { dst, op, lhs, rhs, in_place: false } => {
            let op = op.number()?;
            if op == super::ArithOp::Div && rules.has(Rules::ZERO_DIVISION_THROWS) { return None; }
            let operation = super::emit::float_op(op)?;
            let left = read(*lhs as u32, code)?;
            let right = match rhs {
                ir::Operand::Reg(r) => read(*r as u32, code)?,
                ir::Operand::Const(Const::Num(x)) => {
                    code.push(Derived::Constant(*x));
                    width + code.len() - 1
                }
                _ => return None,
            };
            (*dst, Derived::Binary(operation, left, right))
        }
        _ => return None,
    };
    code.push(step);
    Some((dst as u32, width + code.len() - 1))
}

/// A direct namespace read followed by a numeric expression. All
/// intermediate destinations must be private or overwritten by the
/// result. Nothing may invoke a getter or conversion before a retry.
#[derive(Clone, Debug)]
pub(in super::super) struct Expression {
    pub derived: Vec<Derived>,
    pub arguments: Vec<usize>,
}

impl Expression {
    pub(super) fn plan(
        a: &Analysis<'_>, u: u32, id: u32, p: &mut Pack, args: &[u32],
        ends: &ir::live::Ends, clean: &ir::live::Clean,
    ) -> Option<Self> {
        let f = a.unit(u);
        let rules = a.ir.rules_at(f, p.call);
        if !cfg!(target_pointer_width = "64") || !rules.has(Rules::DOUBLE_NUMBERS) { return None; }
        let field = (p.start.saturating_sub(2 * super::MAX_ARGS)..p.start).rev()
            .find(|&pc| matches!(f.code[pc].op, Op::GetField { .. }))?;
        let start = field.checked_sub(1)?;
        let Op::GetGlobal { dst, name: Const::Text(name), .. } = &f.code[start].op else { return None };
        let Op::GetField { dst: target, on, name: Const::Text(key), called: true } = &f.code[field].op else { return None };
        if on != dst || *target as u32 != p.function || *target == *on
            || a.intrinsic(u, field, super::namespace(a.ir, name)?, key)? != id { return None; }
        if (start..p.start).any(|pc| a.ir.rules_at(f, pc) != rules || clean.entering(pc, pc + 1).is_some()) {
            return None;
        }
        let mut writes = BTreeMap::from([(*dst as u32, None), (p.function, None)]);
        let mut inputs = BTreeMap::new();
        let mut derived = Vec::new();
        let mut read = |r: u32, code: &mut Vec<Derived>, values: &BTreeMap<u32, Option<usize>>| {
            if let Some(value) = values.get(&r) { return *value; }
            Some(*inputs.entry(r).or_insert_with(|| {
                code.push(Derived::Register(r));
                code.len() - 1
            }))
        };
        for pc in field + 1..p.start {
            let (dst, value) = match &f.code[pc].op {
                Op::Copy { dst, src } => (*dst as u32, read(*src as u32, &mut derived, &writes)?),
                op => calculation(op, rules, 0, &mut derived, |r, code| read(r, code, &writes))?,
            };
            if dst == p.function { return None; }
            writes.insert(dst, Some(value));
        }
        let arguments = args.iter().map(|&r| read(r, &mut derived, &writes)).collect::<Option<_>>()?;
        for reg in writes.into_keys() {
            if reg == p.result || p.dead.contains(&reg) { continue; }
            if (reg as usize) < f.params || !ends.ends(p.call, reg as usize)
                || !super::super::body::unnamed_range(f, reg, reg + 1) { return None; }
            p.dead.push(reg);
        }
        p.start = start;
        Some(Self { derived, arguments })
    }
}

/// A missing column stands for a dead reference to the unmaterialized
/// object. Its previous physical slot still has to be released on success.
#[derive(Clone, Debug)]
pub(in super::super) struct Unpack {
    pub called: Option<Called>,
    pub next: usize,
    pub writes: BTreeMap<u32, Option<usize>>,
    pub derived: Vec<Derived>,
}

/// An independent callable read between returning a private record
/// and extracting its fields. It is the only nonnumeric destination.
#[derive(Clone, Copy, Debug)]
pub(in super::super) struct Called {
    pub pc: usize,
    pub on: u32,
    pub dst: u32,
}

impl Unpack {
    pub(super) fn plan(
        m: &ir::Module, f: &ir::Function, at: usize, layout: &Layout<'_>, ends: &ir::live::Ends,
        clean: &ir::live::Clean,
    ) -> Option<Self> {
        let Op::Call { callee, results: Results::To { first, count: 1 }, .. } = &f.code[at].op else { return None };
        if first != callee { return None; }
        let mut writes = BTreeMap::from([(*first as u32, None)]);
        let mut derived = Vec::new();
        let mut called: Option<Called> = None;
        let width = layout.names.len();
        let mut next = at + 1;
        // No intervening effect, call, handler transition, loop release or
        // use that can expose the object. A guard miss runs the whole path.
        while next - at <= 4 * MAX_FIELDS + 4 {
            let op = &f.code.get(next)?.op;
            if clean.entering(next - 1, next).is_some() { return None; }
            match op {
                Op::Copy { dst, src } => {
                    let source = *writes.get(&(*src as u32))?;
                    writes.insert(*dst as u32, source);
                }
                Op::GetCapture { .. } | Op::GetCapturedCell { .. } | Op::GetStatic { .. } | Op::Const { .. } | Op::Binary { .. } => {
                    let (dst, column) = calculation(op, m.rules_at(f, next), width, &mut derived,
                        |r, _| *writes.get(&r)?)?;
                    writes.insert(dst, Some(column));
                }
                Op::BranchNil { test, to, when: false, .. }
                    if writes.get(&(*test as u32)) == Some(&None) && *to == next + 2
                    && matches!(f.code.get(next + 1)?.op, Op::Fail { .. }) => {
                    if clean.entering(next, *to).is_some() { return None; }
                    next = *to;
                    continue;
                }
                Op::GetField { dst, on, name: Const::Text(_), called: true }
                    if called.is_none() && dst != on && !writes.contains_key(&(*on as u32))
                    && !writes.contains_key(&(*dst as u32))
                    && !m.rules_at(f, next).has(Rules::FIELD_ROLES)
                    && m.rules_at(f, next) == m.rules_at(f, at) => {
                    // A miss still needs the ordinary call and all of its
                    // intervening operations. The receiver is an input.
                    called = Some(Called { pc: next, on: *on as u32, dst: *dst as u32 });
                }
                Op::GetField { dst, on, .. } if writes.get(&(*on as u32)) == Some(&None) => {
                    let column = layout.field(m.rules_at(f, next), op)?;
                    writes.insert(*dst as u32, Some(column));
                    if writes.iter().all(|(&r, col)| col.is_some() || ends.ends(next, r as usize)) {
                        if called.is_some_and(|c| writes.contains_key(&c.dst)) { return None; }
                        return (next + 1 < f.code.len()).then_some(Self { next: next + 1, writes, derived, called });
                    }
                }
                _ => return None,
            }
            next += 1;
        }
        None
    }
}

impl Numbers<'_, '_> {
    pub(super) fn component(&mut self, r: u32, index: usize) -> Value {
        let var = self.component_var(r, index as u8 + 1, Type::F64);
        self.b.use_var(var)
    }

    pub(super) fn set_components(&mut self, r: u32, values: &[Value]) {
        for (i, &v) in values.iter().enumerate() {
            let var = self.component_var(r, i as u8 + 1, Type::F64);
            self.b.def_var(var, v);
        }
    }

    pub(super) fn components(&mut self, r: u32, width: u8) -> Vec<Value> {
        (0..usize::from(width)).map(|i| self.component(r, i)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::{lower, Key, Outcome};
    use ir::{infer, Flow};
    use lumen_codegen::interp::{run, BufferEnv};

    fn producer(second: &str, alternate: &str) -> ir::Module {
        let mut b = ir::Builder::new("coords", 3);
        let keys = b.regs(4);
        let record = b.reg();
        // Both return edges own a fresh literal. Copying that result must
        // also copy the components, including the sign of a floating zero.
        let other_path = b.label();
        b.branch(2, false, other_path);
        for (src, other, name) in [(0, 1, second), (1, 0, alternate)] {
            if src == 1 { b.bind(other_path); }
            b.constant(keys, Const::text("south"));
            b.copy(keys + 1, src);
            b.constant(keys + 2, Const::text(name));
            b.copy(keys + 3, other);
            b.emit(Op::New { dst: record, kind: abi::OBJECT, items: (keys..keys + 4).collect() });
            b.copy(keys, record);
            b.ret([keys]);
        }
        ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() }
    }

    fn key() -> Key {
        Key { unit: 0, project: false, args: vec![Some(Kind::Num), Some(Kind::Num), Some(Kind::Bool)] }
    }

    #[test]
    fn scalar_results_return_the_right_columns_on_every_edge_and_a_zeroed_bail() {
        let m = producer("west", "west");
        let flows = [Flow::of(&m.functions[0]).unwrap()];
        let mut a = Analysis::new(&m, &flows, &infer::module(&m));
        let flow = a.flow(0, Some(&key())).unwrap();
        let kind = Kind::Fields { layout: 0, width: 2 };
        assert_eq!(flow.returns, Outcome::Returns(kind));
        let (f, _) = lower(&mut a, &key(), kind, &flow, None).unwrap();
        lumen_codegen::verify::verify(&f).unwrap();
        let (x, y) = ((-0.0_f64).to_bits(), 91.25_f64.to_bits());
        let mut env = BufferEnv { mem: vec![] };
        assert_eq!(run(&f, &mut env, &[5, x, y, 1]).unwrap(), [0, x, y]);
        assert_eq!(run(&f, &mut env, &[5, x, y, 0]).unwrap(), [0, y, x]);
        assert_eq!(run(&f, &mut env, &[0, x, y, 1]).unwrap(), [1, 0, 0]);
    }

    fn edited(copy: bool, retain: bool, name: &str) -> ir::Module {
        let mut b = ir::Builder::new("edited", 3);
        let (key, r, alias) = (b.reg(), b.reg(), b.reg());
        let again = b.label();
        let done = b.label();
        b.constant(key, Const::text("pressure"));
        b.emit(Op::New { dst: r, kind: abi::OBJECT, items: vec![key, 0] });
        if copy { b.copy(alias, r); }
        let dst = if copy { alias } else { r };
        b.bind(again);
        b.branch(2, false, done);
        b.emit(Op::SetField { on: dst, name: Const::text(name), src: 1 });
        b.constant(2, Const::Bool(false));
        b.jump(again);
        b.bind(done);
        b.ret([if retain { r } else { dst }]);
        ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() }
    }

    #[test]
    fn exclusive_writes_merge_numeric_columns_across_a_loop() {
        for copy in [true, false] {
            let m = edited(copy, false, "pressure");
            let flows = [Flow::of(&m.functions[0]).unwrap()];
            let mut a = Analysis::new(&m, &flows, &infer::module(&m));
            let flow = a.flow(0, Some(&key())).unwrap();
            let kind = Kind::Fields { layout: 0, width: 1 };
            assert_eq!(flow.returns, Outcome::Returns(kind));
            assert!(fresh_result(&m.functions[0]));
            let (f, _) = lower(&mut a, &key(), kind, &flow, None).unwrap();
            lumen_codegen::verify::verify(&f).unwrap();
            let (x, y) = (3.5_f64.to_bits(), (-0.0_f64).to_bits());
            let mut env = BufferEnv { mem: vec![] };
            assert_eq!(run(&f, &mut env, &[5, x, y, 0]).unwrap(), [0, x]);
            assert_eq!(run(&f, &mut env, &[5, x, y, 1]).unwrap(), [0, y]);
        }
    }

    #[test]
    fn private_fields_exclude_live_aliases_parameters_and_new_keys() {
        for m in [edited(true, true, "pressure"), edited(false, false, "unit")] {
            let flows = [Flow::of(&m.functions[0]).unwrap()];
            let mut a = Analysis::new(&m, &flows, &infer::module(&m));
            assert!(a.flow(0, Some(&key())).is_err());
        }
        let mut b = ir::Builder::new("alias", 2);
        b.emit(Op::SetField { on: 0, name: Const::text("value"), src: 1 });
        b.ret([0]);
        let m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() };
        let flows = [Flow::of(&m.functions[0]).unwrap()];
        let mut a = Analysis::new(&m, &flows, &infer::module(&m));
        a.layouts.push(Layout { rules: m.rules, names: vec![b"value"] });
        let k = Key { unit: 0, project: false, args: vec![Some(Kind::Fields { layout: 0, width: 1 }), Some(Kind::Num)] };
        assert!(!fresh_result(&m.functions[0]));
        assert!(a.flow(0, Some(&k)).is_err());
    }

    #[test]
    fn duplicate_or_divergent_layouts_and_nonnumeric_values_are_rejected() {
        for (name, other, expected) in [("west", "east", false), ("south", "south", false), ("west", "west", true)] {
            let m = producer(name, other);
            let flows = [Flow::of(&m.functions[0]).unwrap()];
            let mut a = Analysis::new(&m, &flows, &infer::module(&m));
            let mut key = key();
            assert_eq!(a.flow(0, Some(&key)).is_ok(), expected);
            key.args[0] = Some(Kind::Bool);
            assert!(a.flow(0, Some(&key)).is_err());
        }
    }

    #[test]
    fn call_copies_use_incoming_slots_even_when_their_sources_are_replaced() {
        let mut b = ir::Builder::new("combine", 3);
        let temp = b.reg();
        let fun = b.regs(3);
        b.copy(temp, 1);
        b.copy(fun, 0);
        b.copy(fun + 1, temp);
        b.copy(temp, 2);
        b.copy(fun + 2, temp);
        b.call(fun, fun, [fun + 1, fun + 2]);
        b.ret([fun]);
        let m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() };
        let f = &m.functions[0];
        let ends = ir::live::Ends::of(f);
        let clean = ir::live::Clean::of(f, &infer::module(&m)[0], &ends);
        let from = [fun as u32 + 1, fun as u32 + 2];
        let (p, args) = Pack::copies(&m, f, 5, &from, false, &ends, &clean).unwrap();
        assert_eq!((p.start, p.function, p.result), (0, 0, fun as u32));
        assert_eq!(args, [1, 2]);
        assert_eq!(p.dead, [temp as u32, fun as u32 + 1, fun as u32 + 2]);
        assert!(p.values.is_empty());
    }

    #[test]
    fn a_call_begins_at_the_lookup_of_its_function_only_when_nothing_else_uses_it() {
        for (between, live, called) in [(false, false, true), (true, false, true), (false, true, true), (false, false, false)] {
            let mut b = ir::Builder::new("method", 2);
            let (t, w) = (b.reg(), b.regs(3));
            b.emit(Op::GetField { dst: t, on: 0, name: Const::text("size"), called });
            if between { b.emit(Op::Nop); }
            b.copy(w, 0);
            b.copy(w + 1, t);
            b.copy(w + 2, 1);
            b.emit(Op::Call {
                callee: w + 1, receiver: Some(w), args: ir::Args::one(w + 2), results: Results::one(w + 1),
            });
            b.emit(Op::Nop);
            b.ret([if live { t } else { w + 1 }]);
            let m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() };
            let f = &m.functions[0];
            let ends = ir::live::Ends::of(f);
            let clean = ir::live::Clean::of(f, &infer::module(&m)[0], &ends);
            let call = f.code.iter().position(|i| matches!(i.op, Op::Call { .. })).unwrap();
            let (p, from) = Pack::copies(&m, f, call, &[w as u32, w as u32 + 2], false, &ends, &clean).unwrap();
            assert_eq!((p.function, p.receiver, p.method), (t as u32, Some(0), None));
            assert_eq!(from, [0, 1]);
            let plan = p.looked_up(&m, f, &from, &ends, &clean);
            if between || live || !called { assert!(plan.is_none()); continue; }
            let plan = plan.unwrap();
            assert_eq!((plan.start, plan.call, plan.next, plan.method), (0, p.call, p.next, Some((0, 0))));
            assert!(plan.dead.contains(&(t as u32)));
            assert!(plan.looked_up(&m, f, &from, &ends, &clean).is_none());
            // The lookup may not supply an argument too.
            assert!(p.looked_up(&m, f, &[t as u32], &ends, &clean).is_none());
        }
    }

    #[test]
    fn scalar_results_skip_only_a_dead_unnamed_copy_source() {
        for (live, named, reuse) in [(false, false, false), (true, false, false), (false, true, false), (false, false, true)] {
            let mut b = ir::Builder::new("use_result", 2);
            let f = b.regs(3);
            let out = if reuse { f + 1 } else { f + 2 };
            b.copy(f, 0);
            b.copy(f + 1, 1);
            b.call(f, f, [f + 1]);
            b.copy(out, f);
            b.emit(Op::Nop);
            b.ret([if live { f } else { out }]);
            let mut unit = b.finish().unwrap();
            if named {
                unit.locals.push(ir::Local { name: "result".into(), reg: f, from: 4, to: unit.code.len() });
            }
            let m = ir::Module { init: vec![0], functions: vec![unit], ..Default::default() };
            let caller = &m.functions[0];
            let ends = ir::live::Ends::of(caller);
            let clean = ir::live::Clean::of(caller, &infer::module(&m)[0], &ends);
            let (mut p, args) = Pack::copies(&m, caller, 2, &[f as u32 + 1], false, &ends, &clean).unwrap();
            assert_eq!(args, [1]);
            p.forward_result(&m, caller, &ends, &clean);
            if live || named {
                assert_eq!((p.result, p.next), (f as u32, 3));
                assert_eq!(p.dead, [f as u32 + 1]);
            } else {
                assert_eq!((p.result, p.next), (out as u32, 4));
                assert!(p.dead.contains(&(f as u32)));
                assert!(!p.dead.contains(&(out as u32)));
                assert_eq!(p.dead.len(), if reuse { 1 } else { 2 });
            }
        }
    }

    #[test]
    fn call_copies_preserve_live_and_debugger_visible_arguments() {
        for visible in [false, true] {
            let mut b = ir::Builder::new("keep", 2);
            let f = b.regs(2);
            b.copy(f, 0);
            b.copy(f + 1, 1);
            b.call(f, f, [f + 1]);
            b.emit(Op::Nop);
            b.ret([if visible { f } else { f + 1 }]);
            let mut unit = b.finish().unwrap();
            if visible {
                unit.locals.push(ir::Local { name: "scope".into(), reg: f + 1, from: 4, to: unit.code.len() });
            }
            let m = ir::Module { init: vec![0], functions: vec![unit], ..Default::default() };
            let caller = &m.functions[0];
            let ends = ir::live::Ends::of(caller);
            let clean = ir::live::Clean::of(caller, &infer::module(&m)[0], &ends);
            assert!(Pack::copies(&m, caller, 2, &[f as u32 + 1], false, &ends, &clean).is_none());
        }
    }

    #[test]
    fn captured_callable_prefix_keeps_a_dynamic_receiver_and_unrelated_reads() {
        for (by_value, unrelated) in [(true, false), (false, false), (false, true)] {
            let mut b = ir::Builder::new("regular", 2);
            b.function().captures = 1;
            let r = b.regs(5);
            b.emit(if by_value { Op::GetCapture { dst: r, index: 0 } }
                else { Op::GetCapturedCell { dst: r, index: 0 } });
            b.constant(r + 1, Const::Nil);
            b.copy(r + 2, r + 1);
            b.copy(r + 3, if unrelated { 0 } else { r });
            b.copy(r + 4, 1);
            b.emit(Op::Call {
                callee: r + 3, receiver: Some(r + 2), args: ir::Args::one(r + 4), results: Results::one(r + 3),
            });
            b.ret([r + 3]);
            let m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() };
            let f = &m.functions[0];
            let ends = ir::live::Ends::of(f);
            let clean = ir::live::Clean::of(f, &infer::module(&m)[0], &ends);
            let regs = [r as u32 + 2, r as u32 + 4];
            for allowed in [true, false] {
                let (p, original) = Pack::copies(&m, f, 5, &regs, allowed, &ends, &clean).unwrap();
                if allowed && !unrelated {
                    assert_eq!((p.start, p.capture, p.nil_receiver), (0, Some((0, by_value)), true));
                    assert_eq!(original, [regs[0], 1]);
                } else {
                    assert_eq!((p.start, p.capture, p.nil_receiver), (2, None, false));
                    assert_eq!(original, [r as u32 + 1, 1]);
                }
            }
        }
    }

    #[test]
    fn only_a_consumed_function_load_can_move_into_argument_validation() {
        for discarded in [false, true] {
            let mut b = ir::Builder::new("deferred", 2);
            b.function().captures = 1;
            let r = b.regs(7);
            b.emit(Op::New { dst: r, kind: abi::OBJECT, items: vec![0, 1] });
            b.copy(r + 1, r);
            b.emit(Op::GetCapturedCell { dst: r + 2, index: 0 });
            b.constant(r + 3, Const::Nil);
            b.copy(r + 4, r + 3);
            b.copy(r + 5, if discarded { 0 } else { r + 2 });
            b.copy(r + 6, r + 1);
            b.emit(Op::Call {
                callee: r + 5, receiver: Some(r + 4), args: ir::Args::one(r + 6),
                results: Results::one(r + 5),
            });
            b.ret([r + 5]);
            let m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() };
            let f = &m.functions[0];
            let ends = ir::live::Ends::of(f);
            let clean = ir::live::Clean::of(f, &infer::module(&m)[0], &ends);
            let plan = Pack::path(&m, f, 7, &ends, &clean, Prefix::Literal);
            if discarded {
                assert!(plan.is_none());
            } else {
                let (p, written) = plan.unwrap();
                assert_eq!((p.start, p.capture, p.nil_receiver), (0, Some((0, false)), true));
                assert_eq!(Argument::read(&written, (r + 6) as u32), Argument::Fresh);
            }
        }
    }

    #[test]
    fn scalar_arguments_resolve_copies_and_reject_escaping_or_ambiguous_objects() {
        for (escape, second) in [(true, "right"), (false, "left"), (false, "right")] {
            let mut caller = ir::Builder::new("source", 3);
            let keys = caller.regs(4);
            let (record, alias, function) = (caller.reg(), caller.reg(), caller.regs(2));
            caller.constant(keys, Const::text("left"));
            caller.copy(keys + 1, 1);
            caller.constant(keys + 2, Const::text(second));
            caller.copy(keys + 3, 2);
            caller.emit(Op::New { dst: record, kind: abi::OBJECT, items: (keys..keys + 4).collect() });
            caller.copy(alias, record);
            caller.copy(function, 0);
            caller.copy(function + 1, alias);
            caller.call(function, function, [function + 1]);
            caller.ret([if escape { alias } else { function }]);
            let mut body = ir::Builder::new("select", 1);
            let value = body.reg();
            body.get_field(value, 0, "right");
            body.ret([value]);
            let m = ir::Module { init: vec![0], functions: vec![caller.finish().unwrap(), body.finish().unwrap()], ..Default::default() };
            let flows: Vec<_> = m.functions.iter().map(|f| Flow::of(f).unwrap()).collect();
            let types = infer::module(&m);
            let mut a = Analysis::new(&m, &flows, &types);
            let flow = a.flow(0, None).unwrap();
            let ends = ir::live::Ends::of(&m.functions[0]);
            let clean = ir::live::Clean::of(&m.functions[0], &types[0], &ends);
            let key = Key { unit: 1, project: true, args: vec![Some(Kind::Record(0))] };
            let plan = a.pack(0, 8, &flow, &key, &[function as u32 + 1], &ends, &clean);
            if escape || second == "left" { assert!(plan.is_none()); continue; }
            let (p, key, _) = plan.unwrap();
            assert_eq!((p.start, p.call, p.function, p.result), (4, 8, 0, function as u32));
            assert_eq!(p.dead, [record as u32, alias as u32, function as u32 + 1]);
            assert_eq!(p.values, [keys as u32 + 1, keys as u32 + 3]);
            let flow = a.flow(1, Some(&key)).unwrap();
            let (f, _) = lower(&mut a, &key, Kind::Num, &flow, None).unwrap();
            lumen_codegen::verify::verify(&f).unwrap();
            let mut env = BufferEnv { mem: vec![] };
            let right = (-0.0_f64).to_bits();
            assert_eq!(run(&f, &mut env, &[4, 31.0_f64.to_bits(), right]).unwrap(), [0, right]);
        }
    }

    fn consumer(last: &str, escape: bool, called: bool) -> Option<Unpack> {
        let mut b = ir::Builder::new("extract", 1);
        let (fun, alias, r, local) = (b.reg(), b.reg(), b.reg(), b.reg());
        b.copy(fun, 0);
        b.call(fun, fun, []);
        b.copy(alias, fun);
        let present = b.label();
        b.emit(Op::BranchNil { test: alias, when: false, empty: true, to: present });
        b.emit(Op::Fail { code: 7 });
        b.bind(present);
        b.get_field(r, alias, "west");
        b.copy(local, r);
        b.emit(Op::GetField { dst: r, on: alias, name: Const::text(last), called });
        if escape { b.ret([fun]); } else {
            b.binary(r, ir::Arith::Add, local, r);
            b.ret([r]);
        }
        let m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() };
        let f = &m.functions[0];
        let ends = ir::live::Ends::of(f);
        let clean = ir::live::Clean::of(f, &infer::module(&m)[0], &ends);
        let layout = Layout { rules: m.rules, names: vec![b"south", b"west"] };
        Unpack::plan(&m, f, 1, &layout, &ends, &clean)
    }

    #[test]
    fn extracting_columns_across_a_method_needs_an_independent_live_receiver() {
        for (alias, overwrite, twice) in [(false, false, false), (true, false, false), (false, true, false), (false, false, true)] {
            let mut b = ir::Builder::new("consume", 2);
            let f = b.regs(5);
            b.copy(f, 0);
            b.call(f, f, []);
            let read = Op::GetField { dst: f + 1, on: if alias { f } else { 1 }, name: Const::text("mix"), called: true };
            b.emit(read.clone());
            if twice { b.emit(read); }
            b.get_field(if overwrite { f + 1 } else { f + 2 }, f, "south");
            b.get_field(f + 3, f, "west");
            b.ret([f + 1, f + 3]);
            let m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() };
            let unit = &m.functions[0];
            let ends = ir::live::Ends::of(unit);
            let clean = ir::live::Clean::of(unit, &infer::module(&m)[0], &ends);
            let layout = Layout { rules: m.rules, names: vec![b"south", b"west"] };
            let plan = Unpack::plan(&m, unit, 1, &layout, &ends, &clean);
            if alias || overwrite || twice { assert!(plan.is_none()); continue; }
            let plan = plan.unwrap();
            let c = plan.called.unwrap();
            assert_eq!((c.pc, c.on, c.dst), (2, 1, f as u32 + 1));
            assert_eq!(plan.next, 5);
            assert_eq!(plan.writes[&(f as u32 + 2)], Some(0));
            assert_eq!(plan.writes[&(f as u32 + 3)], Some(1));
        }
    }

    #[test]
    fn interleaved_field_reads_require_numeric_inputs_and_nonthrowing_operators() {
        for (op, guarded, expect) in [
            (ir::Arith::Add, false, true), (ir::Arith::Mul, true, true),
            (ir::Arith::Div, true, false), (ir::Arith::Mod, false, false),
        ] {
            let mut b = ir::Builder::new("affine", 1);
            b.function().captures = 1;
            let fun = b.regs(4);
            b.copy(fun, 0);
            b.call(fun, fun, []);
            b.get_field(fun + 1, fun, "south");
            b.emit(Op::GetCapturedCell { dst: fun + 2, index: 0 });
            b.binary(fun + 1, op, fun + 1, fun + 2);
            b.get_field(fun + 3, fun, "west");
            b.ret([fun + 1, fun + 3]);
            let rules = if guarded { Rules::ZERO_DIVISION_THROWS } else { Rules::default() };
            let m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], rules, ..Default::default() };
            let f = &m.functions[0];
            let ends = ir::live::Ends::of(f);
            let clean = ir::live::Clean::of(f, &infer::module(&m)[0], &ends);
            let layout = Layout { rules, names: vec![b"south", b"west"] };
            let plan = Unpack::plan(&m, f, 1, &layout, &ends, &clean);
            assert_eq!(plan.is_some(), expect);
            if let Some(plan) = plan {
                assert_eq!(plan.next, 6);
                assert_eq!(plan.writes[&(fun as u32 + 1)], Some(3));
                assert_eq!(plan.writes[&(fun as u32 + 3)], Some(1));
                assert!(matches!(plan.derived.as_slice(), [
                    Derived::Capture { index: 0, by_value: false }, Derived::Binary(_, 0, 2),
                ]));
            }
        }
    }

    #[test]
    fn copied_arguments_and_extracted_fields_can_share_frame_slots() {
        let mut b = ir::Builder::new("compose", 3);
        let fun = b.regs(3);
        b.copy(fun, 0);
        b.copy(fun + 1, 1);
        b.copy(fun + 2, 2);
        b.call(fun, fun, [fun + 1, fun + 2]);
        b.get_field(fun + 1, fun, "other");
        b.ret([fun + 1]);
        let m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() };
        let f = &m.functions[0];
        let ends = ir::live::Ends::of(f);
        let clean = ir::live::Clean::of(f, &infer::module(&m)[0], &ends);
        let layout = Layout { rules: m.rules, names: vec![b"other"] };
        let (mut p, values) = Pack::copies(&m, f, 3, &[fun as u32 + 1, fun as u32 + 2], false, &ends, &clean).unwrap();
        let u = Unpack::plan(&m, f, 3, &layout, &ends, &clean).unwrap();
        p.consumed_by(&u);
        assert_eq!(values, [1, 2]);
        assert_eq!((p.start, u.next), (0, 5));
        assert_eq!(p.dead, [fun as u32 + 2]);
        assert_eq!(u.writes[&(fun as u32 + 1)], Some(0));
    }

    #[test]
    fn escaping_records_keep_declared_order_and_require_immediate_names_and_matching_rules() {
        let rules = Rules::default();
        let layout = Layout { rules, names: vec![b"west", b"east"] };
        assert_eq!(layout.materialize(rules, |name| if *name == Const::text("west") { 9 } else { 6 }), Some(vec![9, 6]));
        assert_eq!(layout.materialize(rules.with(Rules::FIELD_ROLES), |_| unreachable!()), None);
        for key in ["exceeds_short_budget".as_bytes(), "Δ".as_bytes()] {
            let other = Layout { rules, names: vec![b"x", key] };
            assert_eq!(other.materialize(rules, |_| unreachable!()), None);
        }
    }

    #[test]
    fn unpack_keeps_final_destinations_and_rejects_live_aliases_and_methods() {
        let plan = consumer("south", false, false).unwrap();
        assert_eq!(plan.next, 8);
        assert_eq!(plan.writes, BTreeMap::from([(1, None), (2, None), (3, Some(0)), (4, Some(1))]));
        assert!(consumer("south", true, false).is_none());
        assert!(consumer("east", false, false).is_none());
        assert!(consumer("south", false, true).is_none());
    }
}
