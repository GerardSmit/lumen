//! Statically bounded managed call graphs. Handlers are the frontend's
//! existing bytecode landing pads, including its finally dispatch. Only the
//! control transfer and ownership convention change at the native boundary.
use super::*;
use super::super::Flow;
use crate::bytecode::jit::analyze;

pub(super) const POINTERS: &[usize] = &[0, 1, 4];
const RECEIVER: u8 = 95;
const CALLABLE: u8 = 96;
const BOUND: u8 = 100;
// Each proven binding gets three arity tags and a distinct receiver
// marker. Two block parameters for the same incoming handle have different
// SSA names, so value-ID equality cannot establish the pair after a branch.
const BOUND_RECEIVER: u8 = BOUND + 3 * MAX_OWNERS as u8;
const STATIC: u8 = BOUND_RECEIVER + MAX_OWNERS as u8;
const _: () = assert!(STATIC as usize + MAX_BODIES <= 256);
const LOCAL: u32 = 1 << 26;
const ENV: usize = usize::MAX;

#[derive(Clone, Debug)]
pub enum ControlOp {
    /// A binding verified immutable by the frontend, never a dynamic lookup.
    Function { dst: usize, target: usize },
    /// Code/closure metadata consumed by the adapter. No runtime operation
    /// may observe this register until a new value has been defined.
    Metadata { dst: usize },
    /// A proven Callable.call access. Its next argument is the receiver.
    Method { dst: usize, src: usize },
    Closure { dst: usize, target: usize },
    /// A closed, stateless receiver without an observable constructor.
    Instance { dst: usize, class: usize },
    /// Bind one resolved method. The callee cannot observe its receiver.
    Member { dst: usize, src: usize, target: usize, window: bool },
    Read { dst: usize, outer: bool, field: usize },
    Write { src: usize, outer: bool, field: usize },
    Call { dst: usize, callee: usize, args: Vec<usize> },
    Throw { src: usize },
    /// The frontend proved an exact matching handler that never reads
    /// the exception. Construction and the ownership transfer still run.
    ThrowDiscarded { src: usize },
}

impl From<ControlOp> for ManagedOp {
    fn from(op: ControlOp) -> Self { Self::Control(op) }
}

impl ControlOp {
    pub(super) fn effects(&self, mut read: impl FnMut(usize), mut write: impl FnMut(usize)) {
        match *self {
            Self::Metadata { dst } | Self::Function { dst, .. } | Self::Closure { dst, .. } | Self::Read { dst, .. } => write(dst),
            Self::Instance { dst, class: src } | Self::Member { dst, src, window: false, .. } => {
                read(src);
                write(dst);
            }
            Self::Method { dst, src } | Self::Member { dst, src, window: true, .. } => {
                read(src);
                write(dst);
                write(dst+1);
            }
            Self::Call { dst, callee, ref args } => {
                read(callee);
                for &r in args { read(r); }
                write(dst);
            }
            Self::Write { src, .. } | Self::Throw { src } | Self::ThrowDiscarded { src } => read(src),
        }
    }

    pub(super) fn allocates(&self) -> bool { matches!(self, Self::Closure { .. } | Self::Member { .. }) }
}

/// One existing bytecode body plus proven facts supplied by its adapter.
/// A cell index names an entry parameter, in the order used by Read/Write.
/// A local closure may use one enclosing activation as its environment.
pub struct ManagedBody<'a, L: Lang> {
    pub proto: &'a Proto<L>,
    pub params: Range<usize>,
    pub ops: BTreeMap<usize, ManagedOp>,
    pub cells: Vec<usize>,
    pub outer_cells: usize,
    pub owned_result: bool,
}

impl<'a, L: Lang> ManagedBody<'a, L> {
    pub fn new(proto: &'a Proto<L>, params: Range<usize>) -> Self {
        Self { proto, params, ops: BTreeMap::new(), cells: vec![], outer_cells: 0, owned_result: false }
    }
}

fn signature() -> Signature {
    use Type::*;
    Signature::new(vec![I64, I64, F64, F64, I64], vec![I32])
}

fn shape(count: usize) -> Result<Shape, String> {
    // Capture records are private to the graph and never accepted as a
    // user record parameter. No code address is part of the descriptor.
    if count == 0 || count > 16 { return Err("unsupported capture layout".into()); }
    Shape::new(2047, count as u32, 0).ok_or_else(|| "invalid capture descriptor".into())
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Handler { pc: usize, reg: usize }

fn handlers<L: Lang>(body: &ManagedBody<'_, L>) -> Result<BTreeMap<usize, Handler>, String> {
    let mut pending = BTreeMap::from([(0usize, Vec::<Handler>::new())]);
    let mut result = BTreeMap::new();
    for (pc, i) in body.proto.insns() {
        let Some(mut stack) = pending.remove(&pc) else { continue };
        let mut edge = |dest: usize, s: &[Handler]| -> Result<(), String> {
            if dest <= pc || dest > body.proto.code.len() {
                return Err("unbounded managed control flow".into());
            }
            if pending.get(&dest).is_some_and(|prev| prev != s) {
                return Err(format!("conflicting active handlers at pc {dest}"));
            }
            pending.entry(dest).or_insert_with(|| s.to_vec());
            Ok(())
        };
        if let Some(&pad) = stack.last() { result.insert(pc, pad); }
        match i.op() {
            Some(Op::PushHandler) => {
                let target = i.target(pc).ok_or("missing handler address")?;
                // Entering a catch removes the protected region itself.
                edge(target, &stack)?;
                if stack.len() >= 16 { return Err("too many nested managed handlers".into()); }
                stack.push(Handler { pc: target, reg: i.a() });
            }
            Some(Op::PopHandler) => { stack.pop().ok_or("unbalanced handler exit")?; }
            _ => {}
        }
        if matches!(body.ops.get(&pc), Some(ManagedOp::Control(ControlOp::Throw { .. } | ControlOp::ThrowDiscarded { .. }))) {
            continue;
        }
        for dest in analyze::flow(body.proto, pc, &i).0 { edge(dest, &stack)?; }
    }
    Ok(result)
}

pub(super) struct Plan {
    pub(super) local: Option<u32>,
    pub(super) owned_result: bool,
    pub(super) cells: Vec<usize>,
    arities: Vec<usize>,
    handlers: BTreeMap<usize, Handler>,
    bindings: BTreeMap<usize, u8>,
    outer_cells: usize,
    own: Option<Value>,
    outer: Option<Value>,
}

/// Normal form of one protected comparison and two value returns. All
/// indices address public scalar arguments. Each adapter proves its own
/// handler and binding rules before discarding the caught value.
pub struct CaughtReturn {
    pub test: usize,
    pub branch: Op,
    pub limit: f64,
    pub success: usize,
    pub caught: usize,
    pub line: u32,
    /// Message and language units when the error has a literal payload.
    pub message: Option<(u32, Vec<u8>)>,
}

impl Compiler {
    pub fn add_caught_return<L: Lang>(
        &mut self, lang: &L, p: &Proto<L>, data: L::ProtoData, proof: CaughtReturn,
    ) -> Result<(), String> {
        use crate::bytecode::Builder;
        let CaughtReturn { test, branch, limit, success, caught, line, message } = proof;
        let n = usize::from(p.nparams);
        if p.vararg || n > 2 || [test, success, caught].iter().any(|&r| r >= n)
            || !matches!(branch, Op::JumpIfLt | Op::JumpIfLe | Op::JumpIfGt | Op::JumpIfGe | Op::JumpIfEq)
            || !limit.is_finite()
        {
            return Err("invalid closed handler condition or return".into());
        }
        let mut b = Builder::<L>::new(&p.name, p.nparams, false);
        let temp = p.nparams;
        b.line(line);
        let catch = b.jump(Op::PushHandler, temp);
        let k = b.konst(L::from_num(limit));
        b.load_k(temp, k);
        let take = b.cmp_jump(branch, test as u8, temp, false);
        b.abc(Op::PopHandler, 0, 0, 0);
        b.abc(Op::Return, success as u8, 2, 0);
        let invalid = |e| format!("invalid closed handler: {e:?}");
        b.here(take).map_err(invalid)?;
        let make = b.abc(Op::Move, temp, test as u8, 0);
        let raise = b.abc(Op::Return, temp, 2, 0);
        b.here(catch).map_err(invalid)?;
        b.abc(Op::Return, caught as u8, 2, 0);
        let normalized = b.finish(data).map_err(invalid)?;
        normalized.set_param_guards(p.param_guards());
        let mut body = ManagedBody::new(&normalized, 0..n);
        body.ops.insert(make, match message {
            Some((mode, bytes)) => ManagedOp::Text { dst: n, mode, bytes },
            None => ManagedOp::Record { dst: n, class: None, shape: Shape::new(2046, 0, 0).unwrap() },
        });
        body.ops.insert(raise, ControlOp::ThrowDiscarded { src: n }.into());
        self.add_control(lang, &[body], 0)
    }

    pub fn add_control<L: Lang>(
        &mut self, lang: &L, bodies: &[ManagedBody<'_, L>], root: usize,
    ) -> Result<(), String> {
        let entry = bodies.get(root).ok_or("missing managed entry")?;
        if !self.wants_function(&entry.proto.name) { return Ok(()); }
        if self.managed != Some(false) || entry.outer_cells != 0 || bodies.len() > MAX_BODIES {
            return Err("invalid managed call graph or observer".into());
        }
        let mut order = Order::default();
        let height = order.visit(bodies, root, &|body| {
            if body.params.len() > 2 || body.cells.len() > 16 ||
                body.cells.iter().any(|r| !body.params.contains(r)) ||
                body.cells.iter().collect::<BTreeSet<_>>().len() != body.cells.len() {
                return Err("expected up to two double parameters and unique captured parameters".into());
            }
            let mut result = Vec::new();
            for op in body.ops.values() {
                let (target, closure) = match op {
                    ManagedOp::Control(ControlOp::Function { target, .. }) => (*target, false),
                    ManagedOp::Control(ControlOp::Closure { target, .. } | ControlOp::Member { target, .. }) =>
                        (*target, true),
                    _ => continue,
                };
                let callee = bodies.get(target).ok_or("unknown managed callee")?;
                if callee.owned_result || callee.outer_cells != if closure { body.cells.len() } else { 0 } {
                    return Err("incompatible managed callee or capture shape".into());
                }
                result.push((target, closure));
            }
            Ok(result)
        })?;
        let mut services = Services::default();
        let arities: Vec<_> = bodies.iter().map(|b| b.params.len()).collect();
        for n in order.steps {
            let body = &bodies[n];
            let local = (n != root).then_some(LOCAL + n as u32);
            let mut bindings = BTreeMap::new();
            for (&pc, op) in &body.ops {
                if matches!(op, ManagedOp::Control(ControlOp::Method { .. }
                    | ControlOp::Member { window: true, .. })) {
                    if bindings.len() == MAX_OWNERS { return Err("too many bound method sites".into()); }
                    bindings.insert(pc, bindings.len() as u8);
                }
                if !matches!(op, ManagedOp::Control(ControlOp::Call { .. })) { continue; }
                let i = body.proto.insn(pc).ok_or("invalid managed call site")?;
                if i.op() == Some(Op::Call) && i.c() != 2 {
                    let after = pc + i.len as usize;
                    if i.c() != 0 || !body.proto.insn(after).is_some_and(|ret|
                        ret.op() == Some(Op::Return) && ret.a() == i.a() && ret.b() == 0) {
                        return Err("managed call requires exactly one result".into());
                    }
                }
            }
            let plan = Plan {
                local, arities: arities.clone(), handlers: handlers(body)?, bindings,
                cells: body.cells.clone(), outer_cells: body.outer_cells,
                owned_result: body.owned_result, own: None, outer: None,
            };
            let types = vec![Type::F64; body.params.len()];
            self.emit_managed(lang, body.proto, body.params.clone(), Some(&types),
                |pc, _| Ok(body.ops.get(&pc).cloned()), &mut services, Some(plan))?;
            if order.callbacks.contains(&n) {
                let id = local.ok_or("cannot capture the exported function")?;
                self.module.callback(id, id, &signature(), POINTERS)?;
            }
        }
        self.max_frames = Some(height);
        Ok(())
    }
}

impl Region<'_> {
    pub(super) fn open_activation<L: Lang>(
        &mut self, b: &mut FunctionBuilder<'_>, regs: &Regs, incoming: Option<Value>,
    ) -> Result<(), String> {
        let plan = self.plan.as_mut().unwrap();
        plan.outer = incoming;
        if plan.cells.is_empty() { return Ok(()); }
        let cells = plan.cells.clone();
        let desc = b.iconst(Type::I32, shape(cells.len())?.word() as i64);
        let env = self.acquire(b, ENV, Helper::RecordNew, &[desc], OBJECT)?.v;
        self.plan.as_mut().unwrap().own = Some(env);
        for (i, r) in cells.into_iter().enumerate() {
            let field = b.iconst(Type::I32, i as i64);
            let value = kernel::number::<L>(b, regs, r, Type::F64)?;
            self.checked(b, Helper::RecordSet, &[self.ctx, env, desc, field, value])?;
        }
        Ok(())
    }

    fn cells(&self, b: &mut FunctionBuilder<'_>, outer: bool, field: usize)
        -> Result<[Value; 3], String>
    {
        let plan = self.plan.as_ref().unwrap();
        let (env, count) = if outer { (plan.outer, plan.outer_cells) } else { (plan.own, plan.cells.len()) };
        if field >= count { return Err("unbound captured cell".into()); }
        let desc = b.iconst(Type::I32, shape(count)?.word() as i64);
        let index = b.iconst(Type::I32, field as i64);
        Ok([env.ok_or("missing capture environment")?, desc, index])
    }

    pub(super) fn return_closure(
        &mut self, b: &mut FunctionBuilder<'_>, regs: &Regs, r: usize,
    ) -> Result<(), String> {
        let value = regs[r].filter(|a| (CALLABLE..=CALLABLE+2).contains(&a.tag))
            .ok_or("expected an owned closure on every exit")?;
        // Never publish to the caller until all fallible work has succeeded.
        self.checked(b, Helper::Poll, &[self.ctx])?;
        self.checked(b, Helper::Retain, &[self.ctx, value.v, self.output])?;
        self.release(b)?;
        let ok = b.iconst(Type::I32, 0);
        b.ret(&[ok]);
        Ok(())
    }

    pub(in super::super) fn exception_edge(&self, pc: usize) -> Option<(usize, usize)> {
        let pad = self.plan.as_ref()?.handlers.get(&pc)?;
        match self.ops.get(&pc)? {
            ManagedOp::Control(ControlOp::Call { .. } | ControlOp::Throw { .. }
                | ControlOp::ThrowDiscarded { .. }) => Some((pad.pc, pad.reg)),
            _ => None,
        }
    }

    fn propagate<L: Lang>(
        &mut self, b: &mut FunctionBuilder<'_>, regs: &Regs, flow: &mut Flow<'_>,
        pc: usize, status: Value, discarded: bool,
    ) -> Result<(), String> {
        if let Some(&pad) = self.plan.as_ref().unwrap().handlers.get(&pc) {
            let exception = b.iconst(Type::I32, aot_abi::EXCEPTION as i64);
            let may_catch = b.icmp(IntCC::Eq, status, exception);
            let claim = b.create_block();
            let cleanup = b.create_block();
            b.brif(may_catch, claim, &[], cleanup, &[]);
            b.switch_to_block(claim);
            let mut landing = *regs;
            if discarded {
                // Claim and release the pending count before the catch.
                // The original owner is still in the cleanup frame.
                let empty = b.iconst(Type::I64, 0);
                b.store(MemKind::I64, self.scratch, empty, 0);
                self.checked(b, Helper::CatchObject, &[self.ctx, self.scratch])?;
                self.release_slot(b, self.scratch)?;
                landing[pad.reg] = None;
            } else {
                // The catch owns the number in SSA. A rethrow publishes it
                // again and a finally block can replace this outcome.
                self.checked(b, Helper::CatchNumber, &[self.ctx, self.scratch])?;
                let value = b.load(MemKind::F64, self.scratch, 0);
                landing[pad.reg] = Some(Arg { v: value, tag: kernel::repr::<L>(Type::F64)?.0 });
            }
            let (to, args) = flow.edge(b, pad.pc, &landing)?;
            b.jump(to, &args);
            b.switch_to_block(cleanup);
        }
        self.release(b)?;
        b.ret(&[status]);
        Ok(())
    }

    /// Some(true) terminates the current path. Some(false) resumes at the
    /// next bytecode instruction. None leaves the operation to scalar/storage.
    pub(in super::super) fn control<L: Lang>(
        &mut self, b: &mut FunctionBuilder<'_>, regs: &mut Regs, flow: &mut Flow<'_>,
        pc: usize, i: &Insn,
    ) -> Result<Option<bool>, String> {
        let Some(plan) = &self.plan else { return Ok(None) };
        if matches!(i.op(), Some(Op::PushHandler | Op::PopHandler)) {
            return Ok(Some(false));
        }
        let Some(ManagedOp::Control(op)) = self.ops.get(&pc).cloned() else { return Ok(None) };
        let number = kernel::number::<L>;
        let double = |v| Ok::<_, String>(Arg { v, tag: kernel::repr::<L>(Type::F64)?.0 });
        let put = |regs: &mut Regs, r: usize, arg| -> Result<(), String> {
            *regs.get_mut(r).ok_or("invalid control destination")? = Some(arg);
            Ok(())
        };
        let binding = plan.bindings.get(&pc).copied();
        let bound = |regs: &mut Regs, dst: usize, f: Arg| {
            let site = binding.ok_or("missing bound method site")?;
            put(regs, dst, Arg { tag: BOUND + 3 * site + (f.tag - CALLABLE), ..f })?;
            put(regs, dst + 1, Arg { tag: BOUND_RECEIVER + site, ..f })
        };
        match op {
            ControlOp::Metadata { dst } => {
                *regs.get_mut(dst).ok_or("invalid metadata register")? = None;
            }
            ControlOp::Method { dst, src } => {
                let f = regs.get(src).copied().flatten()
                    .filter(|f| (CALLABLE..=CALLABLE+2).contains(&f.tag))
                    .ok_or("method lookup on an unproven closure")?;
                bound(regs, dst, f)?;
            }
            ControlOp::Function { dst, target } => {
                let v = b.iconst(Type::I32, target as i64);
                put(regs, dst, Arg { v, tag: STATIC + target as u8 })?;
            }
            ControlOp::Instance { dst, class } => {
                let v = regs.get(class).copied().flatten().filter(|v| v.tag == CLASS)
                    .ok_or("instance requires a proven class")?;
                put(regs, dst, Arg { tag: RECEIVER, ..v })?;
            }
            ControlOp::Closure { dst, target } | ControlOp::Member { dst, target, .. } => {
                if let ControlOp::Member { src, .. } = op {
                    if !regs.get(src).copied().flatten().is_some_and(|v| v.tag == RECEIVER) {
                        return Err("unproven stateless receiver".into());
                    }
                }
                let arity = plan.arities[target];
                let env = plan.own.unwrap_or_else(|| b.iconst(Type::I64, 0));
                let code = b.symbol_addr(LOCAL + target as u32);
                let sig = b.iconst(Type::I32, aot_abi::call_signature(arity).unwrap() as i64);
                let fun = self.acquire(b, pc, Helper::Bind, &[env, sig, code], CALLABLE + arity as u8)?;
                if matches!(op, ControlOp::Member { window: true, .. }) {
                    bound(regs, dst, fun)?;
                } else {
                    put(regs, dst, fun)?;
                }
            }
            ControlOp::Read { dst, outer, field } => {
                let [env, desc, index] = self.cells(b, outer, field)?;
                self.checked(b, Helper::RecordGet, &[self.ctx, env, desc, index, self.scratch])?;
                put(regs, dst, double(b.load(MemKind::F64, self.scratch, 0))?)?;
            }
            ControlOp::Write { src, outer, field } => {
                let [env, desc, index] = self.cells(b, outer, field)?;
                let v = number(b, regs, src, Type::F64)?;
                self.checked(b, Helper::RecordSet, &[self.ctx, env, desc, index, v])?;
            }
            ControlOp::ThrowDiscarded { src } => {
                let handle = regs.get(src).copied().flatten().filter(|v| matches!(v.tag, OBJECT | TEXT))
                    .ok_or("throw requires a proven exception payload")?;
                if !plan.handlers.contains_key(&pc) { return Err("unmatched discarded throw".into()); }
                let status = self.call(b, Helper::ThrowObject, &[self.ctx, handle.v])?[0];
                self.propagate::<L>(b, regs, flow, pc, status, true)?;
                return Ok(Some(true));
            }
            ControlOp::Throw { src } => {
                let value = number(b, regs, src, Type::F64)?;
                let status = self.call(b, Helper::ThrowNumber, &[self.ctx, value])?[0];
                self.propagate::<L>(b, regs, flow, pc, status, false)?;
                return Ok(Some(true));
            }
            ControlOp::Call { dst, callee, args } => {
                let fun = regs.get(callee).copied().flatten().ok_or("unresolved managed call")?;
                let mut args = args.into_iter();
                let tag = if (BOUND..BOUND_RECEIVER).contains(&fun.tag) {
                    let site = (fun.tag - BOUND) / 3;
                    if args.next() != Some(callee + 1)
                        || !regs.get(callee + 1).copied().flatten().is_some_and(|r| r.tag == BOUND_RECEIVER + site)
                    {
                        return Err("missing bound receiver".into());
                    }
                    CALLABLE + (fun.tag - BOUND) % 3
                } else {
                    fun.tag
                };
                let arity = args.len();
                let sig = aot_abi::call_signature(arity).ok_or("unsupported managed call arity")?;
                let mut lanes = [b.f64const(0.0); 2];
                for (lane, r) in args.enumerate() {
                    if r >= regs.len() { return Err("invalid argument register".into()); }
                    lanes[lane] = number(b, regs, r, Type::F64)?;
                }
                let [x, y] = lanes;
                let status = if tag == CALLABLE + arity as u8 {
                    let sig = b.iconst(Type::I32, sig as i64);
                    self.call(b, Helper::Invoke, &[self.ctx, fun.v, sig, x, y, self.scratch])?[0]
                } else if let Some(index) = tag.checked_sub(STATIC) {
                    if plan.arities.get(index as usize) != Some(&arity) {
                        return Err("different static call signature".into());
                    }
                    let target = b.func.import_function(signature(), LOCAL + index as u32);
                    let env = b.iconst(Type::I64, 0);
                    b.call_fn(target, &[self.ctx, env, x, y, self.scratch])[0]
                } else {
                    return Err("unproven closure or different call signature".into());
                };
                let ok = b.iconst(Type::I32, aot_abi::OK as i64);
                let success = b.icmp(IntCC::Eq, status, ok);
                let normal = b.create_block();
                let exceptional = b.create_block();
                b.brif(success, normal, &[], exceptional, &[]);
                b.switch_to_block(exceptional);
                self.propagate::<L>(b, regs, flow, pc, status, false)?;
                b.switch_to_block(normal);
                let value = b.load(MemKind::F64, self.scratch, 0);
                if i.op() == Some(Op::TailCall) || (i.op() == Some(Op::Call) && i.c() == 0) {
                    self.complete(b, value)?;
                    return Ok(Some(true));
                }
                put(regs, dst, double(value)?)?;
            }
        }
        Ok(Some(false))
    }
}

impl<'a, L: Lang> ManagedBody<'a, L> {
    /// Resolve a single literal closure whose bindings are immutable copies
    /// of entry parameters. Lua uses the VM capture words directly. A static
    /// GDScript lambda may additionally carry its unused class upvalue.
    pub fn lexical_pair(
        p: &'a Proto<L>, hidden: usize, class_upvalue: bool,
        mut adapter: impl FnMut(&Proto<L>, &Insn) -> Result<Option<ManagedOp>, String>,
    ) -> Result<[Self; 2], String> {
        use crate::bytecode::{CAPTURE_REG, CAPTURE_UPVAL};
        let mut sites = p.insns().filter(|(_, i)| i.op() == Some(Op::NewClosure));
        let (site, make) = sites.next().ok_or("missing closure")?;
        if sites.next().is_some() { return Err("multiple independent capture sets".into()); }
        let child = p.protos.get(make.du()).ok_or("missing lexical body")?;
        let mut entry = Self::new(p, hidden..usize::from(p.nparams));
        let mut inner = Self::new(child, hidden..usize::from(child.nparams));
        let mut fields = BTreeMap::new();
        for n in 0..usize::from(child.nupvals) {
            let capture = p.insn(site + 1 + n).filter(|i| i.op() == Some(Op::Capture))
                .ok_or("missing closure capture")?;
            if capture.a() == CAPTURE_UPVAL as usize && class_upvalue && n == 0 && capture.b() == 0 {
                // A use of the class will fail below. Its mere presence
                // does not imply a lookup or authorize a class method.
                continue;
            }
            if capture.a() != CAPTURE_REG as usize || !entry.params.contains(&capture.b()) {
                return Err("closure does not capture an entry parameter".into());
            }
            fields.insert(n, entry.cells.len());
            entry.cells.push(capture.b());
        }
        inner.outer_cells = entry.cells.len();
        for (pc, i) in p.insns() {
            let dst = i.a();
            let op = match i.op() {
                Some(Op::NewClosure) => Some(ControlOp::Closure { dst, target: 1 }.into()),
                Some(Op::Call | Op::TailCall) if i.b() > 0 => Some(ControlOp::Call {
                    dst, callee: dst, args: (dst+1..dst+i.b()).collect(),
                }.into()),
                _ => adapter(p, &i)?,
            };
            if pc < site && i.op() != Some(Op::Nop)
                && !matches!(&op, Some(ManagedOp::Control(ControlOp::Metadata { dst }))
                    if *dst == i.a() && !entry.params.contains(dst))
            {
                // GDScript coerces each declared float at entry. The ABI
                // already delivers an exact double, so conversion in place
                // preserves its bits. Keep the ordinary scalar type check.
                if !i.is_ext() || !matches!(L::jit_ext(&i), super::super::ExtJit::ToNum { dst, src }
                        if dst == src && entry.params.contains(&usize::from(dst))) {
                    return Err("closure creation preceded by an unproved write".into());
                }
            }
            if let Some(op) = op { entry.ops.insert(pc, op); }
        }
        for (pc, i) in child.insns() {
            let op = match i.op() {
                Some(Op::GetUpval) => Some(ControlOp::Read {
                    dst: i.a(), outer: true, field: *fields.get(&i.b()).ok_or("unproven closure upvalue")?,
                }.into()),
                _ => adapter(child, &i)?,
            };
            if let Some(op) = op { inner.ops.insert(pc, op); }
        }
        Ok([entry, inner])
    }
}
