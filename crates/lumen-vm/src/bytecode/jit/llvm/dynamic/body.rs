//! Lower one function over register words. Values live in memory between
//! instructions, so every join and backedge is trivially consistent. Tags
//! already proven in the current block skip their check.
use super::program::{body_signature, Build, Host, Refs};
use super::twin::{self, Kind, Sites};
use crate::aot_abi::{self, dynamic::{self as abi, Intrinsic, Rules, Service}};
use crate::bytecode::jit::translate::{fcc, icc};
use crate::ir::fit::{counted, first};
use crate::ir::{self, Arith, Capture, Compare, Const, Flow, Node, Number, Op, Operand, Results, Spread};
use lumen_codegen::{
    BinaryOp as Bin, Block, CheckedOp, ConvOp, FloatCC, Function, FunctionBuilder, IntCC, MemKind, Type, UnaryOp, Value,
};
use std::collections::{BTreeMap, BTreeSet};

/// Bit of a continuation id: an exception is pending at that point.
const RAISED: u32 = 1 << 31;

pub(super) mod typed;

/// Branches that share one returning block. A function with thousands of calls would give
/// a single one that many predecessors, which costs the backend quadratic time.
const EXIT_USES: u32 = 64;

struct Lower<'a, 'f, 'p> {
    build: &'a mut Build<'p>,
    sites: &'a Sites,
    f: &'p ir::Function,
    pc: usize,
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
    flow: Flow,
    /// The state of the current instruction, and the one after it.
    state: usize,
    out: usize,
    /// Continuations in id order, with the entry for a raised exception.
    resumes: Vec<(Block, Option<Block>)>,
}

/// What the analysis of a function lets its lowering do.
pub(super) struct Plan {
    pub flow: Flow,
    pub typed: Option<typed::Typed>,
    /// Where an iterator is made that only `Next` reads, with its register.
    pub iterators: BTreeMap<usize, u32>,
    /// The attribute reads whose result is only called, with its register.
    pub callees: BTreeMap<usize, u32>,
}

/// Returns the function and how many registers its activation needs.
pub(super) fn lower(build: &mut Build<'_>, sites: &Sites, plan: Plan, unit: u32) -> Result<(Function, usize), String> {
    let p = &build.ir.functions[unit as usize];
    let Plan { flow, typed, iterators, callees } = plan;
    let distinct: BTreeSet<u32> = iterators.values().copied().collect();
    let ranges: BTreeMap<u32, u32> = distinct.into_iter().zip((p.regs as u32..).step_by(3)).collect();
    let registers = p.regs + 3 * ranges.len();
    let distinct: BTreeSet<u32> = callees.values().copied().collect();
    let receivers: BTreeMap<u32, u32> = distinct.into_iter().zip(registers as u32..).collect();
    let registers = registers + receivers.len();
    let mut f = Function::new(&*p.name, body_signature());
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let (ctx, base, at) = (b.block_params(entry)[0], b.block_params(entry)[1], b.block_params(entry)[2]);
    let first = flow.entry();
    let order: Vec<(Node, usize)> = flow.nodes.iter().map(|(&n, &out)| (n, out)).collect();
    let mut leaders = BTreeSet::from([first]);
    let mut loops = Vec::new();
    for (n, &((state, pc), out)) in order.iter().enumerate() {
        let op = &p.code[pc].op;
        let following = order.get(n + 1).map(|&(node, _)| node);
        loops.extend(op.target().filter(|&to| to <= pc).map(|to| (to, pc)));
        leaders.extend(op.target().map(|to| flow.node(out, to)));
        let apart = matches!(op, Op::ForInLoop { .. });
        if !op.ends() && (apart || Some(flow.node(out, pc + 1)) != following) { leaders.insert(flow.node(out, pc + 1)); }
        if let Op::Enter { handler, .. } = op { leaders.insert(flow.node(state, *handler)); }
    }
    let frame = flow.none();
    leaders.extend(p.frame_handler.map(|h| (frame, h.at)));
    // Where the typed body can fall back to this one.
    let labels = leaders.clone();
    if let Some(t) = &typed { leaders.extend(t.fallbacks()); }
    let blocks = leaders.into_iter().map(|node| (node, b.create_block())).collect();
    let rules = build.ir.rules;
    let mut l = Lower {
        build, sites, f: p, pc: 0, b, refs: Refs::new(), unit, ctx, base, rules, scratch: registers as u32, iterators, ranges, loops, callees, receivers,
        typed: typed.iter().flat_map(|t| t.entries()).collect(), returns: vec![], known: BTreeMap::new(), spellings: BTreeMap::new(),
        blocks, pads: BTreeMap::new(), raised: BTreeMap::new(), exits: vec![], ended: None, overlay: None, flow, state: 0, out: 0, resumes: vec![],
    };
    // Where control falls from the previous instruction.
    let mut falls = None;
    for ((state, pc), out) in order {
        if let Some(&block) = l.blocks.get(&(state, pc)) {
            if let Some((from, to)) = falls.take() {
                let to = l.reach(from, to)?;
                l.b.jump(to, &[]);
            }
            l.b.switch_to_block(block);
            l.known.clear();
            if labels.contains(&(state, pc)) { l.spellings.clear(); }
        } else if falls.take().map(|(from, to)| l.flow.node(from, to)) != Some((state, pc)) {
            return Err(format!("the instruction at {pc} has no incoming edge"));
        }
        (l.state, l.out, l.pc) = (state, out, pc);
        let place = p.code[pc].at;
        l.b.set_source(place.line, place.column);
        if l.op().map_err(|why| format!("line {}, at {pc}: {why}", place.line))? { falls = Some((out, pc + 1)); }
    }
    if let Some((from, to)) = falls {
        let to = l.reach(from, to)?;
        l.b.jump(to, &[]);
    }
    let quick = typed.map(|t| l.typed_body(t, &labels)).transpose()?;
    if let (Some(block), Some(h)) = (l.ended, p.frame_handler) {
        (l.state, l.out) = (frame, frame);
        l.b.switch_to_block(block);
        l.known.clear();
        l.load(h.value as u32, &Const::Nil)?;
        let to = l.entry((frame, h.at))?;
        l.b.jump(to, &[]);
    }
    l.landing_pads()?;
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
    Ok((f, registers))
}

impl Lower<'_, '_, '_> {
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
        if self.flow.handlers(self.state).is_empty() { return self.exit_block(); }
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
    fn landing_pads(&mut self) -> Result<(), String> {
        for (state, block) in std::mem::take(&mut self.raised) {
            self.state = state;
            let fail = self.failure();
            self.b.switch_to_block(block);
            let exception = self.int(aot_abi::EXCEPTION);
            self.b.jump(fail, &[exception]);
        }
        for (state, block) in std::mem::take(&mut self.pads) {
            let mut outer = self.flow.handlers(state).to_vec();
            let Some(handler) = outer.pop() else { continue };
            let outer = self.flow.id(outer);
            self.b.switch_to_block(block);
            let status = self.b.block_params(block)[0];
            let hit = self.is_status(status, aot_abi::EXCEPTION);
            let (claim, exit) = (self.b.create_block(), self.exit_block());
            self.b.brif(hit, claim, &[], exit, &[status]);
            self.b.switch_to_block(claim);
            let status = self.raw(Service::Catch, handler.value as u32, u32::from(!handler.cleanup), 0, 0)?;
            let ok = self.is_status(status, aot_abi::OK);
            let pad = self.entry((outer, handler.at))?;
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
        if self.build.ir.suspends && calls {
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
        let Some(site) = self.sites.get(&(self.unit, self.pc)) else { return self.call(Service::Call, a, b, c, imm) };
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

    fn arith(&mut self, op: Arith, a: u32, x: u32, rhs: &Operand, in_place: bool) -> Result<(), String> {
        let (k, y) = match rhs { Operand::Const(k) => (Some(k), 0), Operand::Reg(r) => (None, *r as u32) };
        let (c, imm) = match k {
            Some(k) => (self.build.pool.add(k), op as u32 | abi::CONSTANT),
            None => (y, op as u32),
        };
        let imm = if in_place { imm | abi::IN_PLACE } else { imm };
        let slow = move |l: &mut Self| l.call(Service::Arith, a, x, c, imm);
        // A program on 32-bit integers rarely gets here with a double.
        if self.build.ir.usual == Number::Int32 { return slow(self); }
        if let (Some(Const::Int(n)), Some(op)) = (k, match op {
            Arith::Add => Some(CheckedOp::IaddOv),
            Arith::Sub => Some(CheckedOp::IsubOv),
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
            Arith::Add => Bin::Fadd,
            Arith::Sub => Bin::Fsub,
            Arith::Mul => Bin::Fmul,
            Arith::Div if !self.rules.has(Rules::ZERO_DIVISION_THROWS) => Bin::Fdiv,
            _ => return slow(self),
        };
        let rhs = match k {
            Some(Const::Num(n)) => Some(*n),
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
    fn compare(&mut self, op: Compare, x: u32, y: u32) -> Result<Value, String> {
        let s = self.scratch;
        let Some(number) = op.number() else {
            self.call(Service::Compare, s, x, y, op as u32)?;
            return Ok(self.flag(s));
        };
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
        let v = self.b.fcmp(fcc(number), a, b);
        self.b.jump(out, &[v]);
        self.b.switch_to_block(mixed);
        let guard = both(self, abi::INT);
        self.b.brif(guard, ints, &[], slow, &[]);
        self.b.switch_to_block(ints);
        let (a, b) = (self.bits(MemKind::I64, x), self.bits(MemKind::I64, y));
        let v = self.b.icmp(icc(number), a, b);
        self.b.jump(out, &[v]);
        self.b.switch_to_block(slow);
        // A hook may return any value. Branches test its truth.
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

    fn access(&mut self, service: Service, a: u32, b: u32, c: u32, imm: u32) -> Result<(), String> {
        if self.direct(service, a, b, c, imm)? { Ok(()) } else { self.call(service, a, b, c, imm) }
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
            None => self.build.ir.usual == Number::Double,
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
        if self.flow.ends(state, pc) {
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
    /// Remember how the source names what an instruction loads, for errors about calling it.
    fn spell(&mut self, op: &Op) {
        if !self.rules.has(Rules::NAMES_CALLEES) { return; }
        let named = match op {
            Op::GetGlobal { dst, name: Const::Text(name), .. } => Some((*dst, None, name)),
            Op::GetField { dst, on, name: Const::Text(name), .. } => Some((*dst, Some((*on, '.')), name)),
            Op::Method { dst, on, name: Const::Text(name) } => Some((*dst, Some((*on, ':')), name)),
            _ => None,
        };
        let spelled = named.map(|(dst, on, name)| {
            let name = String::from_utf8_lossy(name);
            let on = on.and_then(|(on, joint)| {
                let local = || self.f.locals.iter().find(|l| l.reg == on && (l.from..l.to).contains(&self.pc)).map(|l| l.name.to_string());
                self.spellings.get(&(on as u32)).cloned().or_else(local).map(|on| format!("{on}{joint}"))
            });
            (dst as u32, format!("{}{name}", on.unwrap_or_default()))
        });
        op.visit(&mut |r, writes| if writes { self.spellings.remove(&(r as u32)); });
        self.spellings.extend(spelled);
    }

    /// Lower the instruction at `pc`. Whether control continues with the next one.
    fn op(&mut self) -> Result<bool, String> {
        let f = self.f;
        let op = &f.code[self.pc].op;
        let site = match op {
            Op::Call { callee, .. } if self.rules.has(Rules::NAMES_CALLEES) =>
                self.spellings.get(&(*callee as u32)).cloned().map_or(0, |s| self.build.callee(&s)),
            _ => 0,
        };
        self.spell(op);
        let r = |r: &usize| *r as u32;
        let s = self.scratch;
        match op {
            Op::Nop | Op::Enter { .. } | Op::Leave => {}
            Op::Const { dst, value } => self.load(r(dst), value)?,
            Op::Copy { dst, src } => self.copy(r(dst), r(src))?,
            Op::Clear { count: 0, .. } => {}
            Op::Clear { first, count } => self.call(Service::Clear, r(first), r(count) - 1, 0, 0)?,

            Op::NewCell { dst, src } => self.call(Service::NewCell, r(dst), r(src), 0, 0)?,
            Op::GetCell { dst, cell, unset } => self.access(Service::GetCell, r(dst), r(cell), u32::from(*unset), 0)?,
            Op::SetCell { cell, src } => self.access(Service::SetCell, r(cell), r(src), 0, 0)?,
            Op::GetCapture { dst, index } => self.call(Service::GetUpvalue, r(dst), r(index), 0, 0)?,
            Op::GetCapturedCell { dst, index } => self.call(Service::GetUpvalueCell, r(dst), r(index), 0, 0)?,
            Op::SetCapturedCell { index, src } => self.call(Service::SetUpvalueCell, r(src), r(index), 0, 0)?,
            Op::Closure { dst, function, captures } => {
                // A capture may name the destination, so build it aside.
                let aside = captures.contains(&Capture::Reg(*dst));
                let at = if aside { s + 1 } else { r(dst) };
                self.call(Service::Closure, at, 0, 0, r(function))?;
                for (n, capture) in captures.iter().enumerate() {
                    let (from, outer) = match capture { Capture::Reg(from) => (from, 0), Capture::Outer(from) => (from, 1) };
                    self.call(Service::Capture, at, n as u32, r(from), outer)?;
                }
                if aside {
                    self.call(Service::Copy, r(dst), at, 0, 0)?;
                    self.call(Service::Clear, at, 0, 0, 0)?;
                }
            }

            Op::GetGlobal { dst, name, optional } => {
                let name = self.build.pool.add(name);
                self.call(Service::GetGlobal, r(dst), 0, u32::from(*optional), name)?;
            }
            Op::SetGlobal { name, src } => { let name = self.build.pool.add(name); self.call(Service::SetGlobal, r(src), 0, 0, name)?; }

            Op::Binary { dst, op, lhs, rhs, in_place } => self.arith(*op, r(dst), r(lhs), rhs, *in_place)?,
            Op::Negate { dst, src } => {
                let (a, b) = (r(dst), r(src));
                let tests = [self.has_tag(b, abi::NUM), self.plain(a)];
                let guard = self.all(&tests);
                self.fast(guard, |l| {
                    let v = l.bits(MemKind::F64, b);
                    let (tag, v) = (l.int(abi::NUM), l.b.unary(UnaryOp::Fneg, v));
                    l.put(a, tag, MemKind::F64, v);
                }, |l| l.call(Service::Neg, a, b, 0, 0))?;
            }
            Op::Invert { dst, src } => self.call(Service::Invert, r(dst), r(src), 0, 0)?,
            Op::Truth { dst, src, negate } => self.call(Service::Test, r(dst), r(src), 0, u32::from(*negate))?,
            Op::Compare { dst, op, lhs, rhs } => self.call(Service::Compare, r(dst), r(lhs), r(rhs), *op as u32)?,
            Op::Convert { dst, src, to, narrow } => self.call(Service::Convert, r(dst), r(src), *narrow as u32, *to)?,
            Op::Length { dst, src } => self.access(Service::Len, r(dst), r(src), 0, 0)?,
            Op::Concat { dst, parts } => { let at = first(parts); self.call(Service::Concat, r(dst), at, at + parts.len() as u32 - 1, 0)?; }
            Op::Format { dst, src, quoted, spec } => self.call(Service::Format, r(dst), r(src), spec.map_or(0, |r| r as u32), u32::from(*quoted))?,

            Op::GetIndex { dst, on, key } => self.access(Service::GetIndex, r(dst), r(on), r(key), 0)?,
            Op::SetIndex { on, key, src } => self.access(Service::SetIndex, r(src), r(on), r(key), 0)?,
            Op::GetField { dst, on, name, called } => {
                let name = self.build.pool.add(name);
                self.call(Service::GetField, r(dst), r(on), u32::from(*called), name)?;
            }
            Op::SetField { on, name, src } => { let name = self.build.pool.add(name); self.call(Service::SetField, r(src), r(on), 0, name)?; }
            Op::Method { dst, on, name } => { let name = self.build.pool.add(name); self.call(Service::Method, r(dst), r(on), 0, name)?; }
            Op::Delete { on, key, existed } => self.call(Service::Delete, r(on), r(key), r(existed), 0)?,
            Op::Contains { dst, item, on } => self.call(Service::Contains, r(dst), r(item), r(on), 0)?,
            Op::GetSlice { dst, on, range } => self.call(Service::Slice, r(dst), r(on), first(range), 0)?,
            Op::SetSlice { on, range, src } => self.call(Service::SetSlice, r(on), r(src), first(range), 0)?,
            Op::GetParent { dst, receiver, after, name } => {
                let name = self.build.pool.add(name);
                self.call(Service::GetSuper, r(dst), r(receiver), r(after), name)?;
            }
            Op::Accessor { on, key, function, setter } => self.call(Service::Accessor, r(on), r(key), r(function), u32::from(*setter))?,

            Op::New { dst, kind, items } => {
                let pairs = matches!(*kind, abi::MAP | abi::OBJECT | abi::CLASS);
                self.call(Service::New, r(dst), first(items), items.len() as u32 / if pairs { 2 } else { 1 }, *kind)?;
            }
            Op::NewObject { dst, kind, proto } => self.call(Service::NewObject, r(dst), r(proto), 0, *kind)?,
            Op::NewClass { dst, name, bases } => {
                let name = self.build.pool.add(name);
                self.call(Service::NewClass, r(dst), first(bases), bases.len() as u32, name)?;
            }
            Op::NewFilled { dst, count, fill } => { let fill = self.build.pool.add(fill); self.call(Service::NewFilled, r(dst), r(count), 0, fill)?; }
            Op::NewRepeated { dst, kind, count, fill } => self.call(Service::NewRepeated, r(dst), r(count), r(fill), *kind)?,
            Op::Append { to, items } => self.call(Service::Append, r(to), first(&items.regs), items.regs.len() as u32, u32::from(items.open))?,
            Op::Extend { to, from } => self.call(Service::Extend, r(to), r(from), 0, 0)?,
            Op::SetRun { on, at, items } => {
                let open = if items.open { abi::OPEN_PACK } else { 0 };
                self.call(Service::SetRun, r(on), first(&items.regs), items.regs.len() as u32, at | open)?;
            }
            Op::CopyValue { dst, src } => self.call(Service::CopyValue, r(dst), r(src), 0, 0)?,
            Op::GetPrototype { dst, src } => self.call(Service::GetPrototype, r(dst), r(src), 0, 0)?,
            Op::SetPrototype { on, proto } => self.call(Service::SetPrototype, r(on), r(proto), 0, 0)?,
            Op::InstanceOf { dst, src, class } => self.call(Service::InstanceOf, r(dst), r(src), r(class), 0)?,

            Op::Call { callee, receiver, args, results } => {
                let (count, open) = counted(r(callee) + 1, args);
                let want = match results { Results::To { count, .. } => *count as u32 + 1, Results::Open => 0 };
                let passes = if receiver.is_some() { abi::RECEIVER } else { 0 };
                self.call_function(r(callee), count, want | passes | site << abi::SITE_SHIFT, open)?;
            }
            Op::TailCall { callee, args } => {
                let (count, open) = counted(r(callee) + 1, args);
                self.call(Service::Call, r(callee), count, 0, open)?;
                return self.return_values(r(callee), 0, r(callee));
            }
            Op::CallList { dst, callee, list, names } => self.call(Service::CallList, r(dst), r(callee), r(list), names.map_or(0, |r| r as u32 + 1))?,
            Op::Construct { dst, args, .. } => self.call(Service::Construct, r(dst), args.len() as u32 + 1, 0, 0)?,
            Op::Return { values } => {
                let at = first(&values.regs);
                let (count, open) = counted(at, values);
                return self.return_values(at, count, open);
            }
            Op::Varargs { results } => { let (at, count) = wanted(results); self.call(Service::Varargs, at, count, 0, 0)?; }
            Op::RestList { dst, tuple } => self.call(Service::RestList, r(dst), 0, 0, u32::from(*tuple))?,
            Op::ArgCount { dst } => self.call(Service::ArgCount, r(dst), 0, 0, 0)?,

            Op::ForPrep { at, exit } => {
                self.call(Service::ForPrep, r(at), s, 0, 0)?;
                let v = self.flag(s);
                self.branch(v, false, *exit)?;
            }
            Op::ForLoop { at, body } => self.for_loop(r(at), *body)?,
            Op::ForInPrep { at, to } => {
                self.call(Service::ForInPrep, r(at), 0, 0, 0)?;
                return self.jump(*to);
            }
            Op::ForInNext { at, count } => self.call(Service::ForInNext, r(at), r(count), 0, 0)?,
            Op::ForInLoop { at, body } => {
                let a = r(at);
                let tag = self.tag(a + 3);
                let nil = self.int(abi::NIL);
                let more = self.b.icmp(IntCC::Ne, tag, nil);
                let (next, done) = (self.b.create_block(), self.at(self.pc + 1)?);
                self.b.brif(more, next, &[], done, &[]);
                self.b.switch_to_block(next);
                self.copy(a + 2, a + 3)?;
                return self.jump(*body);
            }
            Op::Iterate { dst, src, over } => self.access(Service::Iterate, r(dst), r(src), 0, *over as u32)?,
            Op::Next { dst, iterator, has } => self.access(Service::Next, r(dst), r(iterator), r(has), 0)?,
            Op::Unpack { first, count, src, how } => {
                let how = match how { Spread::Pad => 0, Spread::Exact => 1, Spread::Rest(n) => 2 + *n as u32 };
                self.call(Service::Unpack, r(first), r(src), r(count), how)?;
            }
            Op::CloseIterator { iterator, result } => {
                let (value, called) = result.unwrap_or_default();
                self.call(Service::CloseIterator, r(iterator), r(&value), r(&called), u32::from(result.is_some()))?;
            }

            Op::Throw { value, keeps_frames } => return self.leave(Service::Throw, r(value), if *keeps_frames { abi::THROW_KEEPS_FRAMES } else { 0 }),
            Op::Fail { code } => return self.leave(Service::Fail, 0, *code),

            Op::Yield { values, results } => {
                let at = first(&values.regs);
                let (count, open) = counted(at, values);
                self.park(Service::Yield, at, count, open, None)?;
                let (into, count) = wanted(results);
                self.call(Service::Resumed, into, count, 0, 0)?;
            }
            Op::Await { dst, src } => {
                let done = self.b.create_block();
                self.park(Service::Await, r(dst), r(src), 0, Some(done))?;
                self.call(Service::Resumed, r(dst), 2, 0, 0)?;
                self.b.jump(done, &[]);
                self.b.switch_to_block(done);
            }
            Op::Delegate { dst, src } => {
                let done = self.b.create_block();
                let (a, b) = (r(dst), r(src));
                let id = self.park(Service::Delegate, a, b, 0, Some(done))?;
                // Every later resumption enters the same continuation.
                let status = self.raw(Service::Delegate, a, b, 1, id)?;
                self.parked(status, Some(done));
                self.b.switch_to_block(done);
            }

            Op::Library { dst, id, args } => {
                self.build.pool.natives.insert(*id as u32);
                let (dst, at, count) = (r(dst), first(args), args.len() as u32);
                match (id, self.callees.get(&self.pc)) {
                    (Intrinsic::Length, _) if count == 1 && self.in_loop() =>
                        self.length(dst, at, |l| l.call(Service::Intrinsic, dst, at, 1, Intrinsic::Length as u32))?,
                    (Intrinsic::GetAttribute, Some(&to)) if to == dst => {
                        let receiver = self.receivers[&dst];
                        self.call(Service::GetCallee, dst, at, receiver, 0)?;
                    }
                    _ => self.call(Service::Intrinsic, dst, at, count, *id as u32)?,
                }
            }
            Op::Line { line, chunk } => { let chunk = self.build.pool.add(chunk); self.position(*line, chunk); }

            Op::Jump { to } => return self.jump(*to),
            Op::Branch { test, when, to } => { let v = self.truth(r(test))?; self.branch(v, *when, *to)?; }
            Op::BranchNil { test, when, empty, to } => {
                let tag = self.tag(r(test));
                let limit = self.int(if *empty { abi::NULL } else { abi::NIL });
                let v = self.b.icmp(IntCC::Ule, tag, limit);
                self.branch(v, *when, *to)?;
            }
            Op::BranchCompare { op, lhs, rhs, when, to } => { let v = self.compare(*op, r(lhs), r(rhs))?; self.branch(v, *when, *to)?; }
        }
        Ok(true)
    }

    fn jump(&mut self, to: usize) -> Result<bool, String> {
        let to = self.at(to)?;
        self.b.jump(to, &[]);
        Ok(false)
    }

    /// Call a service that raises an error.
    fn leave(&mut self, service: Service, a: u32, imm: u32) -> Result<bool, String> {
        self.call(service, a, 0, 0, imm)?;
        // Unreachable: the service never reports success.
        let (exit, status) = (self.exit_block(), self.int(aot_abi::INVALID));
        self.b.jump(exit, &[status]);
        Ok(false)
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

/// The first register of results and their number plus one, or zero for all.
fn wanted(results: &Results) -> (u32, u32) {
    match results { Results::To { first, count } => (*first as u32, *count as u32 + 1), Results::Open => (0, 0) }
}
