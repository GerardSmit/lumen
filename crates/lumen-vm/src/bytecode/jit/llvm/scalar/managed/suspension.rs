//! Split a proven scalar body into resumable segments. Each pause
//! commits only live numeric slots to the counted activation record.
//! Values with a different representation require a typed frame layout.
//! The dispatcher and factory are ordinary AOT functions. No bytecode,
//! target PC, native stack address or pointer to a result slot is saved.
use super::*;
use super::super::{parameters, step};
use crate::bytecode::jit::analyze;

const STEP: u32 = 1 << 27;
#[cfg(feature = "aot-delegation")]
const FACTORY: u32 = STEP + MAX_BODIES as u32;
const POINTERS: &[usize] = &[0, 1, 2, 6];
const PAUSES: usize = 32;
const TOKEN: u8 = 89;

#[derive(Clone, Debug)]
pub enum ResumeOp {
    /// A known marker. The frontend has proved the result cannot be
    /// observed except by its own pause instruction.
    Metadata { dst: usize },
    Numeric(ManagedOp),
    Pause { src: usize, dst: usize, reason: u32, next: usize },
    Throw { src: usize },
}

impl ResumeOp {
    fn effects(&self) -> Result<(RegSet, RegSet), String> {
        let (mut uses, mut defs) = (RegSet::default(), RegSet::default());
        let valid = |r| if r < 256 { Ok(r) } else { Err("invalid resume register") };
        match self {
            Self::Metadata { dst } => defs.insert(valid(*dst)?),
            Self::Numeric(op @ (ManagedOp::Alias { .. } | ManagedOp::Arithmetic { .. })) =>
                return Ok(op.effects()),
            Self::Numeric(_) => return Err("unsupported non-scalar suspension operand".into()),
            Self::Pause { src, dst, .. } => { uses.insert(valid(*src)?); defs.insert(valid(*dst)?); }
            Self::Throw { src } => uses.insert(valid(*src)?),
        }
        Ok((uses, defs))
    }
}

/// One frontend's evidence for a resumable entry. A pause's next pc is
/// the first instruction after the language-specific await protocol.
pub struct ResumeBody<'a, L: Lang> {
    pub proto: &'a Proto<L>,
    pub params: Range<usize>,
    pub mode: u32,
    pub ops: BTreeMap<usize, ResumeOp>,
    /// The frontend proved a single yield whose finally always replaces
    /// the completion. Its continuation handles next, throw and close alike.
    pub unconditional_cleanup: bool,
    #[cfg(feature = "aot-delegation")]
    delegates: BTreeMap<usize, usize>,
}

impl<'a, L: Lang> ResumeBody<'a, L> {
    pub fn new(proto: &'a Proto<L>, params: Range<usize>, mode: u32) -> Self {
        Self {
            proto, params, mode, ops: BTreeMap::new(), unconditional_cleanup: false,
            #[cfg(feature = "aot-delegation")]
            delegates: BTreeMap::new(),
        }
    }

    /// Verify the common single-argument call window. The frontend is
    /// responsible for proving the binding and the protocol that consumes
    /// the result. No instruction here may replace or leak the callee.
    pub fn scalar_call(&mut self, definition: usize, window: usize) -> Result<(usize, usize), String> {
        let p = self.proto;
        let load = p.insn(definition).ok_or("missing suspension binding")?;
        let mut pc = definition + usize::from(load.len);
        let mut filled = false;
        while let Some(i) = p.insn(pc) {
            let next = pc + usize::from(i.len);
            match i.op() {
                Some(Op::Move) if i.a() == window + 1 && i.b() != window => filled = true,
                Some(Op::Call) if filled && i.a() == window && i.b() == 2 && i.c() == 2 => {
                    self.ops.insert(definition, ResumeOp::Metadata { dst: window });
                    return Ok((pc, next));
                }
                _ => return Err(format!("unproved suspension call at pc {pc} (window {window}, {i:?})")),
            }
            pc = next;
        }
        Err("escaping suspension binding".into())
    }

    /// The frontend proved an immutable, local factory followed immediately
    /// by delegation. The child is constructed only on this execution path.
    #[cfg(feature = "aot-delegation")]
    pub fn delegate(&mut self, pc: usize, target: usize, src: usize, dst: usize, next: usize) {
        self.delegates.insert(pc, target);
        self.ops.insert(pc, ResumeOp::Pause { src, dst, next, reason: aot_abi::YIELDED });
    }

    fn layout(&self) -> Result<Layout, String> {
        let p = self.proto;
        let mut code = vec![];
        let mut pc = 0;
        loop {
            let insn = p.insn(pc).ok_or("missing resumable instruction or return")?;
            let next = pc + usize::from(insn.len);
            code.push((pc, insn));
            match self.ops.get(&pc) {
                Some(ResumeOp::Pause { next: resume, reason, .. }) => {
                    let allowed = match *reason {
                        aot_abi::YIELDED => matches!(self.mode, aot_abi::GENERATOR | aot_abi::COROUTINE),
                        aot_abi::WAITING => self.mode != aot_abi::GENERATOR,
                        aot_abi::READY_JOB => self.mode == aot_abi::PROMISE,
                        _ => false,
                    };
                    if !allowed || *resume < next { return Err("invalid suspension edge".into()); }
                    pc = *resume;
                    continue;
                }
                Some(ResumeOp::Throw { .. }) => break,
                None if insn.op() == Some(Op::Return) => break,
                None if insn.target(pc).is_some() =>
                    return Err(format!("branch at pc {pc} needs a resumable control-flow graph")),
                _ => {}
            }
            pc = next;
        }
        let mut live = RegSet::default();
        let mut saves = BTreeMap::new();
        let mut width = self.params.len();
        for &(pc, ref insn) in code.iter().rev() {
            let op = self.ops.get(&pc);
            let (reads, writes) = if let Some(op) = op {
                op.effects()?
            } else {
                analyze::op_use_kill(p, insn, p.max_stack as usize)
            };
            let through = live.minus(&writes);
            if matches!(op, Some(ResumeOp::Pause { .. })) {
                let slots: Vec<_> = through.iter().collect();
                width = width.max(slots.len());
                saves.insert(pc, slots);
            }
            live = reads.union(&through);
        }
        if self.unconditional_cleanup && (self.mode != aot_abi::GENERATOR || saves.len() != 1) {
            return Err("unconditional cleanup requires a single generator yield".into());
        }
        if saves.len() > PAUSES { return Err("too many suspension points".into()); }
        if saves.is_empty() && !matches!(self.mode, aot_abi::PROMISE | aot_abi::TASK) {
            return Err("no suspension point in the requested entry".into());
        }
        let shape = Shape::new(2046, width as u32, 0).ok_or("more than 16 live suspension slots")?;
        Ok(Layout { code, saves, shape })
    }
}

struct Layout {
    code: Vec<(usize, Insn)>,
    saves: BTreeMap<usize, Vec<usize>>,
    shape: Shape,
}

impl Compiler {
    pub fn select_resume(&mut self, mode: u32, wake_input: Option<usize>) -> Result<(), String> {
        if self.managed != Some(false) || !matches!(mode, aot_abi::GENERATOR | aot_abi::COROUTINE |
            aot_abi::TASK | aot_abi::PROMISE) {
            return Err("invalid managed suspension options".into());
        }
        self.suspension = Some(mode);
        self.wake_input = wake_input;
        Ok(())
    }

    pub fn resume_mode(&self) -> Option<u32> { self.suspension }

    pub fn add_resumable<L: Lang>(&mut self, body: ResumeBody<'_, L>) -> Result<(), String> {
        if !self.wants_function(&body.proto.name) { return Ok(()); }
        #[cfg(feature = "aot-delegation")]
        if !body.delegates.is_empty() { return Err("missing delegated resume bodies".into()); }
        self.emit_resumable(&body, 0, true, &mut Services::default())
    }

    #[cfg(feature = "aot-delegation")]
    pub fn add_resume_graph<L: Lang>(&mut self, bodies: &[ResumeBody<'_, L>], root: usize) -> Result<(), String> {
        let entry = bodies.get(root).ok_or("missing suspension entry")?;
        if !self.wants_function(&entry.proto.name) { return Ok(()); }
        if bodies.len() > MAX_BODIES { return Err("too many suspended functions".into()); }
        let mut order = Order::default();
        let height = order.visit(bodies, root, &|body| {
            let mut edges = Vec::new();
            for (&pc, &target) in &body.delegates {
                let child = bodies.get(target).ok_or("unresolved delegated call")?;
                if child.unconditional_cleanup || body.unconditional_cleanup {
                    return Err("unproved delegated cleanup protocol".into());
                }
                if !matches!(body.ops.get(&pc), Some(ResumeOp::Pause { .. })) ||
                    !matches!(body.mode, aot_abi::GENERATOR | aot_abi::COROUTINE) ||
                    child.mode != body.mode || child.params.len() != 1 || self.wake_input.is_some() {
                    return Err("expected a direct scalar call in the same coroutine mode".into());
                }
                edges.push((target, false));
            }
            Ok(edges)
        })?;
        let mut services = Services::default();
        for n in order.steps {
            self.emit_resumable(&bodies[n], n as u32, n == root, &mut services)?;
        }
        self.max_frames = Some(height.max(self.max_frames.unwrap_or(1)));
        Ok(())
    }

    fn emit_resumable<L: Lang>(
        &mut self, body: &ResumeBody<'_, L>, index: u32, root: bool, services: &mut Services,
    ) -> Result<(), String> {
        let p = body.proto;
        if self.suspension != Some(body.mode) || self.managed != Some(false) {
            return Err(format!("suspension mode does not match {}", p.name));
        }
        let symbol = if root { self.export_symbol(&p.name)? } else { &p.name };
        let wake = self.wake_input;
        if let Some(index) = wake {
            if index >= body.params.len() || p.param_guards().get(body.params.start + index).copied().unwrap_or(0) != 0 {
                return Err("awaitable must be an unguarded parameter".into());
            }
        }
        let types = if root { self.params.as_deref() } else { Some(&[Type::F64][..]) };
        let params = parameters(p, body.params.clone(), types, None,
            L::DYNAMIC_NUMBER_PARAMS || wake.is_some())?;
        if params.iter().any(|(t, _)| *t != Type::F64) {
            return Err("resume entries currently take double parameters".into());
        }
        let layout = body.layout()?;
        if wake.is_some() && !body.ops.values().any(|op| matches!(op,
            ResumeOp::Pause { reason: aot_abi::WAITING | aot_abi::READY_JOB, .. })) {
            return Err("no await for the host completion".into());
        }
        let step_id = STEP + index;
        self.resume_entry(body, &layout, services, step_id)?;
        let mut sig = Signature::new(vec![Type::I64], vec![Type::I32]);
        sig.params.extend(params.iter().map(|(ty, _)| ty));
        let out = sig.params.len();
        sig.params.push(Type::I64);
        let mut private = sig.clone();
        private.params.push(Type::I64);
        let mut f = Function::new(symbol, private);
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let args = b.block_params(entry).to_vec();
        let ctx = args[0];
        let frame = args[out + 1];
        let mut region = Region::new(&mut self.module, services, ctx, args[out], frame);
        let zero = b.iconst(Type::I64, 0);
        b.store(MemKind::I64, frame, zero, 0);
        region.owners.insert(0, frame);
        let shape = b.iconst(Type::I32, layout.shape.word() as i64);
        let bank = region.acquire(&mut b, 0, Helper::FrameBank, &[shape], OBJECT)?.v;
        for (index, &arg) in args[1..out].iter().enumerate() {
            let index = b.iconst(Type::I32, index as i64);
            region.checked(&mut b, Helper::RecordSet, &[ctx, bank, shape, index, arg])?;
        }
        let callback = b.symbol_addr(step_id);
        let mode = b.iconst(Type::I32, body.mode as i64);
        region.checked(&mut b, Helper::FrameNew, &[ctx, bank, mode, callback, args[out]])?;
        region.release(&mut b)?;
        let ok = b.iconst(Type::I32, 0);
        b.ret(&[ok]);
        #[cfg(feature = "aot-delegation")]
        if !root {
            return self.module.define_local(FACTORY + index, &f, &[0, out], &[], 8, true);
        }
        self.module.define_aligned(symbol, &f, &[(0, 1), (out, 1)], 8)?;
        self.pointer_params.insert(0, "LumenContext*".into());
        self.pointer_params.insert(out, "LumenHandle**".into());
        self.exported = Some((symbol.to_owned(), sig));
        self.max_frames = Some(if matches!(body.mode, aot_abi::TASK | aot_abi::PROMISE) { 2 } else { 1 });
        self.compiled += 1;
        Ok(())
    }

    fn resume_entry<L: Lang>(
        &mut self, body: &ResumeBody<'_, L>, layout: &Layout, services: &mut Services, step_id: u32,
    ) -> Result<(), String> {
        use Type::{I32, I64, F64};
        let sig = Signature::new(vec![I64, I64, I64, I32, I32, F64, I64], vec![I32]);
        let mut private = sig.clone();
        private.params.push(I64);
        let mut f = Function::new("resume", private);
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let args = b.block_params(entry);
        let (ctx, frame, bank, pc, action, sent, output, scratch) =
            (args[0], args[1], args[2], args[3], args[4], args[5], args[6], args[7]);
        let mut region = Region::new(&mut self.module, services, ctx, output, scratch);
        let shape = b.iconst(I32, layout.shape.word() as i64);
        let tag = kernel::repr::<L>(F64)?.0;
        // The driver handles close and throw before the first step. Once
        // parked, a proved unconditional finally consumes every completion.
        if !body.unconditional_cleanup {
            let next = b.iconst(I32, aot_abi::NEXT as i64);
            let run = b.icmp(IntCC::Eq, action, next);
            let start = b.create_block();
            let abrupt = b.create_block();
            b.brif(run, start, &[], abrupt, &[]);
            b.switch_to_block(abrupt);
            let throw = b.iconst(I32, aot_abi::THROW as i64);
            let rejected = b.icmp(IntCC::Eq, action, throw);
            let reject = b.create_block();
            let close = b.create_block();
            b.brif(rejected, reject, &[], close, &[]);
            b.switch_to_block(reject);
            let status = region.call(&mut b, Helper::ThrowNumber, &[ctx, sent])?[0];
            b.ret(&[status]);
            b.switch_to_block(close);
            region.complete(&mut b, sent)?;
            b.switch_to_block(start);
        }
        let mut entries = vec![];
        for n in 0..=layout.saves.len() {
            let block = b.create_block();
            let more = b.create_block();
            let expected = b.iconst(I32, n as i64);
            let here = b.icmp(IntCC::Eq, pc, expected);
            b.brif(here, block, &[], more, &[]);
            entries.push(block);
            b.switch_to_block(more);
        }
        let invalid = b.iconst(I32, aot_abi::INVALID as i64);
        b.ret(&[invalid]);
        let restore = |region: &mut Region<'_>, b: &mut FunctionBuilder<'_>, index: usize| -> Result<Arg, String> {
            let key = b.iconst(I32, index as i64);
            region.checked(b, Helper::RecordGet, &[ctx, bank, shape, key, scratch])?;
            Ok(Arg { v: b.load(MemKind::F64, scratch, 0), tag })
        };
        let mut regs = [None; 256];
        b.switch_to_block(entries[0]);
        for (index, r) in body.params.clone().enumerate() {
            let mut arg = restore(&mut region, &mut b, index)?;
            if self.wake_input == Some(index) { arg.tag = TOKEN; }
            regs[r] = Some(arg);
        }
        let mut used_token = false;
        let mut ordinal = 0;
        for &(site, ref i) in &layout.code {
            b.set_source(body.proto.line_at(site), 0);
            match body.ops.get(&site) {
                Some(ResumeOp::Metadata { dst }) => regs[*dst] = None,
                Some(ResumeOp::Numeric(op)) => {
                    region.ops.insert(site, op.clone());
                    region.instruction::<L>(&mut b, body.proto, &mut regs, site)?;
                }
                Some(ResumeOp::Throw { src }) => {
                    let value = kernel::number::<L>(&mut b, &regs, *src, F64)?;
                    let status = region.call(&mut b, Helper::ThrowNumber, &[ctx, value])?[0];
                    b.ret(&[status]);
                }
                Some(ResumeOp::Pause { src, dst, reason, .. }) => {
                    let slots = &layout.saves[&site];
                    for (n, &r) in slots.iter().enumerate() {
                        let value = regs[r].filter(|a| a.tag == tag)
                            .ok_or_else(|| format!("unsupported live register {r} across pause at pc {site}"))?;
                        let key = b.iconst(I32, n as i64);
                        region.checked(&mut b, Helper::RecordSet, &[ctx, bank, shape, key, value.v])?;
                    }
                    ordinal += 1;
                    let position = b.iconst(I32, ordinal as i64);
                    let resume = entries[ordinal];
                    #[cfg(feature = "aot-delegation")]
                    let received = if let Some(&target) = body.delegates.get(&site) {
                        let arg = kernel::number::<L>(&mut b, &regs, *src, F64)?;
                        // No owner exists on failure. On success delegate
                        // retains the child before a parked return. Reuse
                        // the scratch word for the immediate double result.
                        let factory = Signature::new(vec![I64, F64, I64], vec![I32]);
                        let local = b.func.import_function(factory, FACTORY + target as u32);
                        let status = b.call_fn(local, &[ctx, arg, scratch])[0];
                        region.require_ok(&mut b, status)?;
                        let child = region.call(&mut b, Helper::BorrowSlot, &[scratch])?[0];
                        let status = region.call(&mut b, Helper::Delegate, &[ctx, frame, child, position, scratch])?[0];
                        region.call(&mut b, Helper::Release, &[ctx, child])?;
                        region.require_ok(&mut b, status)?;
                        let immediate = b.load(MemKind::F64, scratch, 0);
                        // Both immediate and resumed results reach the same
                        // continuation with identical saved register slots.
                        let join = b.create_block();
                        let result = b.append_block_param(join, F64);
                        b.jump(join, &[immediate]);
                        b.switch_to_block(resume);
                        b.jump(join, &[sent]);
                        b.switch_to_block(join);
                        Some(result)
                    } else { None };
                    #[cfg(not(feature = "aot-delegation"))]
                    let received: Option<Value> = None;
                    let received = if let Some(result) = received {
                        result
                    } else {
                        let (value, reason) = if let Some(token) = regs[*src].filter(|a| a.tag == TOKEN) {
                            if *reason == aot_abi::YIELDED || used_token { return Err("invalid awaitable use".into()); }
                            used_token = true;
                            (token.v, aot_abi::WAITING)
                        } else {
                            if *reason == aot_abi::WAITING { return Err("expected declared host awaitable".into()); }
                            (kernel::number::<L>(&mut b, &regs, *src, F64)?, *reason)
                        };
                        let reason = b.iconst(I32, reason as i64);
                        let status = region.call(&mut b, Helper::Pause, &[ctx, frame, reason, position, value])?[0];
                        b.ret(&[status]);
                        b.switch_to_block(resume);
                        sent
                    };
                    regs.fill(None);
                    for (n, &r) in slots.iter().enumerate() {
                        regs[r] = Some(restore(&mut region, &mut b, n)?);
                    }
                    regs[*dst] = Some(Arg { v: received, tag });
                }
                None if i.op() == Some(Op::Return) => region.ret::<L>(&mut b, &regs, i)?,
                None => step::<L>(&mut b, body.proto, &mut regs, i)
                    .map_err(|why| format!("unsupported resumable operation at pc {site}: {why}"))?,
            }
        }
        if self.wake_input.is_some() && !used_token { return Err("unused host awaitable".into()); }
        self.module.define_local(step_id, &f, POINTERS, &[], 8, true)?;
        self.module.callback(step_id, step_id, &sig, POINTERS)
    }
}
