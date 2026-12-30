//! Frame-free interpretation of a small, pure numeric callback. A language
//! opts in when it can omit the call frame, keeping its own safepoints and
//! argument-binding checks. No machine code or runtime feedback is required.
use super::{ArithOp, CmpOp, Insn, Lang, Op, Proto, CMP_NEGATE};
use std::cell::OnceCell;
use std::rc::Rc;

// Enough for both arguments of two child calls and a combining operation.
const MAX_OPS: usize = 8;

#[derive(Clone, Copy)]
enum Input {
    Arg(u8),
    Const(f64),
    Temp(u8),
}

#[derive(Clone, Copy)]
enum Expr {
    Arithmetic(ArithOp, Input, Input),
    Call(Insn, Input, Input),
}
use Expr::Arithmetic;

/// How many consecutive function entries and levels of nesting can be
/// interpreted without an observable entry hook, poll or depth check.
/// Both counts include the original call.
#[derive(Clone, Copy)]
pub struct CallBudget {
    entries: u32,
    depth: u32,
}

impl CallBudget {
    #[inline]
    pub fn new(entries: u32, depth: u32) -> Self {
        Self { entries, depth }
    }

    /// Intersect the VM's limits with the language's own limits.
    #[inline]
    pub fn limit(self, entries: u32, depth: u32) -> Self {
        Self::new(self.entries.min(entries), self.depth.min(depth))
    }
}

/// The branch must fall through to reach the prepared return expression.
struct Guard(CmpOp, Input, Input, bool);

enum ResultKind {
    Binary(ArithOp, u8, u8),
    Number(Input),
    Compare(CmpOp, Input, Input),
}

/// A verified straight-line arithmetic expression. The caller must enforce
/// normal call preconditions, including debugging, recursion and GC checks.
/// Inputs must be bound directly to the first `params` registers. Use only
/// where unboxed numbers round-trip exactly through the language's values.
pub struct NumericLeaf<L: Lang> {
    proto: Rc<Proto<L>>,
    plan: Rc<Plan>,
}

/// Stored on the shared prototype, including negative decisions. Never hold
/// a reference back to the prototype or its frontend from the cached plan.
pub(super) struct Plan {
    params: u8,
    guard: Option<Guard>,
    ops: Box<[Expr]>,
    result: ResultKind,
    // Decode the other branch only for a direct call that needs it.
    other: OnceCell<Option<Box<Plan>>>,
}

impl<L: Lang> NumericLeaf<L> {
    /// Resolve moves and constant operands once. Follow at most one
    /// conditional fallthrough and forward jumps to the return. Any call,
    /// upvalue, extension, typed operation or mutation on that path declines.
    pub fn prepare(p: &Rc<Proto<L>>, params: usize) -> Option<Self> {
        let plan = Plan::get(p, params)?.clone();
        Some(Self {
            proto: p.clone(),
            plan,
        })
    }

    /// Static part of the native recursive-call guard, which a call of [`Op::Running`] does not need.
    /// Never seed the runtime cache from a site's argument count. Only the language knows
    /// how many actual parameters precede its hidden registers.
    #[cfg(feature = "jit")]
    pub(super) fn may_recur(p: &Proto<L>, args: usize) -> bool {
        (1..=2).contains(&args)
            && args <= p.nparams as usize
            && p.code.len() <= 32
            && Plan::decode(p, args, false).is_some_and(|plan| plan.guard.is_some())
            && Plan::decode(p, args, true)
                .is_some_and(|other| other.ops.iter().any(|op| matches!(op, Expr::Call(load, ..) if !own(load))))
    }

    /// The same path for a direct interpreter call with a live closure.
    /// No reference-count changes are needed to consult the cached plan.
    #[inline]
    pub fn direct(p: &Proto<L>, params: usize, args: &[L::Value]) -> Option<L::Value> {
        Plan::get(p, params)?.eval_with::<L>(|i| L::num(args.get(i as usize)?))
    }

    /// Like [`Self::direct`], also allowing the other arm of a numeric
    /// conditional to make fixed-arity calls back to this same function.
    /// Returns the result and total number of entries to charge. The
    /// resolver must prove that a load reads the **same live closure**
    /// without effects, including any receiver supplied by the language.
    /// It must not re-enter the VM. No resolution is cached across calls.
    #[inline]
    pub fn direct_in(
        p: &Proto<L>,
        params: usize,
        args: &[L::Value],
        budget: CallBudget,
        same_callee: impl Fn(Insn) -> bool,
    ) -> Option<(L::Value, u32)> {
        if budget.entries == 0 || budget.depth == 0 {
            return None;
        }
        let plan = Plan::get(p, params)?;
        let arg = |i: u8| L::num(args.get(i as usize)?);
        if let Some(v) = plan.eval_with::<L>(arg) {
            return Some((v, 1));
        }
        let guard = plan.guard.as_ref()?;
        if !(1..=2).contains(&params) {
            return None;
        }
        let pair = [arg(0)?, if params == 2 { arg(1)? } else { 0.0 }];
        if guard.accepts(pair)? {
            return None;
        }
        let other = plan
            .other
            .get_or_init(|| Plan::decode(p, params, true).map(Box::new))
            .as_ref()?;
        // Pure arithmetic and reads of the same captured function cannot
        // change a binding. Validate each load once per uninterrupted run.
        let mut children = 0;
        for op in &other.ops {
            if let Expr::Call(load, ..) = op {
                if !own(load) && !same_callee(*load) {
                    return None;
                }
                children += 1;
            }
        }
        // A complete binary call tree of depth d needs 2^d - 1
        // entries. Stop a deep descent early rather than spending most
        // of a poll interval speculating a tree that cannot finish.
        let budget = if children == 2 {
            budget.limit(u32::MAX, budget.entries.saturating_add(1).ilog2())
        } else {
            budget
        };
        plan.interpret::<L>(other, guard, pair, budget)
    }

    /// A miss has no side effects. Run the normal call with the original
    /// arguments whenever a number check or the language arithmetic hook fails.
    #[inline]
    pub fn eval(&self, args: &[L::Value]) -> Option<L::Value> {
        if self.proto.debug.locked() {
            return None;
        }
        self.plan.eval_with::<L>(|i| L::num(args.get(i as usize)?))
    }

    /// Execute on numbers taken directly from dense or typed storage. The
    /// caller still supplies a safepoint for each successful invocation.
    #[inline]
    pub fn eval_numbers(&self, x: f64, y: f64) -> Option<L::Value> {
        if self.proto.debug.locked() {
            return None;
        }
        // The entire expression is frequently one binary operation on the
        // pair. Avoid re-decoding inputs in the inner loop of a comparator.
        if self.plan.guard.is_none() {
            if let ResultKind::Binary(op, a, b) = self.plan.result {
                if a < 2 && b < 2 {
                    let lhs = if a == 0 { x } else { y };
                    let rhs = if b == 0 { x } else { y };
                    return Some(L::from_num(L::arith_num(op, lhs, rhs)?));
                }
                return None;
            }
        }
        self.plan.eval_with::<L>(|i| match i {
            0 => Some(x),
            1 => Some(y),
            _ => None,
        })
    }

    /// The two arguments can be borrowed from disjoint locations, as in a
    /// sort comparator. No value clones are needed on the numeric path.
    #[inline]
    pub fn eval_pair(&self, x: &L::Value, y: &L::Value) -> Option<L::Value> {
        if self.proto.debug.locked() {
            return None;
        }
        self.plan.eval_with::<L>(|i| match i {
            0 => L::num(x),
            1 => L::num(y),
            _ => None,
        })
    }
}

/// Whether `load` gives the function that runs, whatever the language says of it.
#[inline(always)]
fn own(load: &Insn) -> bool {
    load.op() == Some(Op::Running)
}

impl Plan {
    #[inline]
    fn get<L: Lang>(p: &Proto<L>, params: usize) -> Option<&Rc<Self>> {
        if p.debug.locked() || params > p.nparams as usize {
            return None;
        }
        let plan = p
            .numeric
            .get_or_init(|| Self::decode(p, params, false).map(Rc::new))
            .as_ref()?;
        (plan.params as usize == params).then_some(plan)
    }

    fn decode<L: Lang>(p: &Proto<L>, params: usize, other: bool) -> Option<Self> {
        if p.vararg || p.bind || p.code.len() > 32 {
            return None;
        }
        let mut regs = [None; 256];
        for (i, reg) in regs.iter_mut().take(params).enumerate() {
            *reg = Some(Input::Arg(i as u8));
        }
        let k = |index| L::num(p.consts.get(index)?).map(Input::Const);
        let mut ops = Vec::new();
        let mut pc = 0;
        let mut guard = None;
        let mut callee: Option<(usize, Insn)> = None;
        let result = loop {
            let i = p.insn(pc)?;
            let at = pc;
            pc += i.len as usize;
            let (a, b, c) = (i.a(), i.b(), i.c());
            // Only a language-confirmed load may supply the next callee.
            // A receiver-bearing extension writes the pair at A and A+1.
            if other
                && guard.is_some()
                && (i.is_ext()
                    || (!L::CALL_RECEIVER
                        && matches!(i.op(), Some(Op::GetUpval | Op::GetUpvalCell | Op::Running))))
            {
                if callee.is_some() {
                    return None;
                }
                let func = a + usize::from(L::CALL_RECEIVER);
                regs.get_mut(a..=func)?.fill(None);
                callee = Some((func, i));
                continue;
            }
            let op = i.op()?;
            if let Some((func, _)) = callee {
                if op != Op::Call && (a == func || (L::CALL_RECEIVER && a + 1 == func)) {
                    return None;
                }
            }
            regs[a] = Some(match op {
                Op::Nop => continue,
                Op::Jump | Op::JumpX => {
                    let target = i.target(at)?;
                    if target <= at {
                        return None;
                    }
                    pc = target;
                    continue;
                }
                Op::JumpIfEq
                | Op::JumpIfNe
                | Op::JumpIfLt
                | Op::JumpIfLe
                | Op::JumpIfGt
                | Op::JumpIfGe
                    if guard.is_none() && ops.is_empty() && i.target(at)? > at =>
                {
                    guard = Some(Guard(
                        CmpOp::of(op)?,
                        regs[a]?,
                        regs[(i.aux & 0xff) as usize]?,
                        i.aux & CMP_NEGATE != 0,
                    ));
                    if other {
                        pc = i.target(at)?;
                    }
                    continue;
                }
                Op::Move => regs[b]?,
                Op::LoadInt => Input::Const(L::num(&L::from_int(i.d() as i64))?),
                Op::LoadK => k(i.du())?,
                Op::LoadKX => k(i.aux as usize)?,
                Op::Call if b == params + 1 && c == 2 && ops.len() < MAX_OPS => {
                    let (func, load) = callee.take()?;
                    if a != func || !(1..=2).contains(&params) {
                        return None;
                    }
                    let x = (*regs.get(a + 1)?)?;
                    let y = if params == 2 { (*regs.get(a + 2)?)? } else { x };
                    // The call consumes the receiver, callee and the argument
                    // window. No pre-call value above it can survive.
                    regs[a - usize::from(L::CALL_RECEIVER)..].fill(None);
                    let output = Input::Temp(ops.len() as u8);
                    ops.push(Expr::Call(load, x, y));
                    output
                }
                Op::Return if b == 2 => break ResultKind::Number(regs[a]?),
                Op::Eq | Op::Ne | Op::Lt | Op::Le | Op::Gt | Op::Ge => {
                    let ret = p.insn(pc)?;
                    if ret.op()? != Op::Return || ret.a() != a || ret.b() != 2 {
                        return None;
                    }
                    break ResultKind::Compare(CmpOp::of(op)?, regs[b]?, regs[c]?);
                }
                _ if ops.len() < MAX_OPS && op.reg_type().is_none() => {
                    let kind = ArithOp::of(op)?;
                    let rhs = if op.arithmetic_constant() { k(c)? } else { regs[c]? };
                    let output = Input::Temp(ops.len() as u8);
                    ops.push(Arithmetic(kind, regs[b]?, rhs));
                    output
                }
                _ => return None,
            });
        };
        if callee.is_some() || (other && guard.is_none()) {
            return None;
        }
        // Common arithmetic callbacks need neither a temporary array nor an
        // operation loop. Keep the argument order (including repeated inputs).
        let result = match (result, ops.as_slice()) {
            (
                ResultKind::Number(Input::Temp(0)),
                &[Arithmetic(op, Input::Arg(x), Input::Arg(y))],
            ) => {
                ops.clear();
                ResultKind::Binary(op, x, y)
            }
            (other, _) => other,
        };
        Some(Self {
            params: params as u8,
            guard,
            ops: ops.into(),
            result,
            other: OnceCell::new(),
        })
    }

    #[inline]
    fn eval_with<L: Lang>(&self, arg: impl Fn(u8) -> Option<f64>) -> Option<L::Value> {
        let get = |src: Input, temps: &[f64]| match src {
            Input::Arg(i) => arg(i),
            Input::Const(n) => Some(n),
            Input::Temp(i) => temps.get(i as usize).copied(),
        };
        // A guard precedes any arithmetic. An early return or a single
        // binary callback can finish without setting up temporary storage.
        if let Some(Guard(op, x, y, negate)) = self.guard {
            if op.num(get(x, &[])?, get(y, &[])?) != negate {
                return None;
            }
        }
        let finish = |temps: &[f64]| {
            Some(match self.result {
                ResultKind::Binary(op, x, y) => L::from_num(L::arith_num(op, arg(x)?, arg(y)?)?),
                ResultKind::Number(v) => L::from_num(get(v, temps)?),
                ResultKind::Compare(op, a, b) => {
                    L::from_bool(op.num(get(a, temps)?, get(b, temps)?))
                }
            })
        };
        if self.ops.is_empty() {
            return finish(&[]);
        }
        // A single operation, optionally followed by a comparison, needs
        // just one temporary. This also covers a constant on either side.
        if let [Arithmetic(op, a, b)] = self.ops.as_ref() {
            let v = L::arith_num(*op, get(*a, &[])?, get(*b, &[])?)?;
            return finish(&[v]);
        }
        let mut temps = [0.0; MAX_OPS];
        for (i, step) in self.ops.iter().enumerate() {
            let Arithmetic(op, a, b) = *step else {
                return None;
            };
            temps[i] = L::arith_num(op, get(a, &temps)?, get(b, &temps)?)?;
        }
        finish(&temps)
    }
}

impl Input {
    #[inline(always)]
    fn read(self, args: [f64; 2], temps: &[f64]) -> Option<f64> {
        match self {
            Self::Arg(i) => args.get(i as usize).copied(),
            Self::Const(k) => Some(k),
            Self::Temp(i) => temps.get(i as usize).copied(),
        }
    }
}

impl Guard {
    #[inline(always)]
    fn accepts(&self, pair: [f64; 2]) -> Option<bool> {
        let Self(op, x, y, negate) = *self;
        Some(op.num(x.read(pair, &[])?, y.read(pair, &[])?) == negate)
    }
}

impl Plan {
    /// Interpret a bounded tree of ordinary calls in evaluation order. No
    /// memoization, native recursion or heap allocation. These are speculative
    /// reads and numeric operations only. Exhausting either budget restarts
    /// the original call normally, with the original poll counters intact.
    fn interpret<L: Lang>(
        &self,
        other: &Self,
        guard: &Guard,
        args: [f64; 2],
        budget: CallBudget,
    ) -> Option<(L::Value, u32)> {
        const DEPTH: usize = 8;
        const ENTRIES: u32 = (1 << DEPTH) - 1;
        #[derive(Clone, Copy, Default)]
        struct Frame {
            args: [f64; 2],
            temps: [f64; MAX_OPS],
            pc: usize,
        }
        let mut frames = [Frame::default(); DEPTH];
        frames[0].args = args;
        let mut depth = 1;
        let mut entries = 1;
        let budget = budget.limit(ENTRIES, DEPTH as u32);
        loop {
            let frame = &mut frames[depth - 1];
            let pc = frame.pc;
            let read = |input: Input| input.read(frame.args, &frame.temps);
            if let Some(&step) = other.ops.get(pc) {
                let v = match step {
                    Arithmetic(op, x, y) => L::arith_num(op, read(x)?, read(y)?)?,
                    Expr::Call(_, x, y) => {
                        if depth >= budget.depth as usize || entries >= budget.entries {
                            return None;
                        }
                        entries += 1;
                        let pair = [read(x)?, read(y)?];
                        if !guard.accepts(pair)? {
                            let child = &mut frames[depth];
                            child.args = pair;
                            child.pc = 0;
                            depth += 1;
                            continue;
                        }
                        // A base case never makes another call.
                        match self.result {
                            ResultKind::Number(input) if self.ops.is_empty() => {
                                input.read(pair, &[])?
                            }
                            _ => L::num(&self.eval_with::<L>(|i| pair.get(i as usize).copied())?)?,
                        }
                    }
                };
                frame.temps[pc] = v;
                frame.pc += 1;
            } else {
                let result = match other.result {
                    ResultKind::Number(input) => read(input)?,
                    ResultKind::Binary(op, a, b) => {
                        L::arith_num(op, read(Input::Arg(a))?, read(Input::Arg(b))?)?
                    }
                    ResultKind::Compare(..) => return None,
                };
                depth -= 1;
                if depth == 0 {
                    return Some((L::from_num(result), entries));
                }
                let parent = &mut frames[depth - 1];
                parent.temps[parent.pc] = result;
                parent.pc += 1;
            }
        }
    }
}
