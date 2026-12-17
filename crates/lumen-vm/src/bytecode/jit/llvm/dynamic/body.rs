//! Lower one prototype over register words. Values live in memory between
//! instructions, so every join and backedge is trivially consistent. Tags
//! already proven in the current block skip their check.
use super::program::{body_signature, Build, Host, Refs};
use super::twin::{self, Kind, Sites};
use super::{Const, Imm, Step};
use crate::aot_abi::{self, dynamic::{self as abi, Intrinsic, Rules, Service}};
use crate::bytecode::jit::translate::{fcc, icc};
use crate::bytecode::{ArithOp, CmpOp, Insn, Lang, Op, Proto, CAPTURE_REG, CMP_NEGATE};
use lumen_codegen::{
    BinaryOp as Bin, Block, CheckedOp, ConvOp, FloatCC, Function, FunctionBuilder, IntCC, MemKind, Type, UnaryOp, Value,
};
use std::collections::{BTreeMap, BTreeSet};

/// Bit of a continuation id: an exception is pending at that point.
const RAISED: u32 = 1 << 31;

/// `(landing pc, exception register)`, innermost last.
type Handlers = Vec<(usize, u32)>;

pub(super) mod typed;

/// An instruction under one set of active handlers: `(state, pc)`. Paths that
/// reach a pc with different handlers are lowered separately.
type Node = (usize, usize);

/// Nesting no source program reaches. A path that pushes without popping does.
const MAX_HANDLERS: usize = 256;

pub(super) struct Plan {
    pub steps: BTreeMap<usize, Vec<Step>>,
    /// Every reachable node, with the state after it.
    pub nodes: BTreeMap<Node, usize>,
    states: States,
}

/// The distinct sets of active handlers of a function.
pub(super) struct States {
    all: Vec<Handlers>,
    /// The handler of the whole function.
    base: Handlers,
}

impl Plan {
    /// The landing pads of a handler state.
    pub(super) fn pads(&self, state: usize) -> impl Iterator<Item = usize> + '_ { self.states.all[state].iter().map(|h| h.0) }
}

impl States {
    fn id(&mut self, stack: Handlers) -> usize {
        self.all.iter().position(|s| *s == stack).unwrap_or_else(|| {
            self.all.push(stack);
            self.all.len() - 1
        })
    }
    /// The node entered by control that reaches `pc` in `state`.
    fn node(&mut self, state: usize, pc: usize) -> Node {
        if self.ends(state, pc) { (self.id(vec![]), pc) } else { (state, pc) }
    }
    /// Whether ordinary control falls into the frame handler, which guards nothing.
    fn ends(&self, state: usize, pc: usize) -> bool {
        self.base.first().is_some_and(|&(pad, _)| pad == pc) && self.all[state] == self.base
    }
}

/// Where the next instruction starts. Capture words belong to their closure.
pub(super) fn after<L: Lang>(p: &Proto<L>, pc: usize, i: &Insn) -> usize {
    let captures = if i.op() == Some(Op::NewClosure) { usize::from(p.protos[i.du()].nupvals) } else { 0 };
    pc + i.len as usize + captures
}

fn core_successors(pc: usize, next: usize, i: &Insn) -> Vec<usize> {
    match i.op() {
        Some(Op::Jump | Op::JumpBack | Op::JumpX | Op::LoadBool | Op::ForGenPrep) => i.target(pc).into_iter().collect(),
        Some(Op::Return | Op::TailCall) => vec![],
        Some(Op::PushHandler) => vec![next],
        _ => std::iter::once(next).chain(i.target(pc)).collect(),
    }
}

pub(super) fn successors<L: Lang>(p: &Proto<L>, pc: usize, i: &Insn, steps: Option<&Vec<Step>>) -> Vec<usize> {
    let next = after(p, pc, i);
    let Some(steps) = steps else { return core_successors(pc, next, i) };
    let mut out = Vec::new();
    for s in steps {
        match s {
            Step::Branch { target, .. } | Step::BranchNil { target, .. } => out.push(*target),
            Step::Jump { target } => {
                out.push(*target);
                return out;
            }
            Step::Return { .. } => return out,
            Step::Service { service: Service::Throw | Service::Fail, .. } => return out,
            Step::Core(i) => {
                let core = core_successors(pc, next, i);
                let falls = core.contains(&next);
                out.extend(core.into_iter().filter(|&n| n != next));
                if !falls { return out; }
            }
            _ => {}
        }
    }
    out.push(next);
    out
}

/// Branch targets, which need a block even when they are the next instruction.
fn explicit_targets(pc: usize, i: &Insn, steps: Option<&Vec<Step>>) -> Vec<usize> {
    let Some(steps) = steps else { return i.target(pc).into_iter().collect() };
    steps.iter().filter_map(|s| match s {
        Step::Branch { target, .. } | Step::BranchNil { target, .. } | Step::Jump { target } => Some(*target),
        Step::Core(i) => i.target(pc),
        _ => None,
    }).collect()
}

pub(super) fn plan<L: Lang>(build: &Build<'_, L>, p: &Proto<L>) -> Result<Plan, String> {
    let log = std::env::var_os("LUMEN_VM_JIT_LOG").is_some();
    let mut steps = BTreeMap::new();
    let mut nodes: BTreeMap<Node, usize> = BTreeMap::new();
    let base: Handlers = L::frame_catch(p).map(|(pc, r)| (pc, u32::from(r))).into_iter().collect();
    let mut states = States { all: vec![], base: base.clone() };
    let start = states.id(base.clone());
    let mut work = vec![states.node(start, 0)];
    if let Some(&(pad, _)) = base.first() { work.push((states.id(vec![]), pad)); }
    while let Some((state, pc)) = work.pop() {
        if nodes.contains_key(&(state, pc)) { continue; }
        let i = p.insn(pc).ok_or_else(|| format!("control leaves the function at pc {pc}"))?;
        if !steps.contains_key(&pc) {
            let own = if i.is_ext() { Some(build.adapter.extension(p, pc, &i)) }
                else { build.adapter.core(p, pc, &i).transpose() };
            if let Some(own) = own {
                let own = own.map_err(|why| format!("line {}, pc {pc}: {why}", p.line_at(pc)))?;
                if log { eprintln!("[llvm] {} pc {pc}: {own:?}", p.name); }
                steps.insert(pc, own);
            }
        }
        let mut stack = states.all[state].clone();
        match i.op() {
            Some(Op::PushHandler) => {
                let pad = i.target(pc).ok_or("missing handler address")?;
                work.push(states.node(state, pad));
                stack.push((pad, i.a() as u32));
                if stack.len() > MAX_HANDLERS {
                    return Err(format!("line {}, pc {pc}: handlers pile up in a loop", p.line_at(pc)));
                }
            }
            Some(Op::PopHandler) => { stack.pop().ok_or("unbalanced handler exit")?; }
            _ => {}
        }
        let out = states.id(stack);
        nodes.insert((state, pc), out);
        for next in successors(p, pc, &i, steps.get(&pc)) { work.push(states.node(out, next)); }
    }
    Ok(Plan { steps, nodes, states })
}

/// Branches that share one returning block. A function with thousands of calls would give
/// a single one that many predecessors, which costs the backend quadratic time.
const EXIT_USES: u32 = 64;

struct Lower<'a, 'f, 'p, L: Lang> {
    build: &'a mut Build<'p, L>,
    sites: &'a Sites,
    pc: usize,
    /// The step being lowered, within the instruction at `pc`.
    step: usize,
    b: FunctionBuilder<'f>,
    refs: Refs,
    unit: u32,
    ctx: Value,
    base: Value,
    rules: Rules,
    scratch: u32,
    iterators: BTreeMap<usize, u32>,
    /// The three registers with the rest of the range an iterator register stands for.
    ranges: BTreeMap<u32, u32>,
    /// The attribute reads that only find a callee, and where the receiver for a register waits.
    callees: BTreeMap<usize, u32>,
    receivers: BTreeMap<u32, u32>,
    /// First and last instruction of each loop.
    loops: Vec<(usize, usize)>,
    /// Instructions the typed body has, and the loops on which the general body goes back to it.
    typed: BTreeSet<Node>,
    returns: Vec<(Block, Node)>,
    known: BTreeMap<u32, u32>,
    /// How the function in a register was named by the instruction that loaded it, in the current block.
    spellings: BTreeMap<u32, String>,
    open: Option<u32>,
    blocks: BTreeMap<Node, Block>,
    /// The landing pad of each state whose instructions can fail.
    pads: BTreeMap<usize, Block>,
    /// Entries for an exception out of a resumed call, per handler state.
    raised: BTreeMap<usize, Block>,
    /// Blocks that return a status, with the branches to the last one counted.
    exits: Vec<(Block, u32)>,
    /// Entry of the frame handler for ordinary control, which carries no exception.
    ended: Option<Block>,
    /// Present while the typed body is lowered.
    overlay: Option<typed::Overlay>,
    states: States,
    /// The state of the current instruction, and the one after it.
    state: usize,
    out: usize,
    /// Continuations in id order, with the entry for a raised exception.
    resumes: Vec<(Block, Option<Block>)>,
}

pub(super) fn lower<L: Lang>(
    build: &mut Build<'_, L>, sites: &Sites, plan: Plan, typed: Option<typed::Typed>, (iterators, ranges): (BTreeMap<usize, u32>, BTreeMap<u32, u32>), (callees, receivers): (BTreeMap<usize, u32>, BTreeMap<u32, u32>), unit: u32, p: &Proto<L>, registers: u32,
) -> Result<Function, String> {
    let mut f = Function::new(&*p.name, body_signature());
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let (ctx, base, at) = (b.block_params(entry)[0], b.block_params(entry)[1], b.block_params(entry)[2]);
    let Plan { steps: own, nodes, mut states } = plan;
    let first = states.id(states.base.clone());
    let first = states.node(first, 0);
    let order: Vec<(Node, usize)> = nodes.iter().map(|(&n, &out)| (n, out)).collect();
    let mut leaders = BTreeSet::from([first]);
    let mut loops = Vec::new();
    for (n, &((state, pc), out)) in order.iter().enumerate() {
        let i = p.insn(pc).ok_or("invalid instruction")?;
        let following = order.get(n + 1).map(|&(node, _)| node);
        let next = successors(p, pc, &i, own.get(&pc));
        loops.extend(next.iter().filter(|&&to| to <= pc).map(|&to| (to, pc)));
        let alone = next == [after(p, pc, &i)];
        for to in next {
            let to = states.node(out, to);
            if !alone || Some(to) != following { leaders.insert(to); }
        }
        if i.op() == Some(Op::PushHandler) { leaders.extend(i.target(pc).map(|pad| states.node(state, pad))); }
        else { leaders.extend(explicit_targets(pc, &i, own.get(&pc)).into_iter().map(|to| states.node(out, to))); }
    }
    let frame = states.id(vec![]);
    leaders.extend(L::frame_catch(p).map(|(pad, _)| (frame, pad)));
    // Where the typed body can fall back to this one.
    let labels = leaders.clone();
    if let Some(t) = &typed { leaders.extend(t.fallbacks()); }
    let blocks = leaders.into_iter().map(|node| (node, b.create_block())).collect();
    let rules = build.adapter.rules();
    let mut l = Lower {
        build, sites, pc: 0, step: 0, b, refs: Refs::new(), unit, ctx, base, rules, scratch: registers, iterators, ranges, loops, callees, receivers, typed: typed.iter().flat_map(|t| t.entries()).collect(), returns: vec![], known: BTreeMap::new(), spellings: BTreeMap::new(), open: None,
        blocks, pads: BTreeMap::new(), raised: BTreeMap::new(), exits: vec![], ended: None, overlay: None, states, state: 0, out: 0, resumes: vec![],
    };
    // Where control falls from the previous instruction.
    let mut falls = None;
    for ((state, pc), out) in order {
        let i = p.insn(pc).ok_or("invalid instruction")?;
        if let Some(&block) = l.blocks.get(&(state, pc)) {
            if let Some((from, to)) = falls.take() {
                let to = l.reach(from, to)?;
                l.b.jump(to, &[]);
            }
            l.b.switch_to_block(block);
            l.known.clear();
            if labels.contains(&(state, pc)) {
                l.spellings.clear();
                l.open = None;
            }
        } else if falls.take().map(|(from, to)| l.states.node(from, to)) != Some((state, pc)) {
            return Err(format!("pc {pc} has no incoming edge"));
        }
        (l.state, l.out, l.pc, l.step) = (state, out, pc, 0);
        let line = p.line_at(pc);
        l.b.set_source(line, 0);
        let next = after(p, pc, &i);
        let live = match own.get(&pc) {
            Some(steps) => l.steps(p, pc, next, 0, steps),
            None => l.core(p, pc, next, &i),
        }.map_err(|why| format!("line {line}, pc {pc}: {why}"))?;
        if live { falls = Some((out, next)); }
    }
    if let Some((from, to)) = falls {
        let to = l.reach(from, to)?;
        l.b.jump(to, &[]);
    }
    let quick = typed.map(|t| l.typed_body(p, &own, t, &labels)).transpose()?;
    if let (Some(block), Some((pad, reg))) = (l.ended, L::frame_catch(p)) {
        (l.state, l.out) = (frame, frame);
        l.b.switch_to_block(block);
        l.known.clear();
        l.load(u32::from(reg), &Const::Nil)?;
        let to = l.entry((frame, pad))?;
        l.b.jump(to, &[]);
    }
    l.landing_pads(p)?;
    for (exit, _) in std::mem::take(&mut l.exits) {
        l.b.switch_to_block(exit);
        let status = l.b.block_params(exit)[0];
        l.b.ret(&[status]);
    }
    // Dispatch last, once every continuation is known.
    l.b.switch_to_block(entry);
    for (n, (resume, raised)) in std::mem::take(&mut l.resumes).into_iter().enumerate() {
        let id = n as u32 + 1;
        for (id, to) in [(id, Some(resume)), (id | RAISED, raised)] {
            let Some(to) = to else { continue };
            let id = l.int(id);
            let hit = l.b.icmp(IntCC::Eq, at, id);
            let miss = l.b.create_block();
            l.b.brif(hit, to, &[], miss, &[]);
            l.b.switch_to_block(miss);
        }
    }
    let first = quick.unwrap_or(l.blocks[&first]);
    l.b.jump(first, &[]);
    l.b.finish();
    Ok(f)
}

impl<L: Lang> Lower<'_, '_, '_, L> {
    fn int(&mut self, n: u32) -> Value { self.b.iconst(Type::I32, i64::from(n as i32)) }

    fn tag(&mut self, r: u32) -> Value {
        match self.known.get(&r) {
            Some(&t) => self.int(t),
            None => self.b.load(MemKind::I32, self.base, (r * abi::WORD_BYTES + abi::TAG_OFFSET) as i32),
        }
    }
    fn has_tag(&mut self, r: u32, tag: u32) -> Value {
        let (a, b) = (self.tag(r), self.int(tag));
        self.b.icmp(IntCC::Eq, a, b)
    }
    fn bits(&mut self, kind: MemKind, r: u32) -> Value {
        self.b.load(kind, self.base, (r * abi::WORD_BYTES + abi::BITS_OFFSET) as i32)
    }
    /// The register holds no reference, so it can be overwritten directly.
    fn plain(&mut self, r: u32) -> Value {
        let (a, b) = (self.tag(r), self.int(abi::REF));
        self.b.icmp(IntCC::Ult, a, b)
    }
    fn put(&mut self, r: u32, tag: Value, kind: MemKind, bits: Value) {
        let at = r * abi::WORD_BYTES;
        self.b.store(MemKind::I32, self.base, tag, (at + abi::TAG_OFFSET) as i32);
        self.b.store(kind, self.base, bits, (at + abi::BITS_OFFSET) as i32);
    }
    fn all(&mut self, tests: &[Value]) -> Value {
        tests[1..].iter().fold(tests[0], |a, &t| self.b.binary(Bin::Band, a, t))
    }
    fn is_status(&mut self, status: Value, expected: u32) -> Value {
        let n = self.int(expected);
        self.b.icmp(IntCC::Eq, status, n)
    }

    fn status_block(&mut self) -> Block {
        let block = self.b.create_block();
        self.b.append_block_param(block, Type::I32);
        block
    }
    fn exit_block(&mut self) -> Block {
        match self.exits.last_mut() {
            Some((block, uses)) if *uses < EXIT_USES => {
                *uses += 1;
                *block
            }
            _ => {
                let block = self.status_block();
                self.exits.push((block, 1));
                block
            }
        }
    }
    /// Where a nonzero status goes from the current instruction.
    fn failure(&mut self) -> Block {
        if self.states.all[self.state].is_empty() { return self.exit_block(); }
        if let Some(&block) = self.pads.get(&self.state) { return block; }
        let block = self.status_block();
        self.pads.insert(self.state, block);
        block
    }
    /// Where a resumed call that threw continues, one block for every set of handlers.
    fn raised_block(&mut self) -> Block {
        if let Some(&block) = self.raised.get(&self.state) { return block; }
        let block = self.b.create_block();
        self.raised.insert(self.state, block);
        block
    }
    fn landing_pads(&mut self, p: &Proto<L>) -> Result<(), String> {
        for (state, block) in std::mem::take(&mut self.raised) {
            self.state = state;
            let fail = self.failure();
            self.b.switch_to_block(block);
            let exception = self.int(aot_abi::EXCEPTION);
            self.b.jump(fail, &[exception]);
        }
        for (state, block) in std::mem::take(&mut self.pads) {
            let mut outer = self.states.all[state].clone();
            let Some((pc, reg)) = outer.pop() else { continue };
            let outer = self.states.id(outer);
            self.b.switch_to_block(block);
            let status = self.b.block_params(block)[0];
            let hit = self.is_status(status, aot_abi::EXCEPTION);
            let (claim, exit) = (self.b.create_block(), self.exit_block());
            self.b.brif(hit, claim, &[], exit, &[status]);
            self.b.switch_to_block(claim);
            let guarded = u32::from(!self.build.adapter.cleanup(p, pc));
            let status = self.raw(Service::Catch, reg, guarded, 0, 0)?;
            let ok = self.is_status(status, aot_abi::OK);
            let pad = self.entry((outer, pc))?;
            self.b.brif(ok, pad, &[], exit, &[status]);
        }
        Ok(())
    }

    fn raw(&mut self, service: Service, a: u32, b: u32, c: u32, imm: u32) -> Result<Value, String> {
        let f = self.build.service(&mut self.b, &mut self.refs, service)?;
        let args = [self.ctx, self.base, self.int(a), self.int(b), self.int(c), self.int(imm)];
        Ok(self.b.call_fn(f, &args)[0])
    }
    fn call(&mut self, service: Service, a: u32, b: u32, c: u32, imm: u32) -> Result<(), String> {
        let status = self.raw(service, a, b, c, imm)?;
        self.known.clear();
        let ok = self.is_status(status, aot_abi::OK);
        let next = self.b.create_block();
        let fail = self.failure();
        let calls = matches!(service, Service::Call | Service::CallList | Service::Construct);
        if self.build.suspends && calls {
            let (slow, park) = (self.b.create_block(), self.b.create_block());
            self.b.brif(ok, next, &[], slow, &[]);
            self.b.switch_to_block(slow);
            let parked = self.is_status(status, aot_abi::SUSPENDED);
            self.b.brif(parked, park, &[], fail, &[status]);
            let raised = self.raised_block();
            self.resumes.push((next, Some(raised)));
            let id = self.resumes.len() as u32;
            self.b.switch_to_block(park);
            let f = self.build.host(&mut self.b, &mut self.refs, Host::ContinueAt)?;
            let id = self.int(id);
            self.b.call_fn(f, &[self.ctx, id]);
            let exit = self.exit_block();
            self.b.jump(exit, &[status]);
        } else {
            self.b.brif(ok, next, &[], fail, &[status]);
        }
        self.b.switch_to_block(next);
        Ok(())
    }

    /// A call, through the numeric twin of the callee when the operands allow it.
    fn call_function(&mut self, a: u32, b: u32, c: u32, imm: u32) -> Result<(), String> {
        let imm = if b == 0 { imm } else { self.receivers.get(&a).map_or(0, |r| r + 1) };
        let Some(site) = self.sites.get(&(self.unit, self.pc, self.step)) else { return self.call(Service::Call, a, b, c, imm) };
        let [quick, deliver, failed, slow, done] = std::array::from_fn(|_| self.b.create_block());
        let counter = self.b.symbol_addr(site.failures);
        let count = self.b.load(MemKind::I32, counter, 0);
        let attempts = self.int(twin::ATTEMPTS);
        let mut tests = vec![self.b.icmp(IntCC::Ult, count, attempts), self.has_tag(a, abi::REF)];
        for (r, kind) in &site.args { tests.push(self.has_tag(*r, kind.tag().ok_or("an argument without a tag")?)); }
        let guard = self.all(&tests);
        self.b.brif(guard, quick, &[], slow, &[]);
        self.b.switch_to_block(quick);
        if let Some(unit) = site.verify {
            let status = self.raw(Service::Runs, a, 0, 0, unit)?;
            let (same, next) = (self.is_status(status, aot_abi::OK), self.b.create_block());
            self.b.brif(same, next, &[], slow, &[]);
            self.b.switch_to_block(next);
        }
        let mut args = vec![self.int(twin::DEPTH)];
        for &(r, kind) in &site.args {
            args.push(match kind {
                Kind::Num => self.bits(MemKind::F64, r),
                Kind::Int => self.bits(MemKind::I64, r),
                Kind::Int32 | Kind::Bool => { let v = self.bits(MemKind::I64, r); self.b.convert(ConvOp::Wrap, Type::I32, v) }
                _ => continue,
            });
        }
        let f = match self.refs.get(&site.id) {
            Some(&f) => f,
            None => {
                let f = self.b.func.import_function(twin::signature(site.args.iter().map(|a| a.1), site.result), site.id);
                self.refs.insert(site.id, f);
                f
            }
        };
        let out = self.b.call_fn(f, &args);
        self.b.brif(out[0], failed, &[], deliver, &[]);
        self.b.switch_to_block(deliver);
        if site.want == 2 {
            self.call(Service::Clear, a, 0, 0, 0)?;
            let tag = site.result.tag().ok_or("a result without a tag")?;
            let tag = self.int(tag);
            match site.result {
                Kind::Num => self.put(a, tag, MemKind::F64, out[1]),
                Kind::Int => self.put(a, tag, MemKind::I64, out[1]),
                Kind::Int32 | Kind::Bool => { let v = self.b.convert(ConvOp::Sext, Type::I64, out[1]); self.put(a, tag, MemKind::I64, v); }
                _ => {}
            }
        }
        self.b.jump(done, &[]);
        self.b.switch_to_block(failed);
        self.b.mark_cold();
        let one = self.int(1);
        let more = self.b.binary(Bin::Iadd, count, one);
        self.b.store(MemKind::I32, counter, more, 0);
        self.b.jump(slow, &[]);
        self.b.switch_to_block(slow);
        self.known.clear();
        self.call(Service::Call, a, b, c, imm)?;
        self.b.jump(done, &[]);
        self.b.switch_to_block(done);
        self.known.clear();
        Ok(())
    }

    /// Emit `fast` when `guard` holds and the service otherwise.
    fn fast(
        &mut self, guard: Value, fast: impl FnOnce(&mut Self), slow: impl FnOnce(&mut Self) -> Result<(), String>,
    ) -> Result<(), String> {
        let (yes, no, done) = (self.b.create_block(), self.b.create_block(), self.b.create_block());
        self.b.brif(guard, yes, &[], no, &[]);
        self.b.switch_to_block(yes);
        fast(self);
        self.b.jump(done, &[]);
        self.b.switch_to_block(no);
        slow(self)?;
        self.b.jump(done, &[]);
        self.b.switch_to_block(done);
        self.known.clear();
        Ok(())
    }

    fn load(&mut self, dst: u32, value: &Const) -> Result<(), String> {
        let k = self.build.pool.add(value);
        let (tag, bits) = match *value {
            Const::Nil => (abi::NIL, 0),
            Const::Null => (abi::NULL, 0),
            Const::Hole => (abi::HOLE, 0),
            Const::Bool(b) => (abi::BOOL, i64::from(b)),
            Const::Int(n) => (abi::INT, n),
            Const::Num(n) => (abi::NUM, n.to_bits() as i64),
            Const::Int32(n) => (abi::INT32, i64::from(n)),
            Const::Float32(n) => (abi::FLOAT32, i64::from(n.to_bits())),
            Const::Native(id) => {
                self.build.pool.natives.insert(id as u32);
                (abi::NATIVE, i64::from(id as u32))
            }
            Const::Text(_) | Const::Big { .. } | Const::Bytes(_) | Const::List(_) | Const::Tuple(_)
            | Const::Set(_) | Const::FrozenSet(_) | Const::Map(_) => return self.call(Service::Load, dst, 0, 0, k),
        };
        let guard = self.plain(dst);
        self.fast(guard, |l| {
            let (tag, bits) = (l.int(tag), l.b.iconst(Type::I64, bits));
            l.put(dst, tag, MemKind::I64, bits);
        }, |l| l.call(Service::Load, dst, 0, 0, k))?;
        self.known.insert(dst, tag);
        Ok(())
    }

    fn copy(&mut self, dst: u32, src: u32) -> Result<(), String> {
        if dst == src { return Ok(()); }
        let (a, b) = (self.plain(dst), self.plain(src));
        let guard = self.all(&[a, b]);
        self.fast(guard, |l| {
            let (tag, bits) = (l.tag(src), l.bits(MemKind::I64, src));
            l.put(dst, tag, MemKind::I64, bits);
        }, |l| l.call(Service::Copy, dst, src, 0, 0))
    }

    fn arith(&mut self, p: &Proto<L>, op: ArithOp, constant_rhs: bool, a: u32, x: u32, y: u32) -> Result<(), String> {
        let k = if constant_rhs { Some(self.build.constant(p, y as usize)?) } else { None };
        let (c, imm) = match &k {
            Some(k) => (self.build.pool.add(k), op as u32 | abi::CONSTANT),
            None => (y, op as u32),
        };
        let imm = if self.build.adapter.in_place(p, self.pc) { imm | abi::IN_PLACE } else { imm };
        let slow = move |l: &mut Self| l.call(Service::Arith, a, x, c, imm);
        if let (Some(Const::Int(n)), Some(op)) = (&k, match op {
            ArithOp::Add => Some(CheckedOp::IaddOv),
            ArithOp::Sub => Some(CheckedOp::IsubOv),
            _ => None,
        }) {
            let (t, d) = (self.has_tag(x, abi::INT), self.plain(a));
            let guard = self.all(&[t, d]);
            // An overflow recomputes in the service, which applies the rules.
            let (yes, no) = (self.b.create_block(), self.b.create_block());
            let (store, done) = (self.b.create_block(), self.b.create_block());
            self.b.brif(guard, yes, &[], no, &[]);
            self.b.switch_to_block(yes);
            let (lhs, rhs) = (self.bits(MemKind::I64, x), self.b.iconst(Type::I64, *n));
            let (v, overflow) = self.b.checked_binary(op, lhs, rhs);
            self.b.brif(overflow, no, &[], store, &[]);
            self.b.switch_to_block(store);
            let tag = self.int(abi::INT);
            self.put(a, tag, MemKind::I64, v);
            self.b.jump(done, &[]);
            self.b.switch_to_block(no);
            slow(self)?;
            self.b.jump(done, &[]);
            self.b.switch_to_block(done);
            self.known.clear();
            return Ok(());
        }
        let float = match op {
            ArithOp::Add => Bin::Fadd,
            ArithOp::Sub => Bin::Fsub,
            ArithOp::Mul => Bin::Fmul,
            ArithOp::Div if !self.rules.has(Rules::ZERO_DIVISION_THROWS) => Bin::Fdiv,
            _ => return slow(self),
        };
        let rhs = match k {
            Some(Const::Num(n)) => Some(n),
            Some(_) => return slow(self),
            None => None,
        };
        let mut tests = vec![self.has_tag(x, abi::NUM), self.plain(a)];
        if rhs.is_none() { tests.push(self.has_tag(y, abi::NUM)); }
        let guard = self.all(&tests);
        self.fast(guard, |l| {
            let lhs = l.bits(MemKind::F64, x);
            let rhs = match rhs { Some(n) => l.b.f64const(n), None => l.bits(MemKind::F64, y) };
            let (tag, v) = (l.int(abi::NUM), l.b.binary(float, lhs, rhs));
            l.put(a, tag, MemKind::F64, v);
        }, slow)
    }

    /// An I32 truth value of a comparison.
    fn compare(&mut self, op: CmpOp, x: u32, y: u32) -> Result<Value, String> {
        let out = self.status_block();
        let (nums, mixed) = (self.b.create_block(), self.b.create_block());
        let (ints, slow) = (self.b.create_block(), self.b.create_block());
        let both = |l: &mut Self, tag| {
            let tests = [l.has_tag(x, tag), l.has_tag(y, tag)];
            l.all(&tests)
        };
        let guard = both(self, abi::NUM);
        self.b.brif(guard, nums, &[], mixed, &[]);
        self.b.switch_to_block(nums);
        let (a, b) = (self.bits(MemKind::F64, x), self.bits(MemKind::F64, y));
        let v = self.b.fcmp(fcc(op), a, b);
        self.b.jump(out, &[v]);
        self.b.switch_to_block(mixed);
        let guard = both(self, abi::INT);
        self.b.brif(guard, ints, &[], slow, &[]);
        self.b.switch_to_block(ints);
        let (a, b) = (self.bits(MemKind::I64, x), self.bits(MemKind::I64, y));
        let v = self.b.icmp(icc(op), a, b);
        self.b.jump(out, &[v]);
        self.b.switch_to_block(slow);
        // A hook may return any value. Branches test its truth.
        let s = self.scratch;
        self.call(Service::Compare, s, x, y, op as u32)?;
        let v = self.truth(s)?;
        self.b.jump(out, &[v]);
        self.b.switch_to_block(out);
        self.known.clear();
        Ok(self.b.block_params(out)[0])
    }

    /// Decide the truth of what is not a bool from its tag alone, where the language does.
    fn truth_of_tag(&mut self, r: u32, out: Block) {
        let (tag, value) = (self.tag(r), self.int(abi::BOOL));
        let empty = self.b.icmp(IntCC::Ult, tag, value);
        let (zero, next) = (self.int(0), self.b.create_block());
        self.b.brif(empty, out, &[zero], next, &[]);
        self.b.switch_to_block(next);
        if self.rules.has(Rules::FALSY_ZERO) { return; }
        let (one, next) = (self.int(1), self.b.create_block());
        let plain = self.plain(r);
        self.b.brif(plain, out, &[one], next, &[]);
        self.b.switch_to_block(next);
    }

    /// The bool a service just stored, as I32.
    fn flag(&mut self, r: u32) -> Value {
        let bits = self.bits(MemKind::I64, r);
        let zero = self.b.iconst(Type::I64, 0);
        self.b.icmp(IntCC::Ne, bits, zero)
    }

    fn truth(&mut self, r: u32) -> Result<Value, String> {
        if self.known.get(&r) == Some(&abi::BOOL) { return Ok(self.flag(r)); }
        let out = self.status_block();
        let (quick, slow) = (self.b.create_block(), self.b.create_block());
        let guard = self.has_tag(r, abi::BOOL);
        self.b.brif(guard, quick, &[], slow, &[]);
        self.b.switch_to_block(quick);
        let v = self.flag(r);
        self.b.jump(out, &[v]);
        self.b.switch_to_block(slow);
        if self.in_loop() { self.truth_of_tag(r, out); }
        let s = self.scratch + 2;
        self.call(Service::Test, s, r, 0, 0)?;
        let v = self.flag(s);
        self.b.jump(out, &[v]);
        self.b.switch_to_block(out);
        self.known.clear();
        Ok(self.b.block_params(out)[0])
    }

    fn entry(&self, node: Node) -> Result<Block, String> {
        self.blocks.get(&node).copied().ok_or_else(|| format!("missing branch target {}", node.1))
    }
    fn at(&mut self, pc: usize) -> Result<Block, String> { self.reach(self.out, pc) }
    fn in_loop(&self) -> bool { self.loops.iter().any(|&(from, to)| (from..=to).contains(&self.pc)) }

    fn access(&mut self, service: Service, a: u32, b: u32, c: u32) -> Result<(), String> {
        if self.direct(service, a, b, c, 0)? { Ok(()) } else { self.call(service, a, b, c, 0) }
    }

    /// Lower a service that loops use on elements, cells and ranges with its common case inline.
    /// False when there is none.
    fn direct(&mut self, service: Service, a: u32, b: u32, c: u32, imm: u32) -> Result<bool, String> {
        if let (Service::Iterate, Some(&at)) = (service, self.ranges.get(&a).filter(|_| self.iterators.get(&self.pc) == Some(&a))) {
            self.call(service, a, b, at + 1, imm)?;
            return Ok(true);
        }
        if let (Service::Next, Some(&at)) = (service, self.ranges.get(&b)) {
            self.next_of_range(a, b, c, at)?;
            return Ok(true);
        }
        if !self.in_loop() { return Ok(false); }
        match service {
            Service::Len => self.length(a, b, |l| l.call(service, a, b, c, imm))?,
            Service::GetIndex | Service::SetIndex if !self.rules.has(Rules::PROTOTYPE_FIELD) => {
                let slow = self.b.create_block();
                let (value, writes) = (a, service == Service::SetIndex);
                let at = self.element(b, c, writes, slow);
                self.copy_plain(value, at, writes, slow);
                self.or(slow, |l| l.call(service, a, b, c, imm))?;
            }
            Service::GetCell | Service::SetCell => {
                let slow = self.b.create_block();
                let writes = service == Service::SetCell;
                let (cell, value) = if writes { (a, b) } else { (b, a) };
                let view = self.view(cell, slow);
                self.even(view, false, slow);
                let one = self.b.iconst(Type::I64, 1);
                let at = self.b.binary(Bin::Isub, view, one);
                self.copy_plain(value, at, writes, slow);
                self.or(slow, |l| l.call(service, a, b, c, imm))?;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// Finish the inline case and lower the other one at `slow`.
    fn or(&mut self, slow: Block, f: impl FnOnce(&mut Self) -> Result<(), String>) -> Result<(), String> {
        let done = self.b.create_block();
        self.b.jump(done, &[]);
        self.b.switch_to_block(slow);
        self.known.clear();
        f(self)?;
        self.b.jump(done, &[]);
        self.b.switch_to_block(done);
        self.known.clear();
        Ok(())
    }

    /// Continue only when `test` holds.
    fn check(&mut self, test: Value, slow: Block) {
        let next = self.b.create_block();
        self.b.brif(test, next, &[], slow, &[]);
        self.b.switch_to_block(next);
    }

    /// The view of the object in a register, see [`abi::Direct`].
    fn view(&mut self, r: u32, slow: Block) -> Value {
        let is_object = self.has_tag(r, abi::REF);
        self.check(is_object, slow);
        let object = self.bits(MemKind::I64, r);
        self.b.load(MemKind::I64, object, abi::VIEW_OFFSET as i32)
    }

    fn even(&mut self, view: Value, even: bool, slow: Block) {
        let one = self.b.iconst(Type::I64, 1);
        let low = self.b.binary(Bin::Band, view, one);
        let zero = self.b.iconst(Type::I64, 0);
        let test = self.b.icmp(if even { IntCC::Eq } else { IntCC::Ne }, low, zero);
        self.check(test, slow);
    }

    /// The address of an element, for a number of the language as the index.
    fn element(&mut self, on: u32, key: u32, writes: bool, slow: Block) -> Value {
        let view = self.view(on, slow);
        self.even(view, true, slow);
        let float = match self.known.get(&key) {
            Some(&tag) => tag == abi::NUM,
            None => matches!(self.build.adapter.constant(&L::from_int(1)), Some(Const::Num(_))),
        };
        let index = if float {
            let fits = self.has_tag(key, abi::NUM);
            self.check(fits, slow);
            let n = self.bits(MemKind::F64, key);
            let i = self.b.convert(ConvOp::ToSintSat, Type::I64, n);
            let back = self.b.convert(ConvOp::FromSint, Type::F64, i);
            let exact = self.b.fcmp(FloatCC::Eq, back, n);
            self.check(exact, slow);
            i
        } else {
            let (tag, int, two) = (self.tag(key), self.int(abi::INT), self.int(2));
            let kind = self.b.binary(Bin::Isub, tag, int);
            let fits = self.b.icmp(IntCC::Ult, kind, two);
            self.check(fits, slow);
            self.bits(MemKind::I64, key)
        };
        let base = self.b.iconst(Type::I64, i64::from(self.rules.index() == aot_abi::ONE_BASED));
        let at = self.b.binary(Bin::Isub, index, base);
        let field = if writes { std::mem::offset_of!(abi::Direct, writable) } else { std::mem::offset_of!(abi::Direct, readable) };
        let count = self.b.load(MemKind::I64U32, view, field as i32);
        let inside = self.b.icmp(IntCC::Ult, at, count);
        self.check(inside, slow);
        let data = self.b.load(MemKind::I64, view, std::mem::offset_of!(abi::Direct, data) as i32);
        let size = self.b.iconst(Type::I64, i64::from(abi::WORD_BYTES));
        let offset = self.b.binary(Bin::Imul, at, size);
        self.b.binary(Bin::Iadd, data, offset)
    }

    /// Whether this is the tag of a bool or number.
    fn scalar(&mut self, tag: Value) -> Value {
        let (first, count) = (self.int(abi::BOOL), self.int(abi::REF - abi::BOOL));
        let from = self.b.binary(Bin::Isub, tag, first);
        self.b.icmp(IntCC::Ult, from, count)
    }

    /// Copy a bool or number between a register and the word at an address, over a value that
    /// is not a reference.
    fn copy_plain(&mut self, r: u32, address: Value, writes: bool, slow: Block) {
        let there = self.b.load(MemKind::I32, address, abi::TAG_OFFSET as i32);
        let scalar = self.scalar(there);
        self.check(scalar, slow);
        if writes {
            let tag = self.tag(r);
            let scalar = self.scalar(tag);
            self.check(scalar, slow);
            let bits = self.bits(MemKind::I64, r);
            self.b.store(MemKind::I32, address, tag, abi::TAG_OFFSET as i32);
            self.b.store(MemKind::I64, address, bits, abi::BITS_OFFSET as i32);
        } else {
            let plain = self.plain(r);
            self.check(plain, slow);
            let bits = self.b.load(MemKind::I64, address, abi::BITS_OFFSET as i32);
            self.put(r, there, MemKind::I64, bits);
        }
    }

    fn length(&mut self, a: u32, on: u32, ask: impl FnOnce(&mut Self) -> Result<(), String>) -> Result<(), String> {
        let slow = self.b.create_block();
        let view = self.view(on, slow);
        self.even(view, true, slow);
        let count = self.b.load(MemKind::I64U32, view, std::mem::offset_of!(abi::Direct, count) as i32);
        let zero = self.b.iconst(Type::I64, 0);
        let known = self.b.icmp(IntCC::Ne, count, zero);
        self.check(known, slow);
        let plain = self.plain(a);
        self.check(plain, slow);
        let one = self.b.iconst(Type::I64, 1);
        let n = self.b.binary(Bin::Isub, count, one);
        if self.rules.has(Rules::DOUBLE_NUMBERS) {
            let (tag, n) = (self.int(abi::NUM), self.b.convert(ConvOp::FromSint, Type::F64, n));
            self.put(a, tag, MemKind::F64, n);
        } else {
            let tag = self.int(abi::INT);
            self.put(a, tag, MemKind::I64, n);
        }
        self.or(slow, ask)
    }

    /// `Next` where the iterator can be a range kept in the registers from `at`.
    fn next_of_range(&mut self, a: u32, b: u32, c: u32, at: u32) -> Result<(), String> {
        let guard = self.has_tag(b, abi::HOLE);
        let (inline, slow) = (self.b.create_block(), self.b.create_block());
        self.b.brif(guard, inline, &[], slow, &[]);
        self.b.switch_to_block(inline);
        for r in [a, c] {
            let plain = self.plain(r);
            self.fast(plain, |_| {}, |l| l.call(Service::Clear, r, 0, 0, 0))?;
        }
        let [n, end, step] = [0, 1, 2].map(|i| self.bits(MemKind::I64, at + i));
        let zero = self.b.iconst(Type::I64, 0);
        let up = self.b.icmp(IntCC::Sgt, step, zero);
        let (below, above) = (self.b.icmp(IntCC::Slt, n, end), self.b.icmp(IntCC::Sgt, n, end));
        let more = self.b.select(up, below, above);
        let (int, nil, flag) = (self.int(abi::INT), self.int(abi::NIL), self.int(abi::BOOL));
        let tag = self.b.select(more, int, nil);
        let value = self.b.select(more, n, zero);
        self.put(a, tag, MemKind::I64, value);
        let bits = self.b.convert(ConvOp::Uext, Type::I64, more);
        self.put(c, flag, MemKind::I64, bits);
        let next = self.b.binary(Bin::Iadd, n, step);
        let next = self.b.select(more, next, n);
        self.b.store(MemKind::I64, self.base, next, (at * abi::WORD_BYTES + abi::BITS_OFFSET) as i32);
        self.or(slow, |l| l.call(Service::Next, a, b, c, 0))
    }

    /// Record the source position, as the service does.
    fn position(&mut self, line: u32, chunk: u32) {
        let at = ((self.scratch + abi::POSITION) * abi::WORD_BYTES) as i32;
        let (line, chunk) = (self.int(line), self.int(chunk));
        self.b.store(MemKind::I32, self.base, line, at + abi::AUX_OFFSET as i32);
        self.b.store(MemKind::I32, self.base, chunk, at + abi::BITS_OFFSET as i32);
    }
    fn reach(&mut self, state: usize, pc: usize) -> Result<Block, String> {
        if let Some(o) = &mut self.overlay { return Ok(o.edge(&mut self.b, (state, pc))); }
        if pc <= self.pc && self.typed.contains(&(state, pc)) {
            let block = self.b.create_block();
            self.returns.push((block, (state, pc)));
            return Ok(block);
        }
        if self.states.ends(state, pc) {
            return Ok(*self.ended.get_or_insert_with(|| self.b.create_block()));
        }
        self.entry((state, pc))
    }
    fn branch(&mut self, v: Value, when: bool, target: usize) -> Result<(), String> {
        let (to, next) = (self.at(target)?, self.b.create_block());
        if when { self.b.brif(v, to, &[], next, &[]); } else { self.b.brif(v, next, &[], to, &[]); }
        self.b.switch_to_block(next);
        Ok(())
    }
    /// The register where the open pack starts, for a zero count operand.
    fn window(&self, count: u32) -> Result<u32, String> {
        if count != 0 { return Ok(0); }
        self.open.ok_or_else(|| "open value window without a producer in this block".into())
    }
    fn return_values(&mut self, a: u32, count: u32, open: u32) -> Result<bool, String> {
        self.call(Service::Return, a, count, 0, open)?;
        let ok = self.int(aot_abi::OK);
        self.b.ret(&[ok]);
        Ok(false)
    }

    /// Continue at `done` on OK, leave on SUSPENDED and fail otherwise.
    fn parked(&mut self, status: Value, done: Option<Block>) {
        let parked = self.is_status(status, aot_abi::SUSPENDED);
        let (exit, other) = (self.exit_block(), self.b.create_block());
        self.b.brif(parked, exit, &[status], other, &[]);
        self.b.switch_to_block(other);
        let fail = self.failure();
        match done {
            Some(done) => {
                let ok = self.is_status(status, aot_abi::OK);
                self.b.brif(ok, done, &[], fail, &[status]);
            }
            None => self.b.jump(fail, &[status]),
        }
        self.known.clear();
    }
    /// Call a parking service, then emit its continuation from here on.
    fn park(&mut self, service: Service, a: u32, b: u32, c: u32, done: Option<Block>) -> Result<u32, String> {
        let resume = self.b.create_block();
        self.resumes.push((resume, None));
        let id = self.resumes.len() as u32;
        let status = self.raw(service, a, b, c, id)?;
        self.parked(status, done);
        self.b.switch_to_block(resume);
        Ok(id)
    }
    fn yield_values(&mut self, a: u32, b: u32, into: u32, c: u32) -> Result<(), String> {
        let open = self.window(b)?;
        self.park(Service::Yield, a, b, open, None)?;
        self.call(Service::Resumed, into, c, 0, 0)
    }

    /// Lower steps, the first of which is step `from` of its instruction. Whether control
    /// continues after the last.
    fn steps(&mut self, p: &Proto<L>, pc: usize, next: usize, from: usize, steps: &[Step]) -> Result<bool, String> {
        for (n, step) in (from..).zip(steps) {
            self.step = n;
            match step {
                Step::Service { service, a, b, c, imm } => {
                    if *service as u32 >= Service::Yield as u32 {
                        return Err("a suspension must use its own step".into());
                    }
                    if self.rules.has(Rules::NAMES_CALLEES) {
                        if let (Imm::Const(Const::Text(bytes)), Service::GetGlobal | Service::GetField) = (imm, service) {
                            let name = String::from_utf8_lossy(bytes).into_owned();
                            let spelled = match service {
                                Service::GetGlobal => name,
                                _ => self.spellings.get(b).map_or_else(|| name.clone(), |r| format!("{r}.{name}")),
                            };
                            self.spellings.insert(*a, spelled);
                        }
                    }
                    let mut imm = self.build.immediate(self.unit, imm)?;
                    if *service == Service::Call && *b == 0 { imm = self.window(0)?; }
                    if *service == Service::Line {
                        self.position(*a, imm);
                        continue;
                    }
                    if self.direct(*service, *a, *b, *c, imm)? { continue; }
                    if *service == Service::Call { self.call_function(*a, *b, *c, imm)?; } else { self.call(*service, *a, *b, *c, imm)?; }
                    if matches!(service, Service::Throw | Service::Fail) {
                        // Unreachable: the service never reports success.
                        let (exit, status) = (self.exit_block(), self.int(aot_abi::INVALID));
                        self.b.jump(exit, &[status]);
                        return Ok(false);
                    }
                    if *service == Service::Call { self.open = (*c == 0).then_some(*a); }
                }
                Step::Load { dst, value } => self.load(*dst as u32, value)?,
                Step::Intrinsic { dst, id: Intrinsic::Length, first, count: 1 } if self.in_loop() => {
                    self.build.pool.natives.insert(Intrinsic::Length as u32);
                    let (dst, on) = (*dst as u32, *first as u32);
                    self.length(dst, on, |l| l.call(Service::Intrinsic, dst, on, 1, Intrinsic::Length as u32))?;
                }
                Step::Intrinsic { dst, id: Intrinsic::GetAttribute, first, count: 3 } if self.callees.get(&pc) == Some(&(*dst as u32)) => {
                    let receiver = self.receivers[&(*dst as u32)];
                    self.call(Service::GetCallee, *dst as u32, *first as u32, receiver, 0)?;
                }
                Step::Intrinsic { dst, id, first, count } => {
                    self.build.pool.natives.insert(*id as u32);
                    self.call(Service::Intrinsic, *dst as u32, *first as u32, *count as u32, *id as u32)?
                }
                Step::Branch { test, when, target } => {
                    let v = self.truth(*test as u32)?;
                    self.branch(v, *when, *target)?;
                }
                Step::BranchNil { test, when, empty, target } => {
                    let tag = self.tag(*test as u32);
                    let limit = self.int(if *empty { abi::NULL } else { abi::NIL });
                    let v = self.b.icmp(IntCC::Ule, tag, limit);
                    self.branch(v, *when, *target)?;
                }
                Step::Jump { target } => {
                    let to = self.at(*target)?;
                    self.b.jump(to, &[]);
                    return Ok(false);
                }
                Step::Return { src } => {
                    let (a, n) = src.map_or((0, 1), |r| (r as u32, 2));
                    return self.return_values(a, n, 0);
                }
                Step::Yield { dst, src } => self.yield_values(*src as u32, 2, *dst as u32, 2)?,
                Step::Await { dst, src } => {
                    let done = self.b.create_block();
                    self.park(Service::Await, *dst as u32, *src as u32, 0, Some(done))?;
                    self.call(Service::Resumed, *dst as u32, 2, 0, 0)?;
                    self.b.jump(done, &[]);
                    self.b.switch_to_block(done);
                }
                Step::Delegate { dst, src } => {
                    let done = self.b.create_block();
                    let (a, b) = (*dst as u32, *src as u32);
                    let id = self.park(Service::Delegate, a, b, 0, Some(done))?;
                    // Every later resumption enters the same continuation.
                    let status = self.raw(Service::Delegate, a, b, 1, id)?;
                    self.parked(status, Some(done));
                    self.b.switch_to_block(done);
                }
                Step::OpenPack { first } => self.open = Some(*first as u32),
                Step::Core(i) => if !self.core(p, pc, next, i)? { return Ok(false); },
            }
        }
        Ok(true)
    }

    fn core(&mut self, p: &Proto<L>, pc: usize, next: usize, i: &Insn) -> Result<bool, String> {
        let (a, b, c) = (i.a() as u32, i.b() as u32, i.c() as u32);
        let op = i.op().ok_or("extension without a lowering")?;
        let s = self.scratch;
        let target = || i.target(pc).ok_or("invalid branch");
        if let Some(arith) = ArithOp::of(op) {
            self.arith(p, arith, op.arithmetic_constant(), a, b, c)?;
            return Ok(true);
        }
        match op {
            Op::Nop | Op::Capture | Op::PushHandler | Op::PopHandler => {}
            Op::Move => self.copy(a, b)?,
            Op::MoveFrom => self.copy(a, i.aux)?,
            Op::MoveTo => self.copy(i.aux, a)?,
            Op::LoadNil => self.call(Service::Clear, a, b, 0, 0)?,
            Op::LoadBool => {
                self.load(a, &Const::Bool(b != 0))?;
                let to = self.at(target()?)?;
                self.b.jump(to, &[]);
                return Ok(false);
            }
            Op::LoadInt => {
                let value = self.build.adapter.constant(&L::from_int(i.d() as i64)).ok_or("integer constant")?;
                self.load(a, &value)?;
            }
            Op::LoadK | Op::LoadKX => {
                let value = self.build.constant(p, if op == Op::LoadK { i.du() } else { i.aux as usize })?;
                self.load(a, &value)?;
            }
            Op::GetUpval => self.call(Service::GetUpvalue, a, b, 0, 0)?,
            Op::GetUpvalCell => self.call(Service::GetUpvalueCell, a, b, 0, 0)?,
            Op::SetUpvalCell => self.call(Service::SetUpvalueCell, a, b, 0, 0)?,
            Op::NewCell => self.call(Service::NewCell, a, b, 0, 0)?,
            Op::GetCell => self.access(Service::GetCell, a, b, 0)?,
            Op::SetCell => self.access(Service::SetCell, a, b, 0)?,
            Op::NewClosure => {
                // A capture may name the destination, so build it aside.
                let f = self.build.immediate(self.unit, &Imm::Child(i.du()))?;
                self.call(Service::Closure, s + 1, 0, 0, f)?;
                for n in 0..usize::from(p.protos[i.du()].nupvals) {
                    let capture = p.insn(pc + i.len as usize + n).ok_or("missing capture")?;
                    let outer = u32::from(capture.a() != CAPTURE_REG as usize);
                    self.call(Service::Capture, s + 1, n as u32, capture.b() as u32, outer)?;
                }
                self.call(Service::Copy, a, s + 1, 0, 0)?;
                self.call(Service::Clear, s + 1, 0, 0, 0)?;
            }
            Op::GetGlobal | Op::SetGlobal | Op::GetField | Op::SetField | Op::Method => {
                let name = self.build.constant(p, i.k())?;
                let k = self.build.pool.add(&name);
                if let Const::Text(bytes) = &name {
                    let field = String::from_utf8_lossy(bytes).into_owned();
                    let spelled = match op {
                        Op::GetGlobal => Some(field),
                        Op::GetField | Op::Method => {
                            let receiver = self.spellings.get(&b).cloned()
                                .or_else(|| p.locals_at(pc).find(|l| u32::from(l.reg) == b).map(|l| l.name.to_string()));
                            let joint = if op == Op::Method { ':' } else { '.' };
                            Some(receiver.map_or(field.clone(), |r| format!("{r}{joint}{field}")))
                        }
                        _ => None,
                    };
                    match spelled {
                        Some(s) => { self.spellings.insert(a, s); }
                        None => { self.spellings.remove(&a); }
                    }
                }
                let service = match op {
                    Op::GetGlobal => Service::GetGlobal,
                    Op::SetGlobal => Service::SetGlobal,
                    Op::GetField => Service::GetField,
                    Op::SetField => Service::SetField,
                    _ => Service::Method,
                };
                self.call(service, a, b, 0, k)?;
            }
            Op::GetIndex => self.access(Service::GetIndex, a, b, c)?,
            Op::SetIndex => self.access(Service::SetIndex, a, b, c)?,
            Op::Neg => {
                let tests = [self.has_tag(b, abi::NUM), self.plain(a)];
                let guard = self.all(&tests);
                self.fast(guard, |l| {
                    let v = l.bits(MemKind::F64, b);
                    let (tag, v) = (l.int(abi::NUM), l.b.unary(UnaryOp::Fneg, v));
                    l.put(a, tag, MemKind::F64, v);
                }, |l| l.call(Service::Neg, a, b, 0, 0))?;
            }
            Op::Not => self.call(Service::Test, a, b, 0, 1)?,
            Op::Len => self.access(Service::Len, a, b, 0)?,
            Op::Concat => self.call(Service::Concat, a, b, c, 0)?,
            Op::Eq | Op::Ne | Op::Lt | Op::Le | Op::Gt | Op::Ge =>
                self.call(Service::Compare, a, b, c, CmpOp::of(op).unwrap() as u32)?,
            Op::Jump | Op::JumpBack | Op::JumpX => {
                let to = self.at(target()?)?;
                self.b.jump(to, &[]);
                return Ok(false);
            }
            Op::JumpIf | Op::JumpIfNot => {
                let v = self.truth(a)?;
                self.branch(v, op == Op::JumpIf, target()?)?;
            }
            Op::JumpIfEq | Op::JumpIfNe | Op::JumpIfLt | Op::JumpIfLe | Op::JumpIfGt | Op::JumpIfGe => {
                let v = self.compare(CmpOp::of(op).unwrap(), a, i.aux & 0xff)?;
                self.branch(v, i.aux & CMP_NEGATE == 0, target()?)?;
            }
            Op::Call | Op::CallWide => {
                let args = if op == Op::CallWide { i.aux + 1 } else { b };
                let open = self.window(args)?;
                let site = if self.rules.has(Rules::NAMES_CALLEES) {
                    self.spellings.get(&a).cloned().map_or(0, |s| self.build.callee(&s))
                } else { 0 };
                self.call_function(a, args, c | site << abi::SITE_SHIFT, open)?;
                self.spellings.remove(&a);
                self.open = (c == 0).then_some(a);
            }
            Op::TailCall => {
                let open = self.window(b)?;
                self.call(Service::Call, a, b, 0, open)?;
                return self.return_values(a, 0, a);
            }
            Op::Return => {
                let open = self.window(b)?;
                return self.return_values(a, b, open);
            }
            Op::Varargs => {
                self.call(Service::Varargs, a, b, 0, 0)?;
                self.open = (b == 0).then_some(a);
            }
            Op::ForNPrep => {
                self.call(Service::ForPrep, a, s, 0, 0)?;
                let v = self.flag(s);
                self.branch(v, false, target()?)?;
            }
            Op::ForNLoop => self.for_loop(a, target()?)?,
            Op::ForGenPrep => {
                self.call(Service::ForInPrep, a, 0, 0, 0)?;
                let to = self.at(target()?)?;
                self.b.jump(to, &[]);
                return Ok(false);
            }
            Op::ForGenCall => self.call(Service::ForInNext, a, c, 0, 0)?,
            Op::ForGenLoop => {
                let tag = self.tag(a + 3);
                let nil = self.int(abi::NIL);
                let more = self.b.icmp(IntCC::Ne, tag, nil);
                let (body, done) = (self.b.create_block(), self.at(next)?);
                self.b.brif(more, body, &[], done, &[]);
                self.b.switch_to_block(body);
                self.copy(a + 2, a + 3)?;
                let to = self.at(target()?)?;
                self.b.jump(to, &[]);
                return Ok(false);
            }
            Op::Yield => {
                self.yield_values(a, b, a, c)?;
                self.open = (c == 0).then_some(a);
            }
            other => return Err(format!("no dynamic lowering for {other:?}")),
        }
        Ok(true)
    }

    fn for_loop(&mut self, a: u32, body: usize) -> Result<(), String> {
        let (to, next) = (self.at(body)?, self.b.create_block());
        let (quick, commit, slow) = (self.b.create_block(), self.b.create_block(), self.b.create_block());
        let tests = [a, a + 1, a + 2].map(|r| self.has_tag(r, abi::NUM));
        let guard = self.all(&tests);
        self.b.brif(guard, quick, &[], slow, &[]);
        self.b.switch_to_block(quick);
        let [limit, step, index] = [a, a + 1, a + 2].map(|r| self.bits(MemKind::F64, r));
        let n = self.b.binary(Bin::Fadd, index, step);
        let zero = self.b.f64const(0.0);
        let ascending = self.b.fcmp(FloatCC::Gt, step, zero);
        let (up, down) = (self.b.fcmp(FloatCC::Le, n, limit), self.b.fcmp(FloatCC::Ge, n, limit));
        let within = self.b.select(ascending, up, down);
        self.b.brif(within, commit, &[], next, &[]);
        self.b.switch_to_block(commit);
        let tag = self.int(abi::NUM);
        self.put(a + 2, tag, MemKind::F64, n);
        self.b.jump(to, &[]);
        self.b.switch_to_block(slow);
        self.call(Service::ForLoop, a, self.scratch, 0, 0)?;
        let v = self.flag(self.scratch);
        self.b.brif(v, to, &[], next, &[]);
        self.b.switch_to_block(next);
        self.known.clear();
        Ok(())
    }
}
