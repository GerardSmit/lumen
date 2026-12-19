//! Lower one function over register words. Values live in memory between
//! instructions, so every join and backedge is trivially consistent. Tags
//! already proven in the current block skip their check.
use super::direct;
use super::program::{body_signature, Build, Host, Refs};
use super::twin::{self, Kind, Sites};
use crate::aot_abi::{self, dynamic::{self as abi, Intrinsic, Rules, Service}};
use crate::bytecode::jit::emit;
use crate::bytecode::ArithOp;
use crate::ir::{self, Args, Arith, Capture, Compare, Const, Flow, Node, Number, Op, Operand, Reg, Results, Spread};
use lumen_codegen::{
    BinaryOp as Bin, Block, CheckedOp, ConvOp, Function, FunctionBuilder, IntCC, MemKind, Type, UnaryOp, Value,
};
use std::collections::{BTreeMap, BTreeSet};

/// Bit of a continuation id: an exception is pending at that point.
const RAISED: u32 = 1 << 31;
/// The addresses of the caches of field sites, two words each.
const CACHE: u32 = 1 << 28;
/// The state module of those caches.
const CACHES: u32 = 0xd2;

/// The first of consecutive registers, or zero when there are none.
fn first(regs: &[Reg]) -> u32 { regs.first().map_or(0, |&r| r as u32) }

/// The operands of a service that takes `count + 1`, or zero and where the open values start.
fn counted(first: u32, args: &Args) -> (u32, u32) {
    let count = args.regs.len() as u32;
    if args.open { (0, first + count) } else { (count + 1, 0) }
}

pub(super) mod typed;

/// Branches that share one returning block. A function with thousands of calls would give
/// a single one that many predecessors, which costs the backend quadratic time.
const EXIT_USES: u32 = 64;
/// A function of more instructions than this lowers what runs outside its loops to services
/// alone: such code runs about once, as the body of a module does, and its inline cases would
/// only make the object larger and its compilation slower.
const LARGE: usize = 1500;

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
    /// Where the value of a register is read for the last time.
    ends: ir::live::Ends,
    /// The exit of every return of one value, once one needs it.
    returned: Option<Block>,
    /// The registers that hold no reference, and those to release on the way into a loop.
    clean: ir::live::Clean,
    /// Where control enters such a loop from outside it, by the node it enters at, with an
    /// instruction outside the loop that goes there.
    preheaders: BTreeMap<Node, (Block, usize)>,
    /// Releasing the registers of a loop on its way in.
    releasing: bool,
    /// See [`LARGE`].
    large: bool,
}

/// What the analysis of a function lets its lowering do.
pub(super) struct Plan {
    pub flow: Flow,
    pub typed: Option<typed::Typed>,
    /// Where an iterator is made that only `Next` reads, with its register.
    pub iterators: BTreeMap<usize, u32>,
    pub ends: ir::live::Ends,
    pub clean: ir::live::Clean,
}

/// Returns the function and how many registers its activation needs.
pub(super) fn lower(build: &mut Build<'_>, sites: &Sites, plan: Plan, unit: u32) -> Result<(Function, usize), String> {
    let p = &build.ir.functions[unit as usize];
    let Plan { flow, typed, iterators, ends, clean } = plan;
    let distinct: BTreeSet<u32> = iterators.values().copied().collect();
    let ranges: BTreeMap<u32, u32> = distinct.into_iter().zip((p.regs as u32..).step_by(3)).collect();
    let registers = p.regs + 3 * ranges.len();
    let mut f = Function::new(&*p.name, body_signature());
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let (ctx, base, at) = (b.block_params(entry)[0], b.block_params(entry)[1], b.block_params(entry)[2]);
    let first = flow.entry();
    let order: Vec<(Node, usize)> = flow.nodes.clone();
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
    let rules = build.ir.function_rules(p);
    let mut l = Lower {
        build, sites, f: p, pc: 0, b, refs: Refs::new(), unit, ctx, base, rules, scratch: registers as u32, iterators, ranges, loops,
        typed: typed.iter().flat_map(|t| t.entries()).collect(), returns: vec![], known: BTreeMap::new(), spellings: BTreeMap::new(),
        blocks, pads: BTreeMap::new(), raised: BTreeMap::new(), exits: vec![], ended: None, overlay: None, flow, state: 0, out: 0, resumes: vec![],
        ends, returned: None, clean, preheaders: BTreeMap::new(), releasing: false, large: p.code.len() > LARGE,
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
        l.rules = l.build.ir.rules_at(p, pc);
        let place = p.code[pc].at;
        l.b.set_source(place.line, place.column);
        if l.op().map_err(|why| format!("line {}, at {pc}: {why}", place.line))? { falls = Some((out, pc + 1)); }
    }
    if let Some((from, to)) = falls {
        let to = l.reach(from, to)?;
        l.b.jump(to, &[]);
    }
    let quick = typed.map(|t| l.typed_body(t, &labels)).transpose()?;
    l.rules = l.build.ir.function_rules(p);
    if let (Some(block), Some(h)) = (l.ended, p.frame_handler) {
        (l.state, l.out) = (frame, frame);
        l.b.switch_to_block(block);
        l.known.clear();
        l.load(h.value as u32, &Const::Nil)?;
        let to = l.entry((frame, h.at))?;
        l.b.jump(to, &[]);
    }
    for ((state, at), (block, from)) in std::mem::take(&mut l.preheaders) {
        l.b.switch_to_block(block);
        l.known.clear();
        l.rules = l.build.ir.rules_at(p, at);
        let regs: Vec<u32> = l.clean.entering(from, at).map_or(vec![], |regs| regs.iter().map(|&r| r as u32).collect());
        l.release_entering((state, at), &regs)?;
        let to = l.entry((state, at))?;
        l.b.jump(to, &[]);
    }
    l.landing_pads()?;
    if let Some(block) = l.returned { l.clear_frame(block)?; }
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

    /// The type of a register before the current instruction, as the analysis proved it.
    fn proven(&self, r: u32) -> ir::Type {
        self.build.types.get(self.unit as usize).map_or(ir::Type::Any, |t| t.get(self.pc, r as usize))
    }
    /// Whether a register holds no reference here (see [`ir::live::Clean`]). While a loop's
    /// registers are released on the way in, only what holds in the whole function counts.
    fn never_held(&self, r: u32) -> bool {
        if self.releasing { self.clean.plain(r as usize) } else { self.clean.at(self.pc, r as usize) }
    }
    /// The tag a register has here, when the block or the analysis tells it.
    fn tag_of(&self, r: u32) -> Option<u32> {
        self.known.get(&r).copied().or_else(|| match self.proven(r) {
            ir::Type::Any => None,
            ir::Type::Bool => Some(abi::BOOL),
            ir::Type::Int32 => Some(abi::INT32),
            ir::Type::Int => Some(abi::INT),
            ir::Type::Float32 => Some(abi::FLOAT32),
            ir::Type::Num => Some(abi::NUM),
            ir::Type::Text => None,
            ir::Type::Object(_) => Some(abi::REF),
        })
    }
    fn tag(&mut self, r: u32) -> Value {
        match self.tag_of(r) {
            Some(t) => self.int(t),
            None => self.b.load(MemKind::I32, self.base, (r * abi::WORD_BYTES + abi::TAG_OFFSET) as i32),
        }
    }
    /// The test that a register holds no reference, or None when that is known.
    fn tested_plain(&mut self, r: u32) -> Option<Value> {
        if self.never_held(r) || self.tag_of(r).is_some_and(|t| t < abi::REF) { None } else { Some(self.plain(r)) }
    }
    /// Store a number or bool of a known tag over a register. A reference there is released first.
    fn store(&mut self, r: u32, tag: u32, kind: MemKind, bits: Value, plain: Option<Value>) -> Result<(), String> {
        let put = move |l: &mut Self| { let t = l.int(tag); l.put(r, t, kind, bits); };
        match plain {
            None => put(self),
            Some(_) => self.overwrite(r, put, |l| { l.call(Service::Clear, r, 0, 0, 0)?; put(l); Ok(()) })?,
        }
        self.known.insert(r, tag);
        Ok(())
    }
    /// `fast` where register `r` can be overwritten without a service, else `slow`. A reference
    /// whose object has other owners is released inline, as `Value`'s drop does: only the last
    /// owner and a sticky count need the service.
    fn overwrite(
        &mut self, r: u32, fast: impl FnOnce(&mut Self), slow: impl FnOnce(&mut Self) -> Result<(), String>,
    ) -> Result<(), String> {
        if self.never_held(r) || self.tag_of(r).is_some_and(|t| t < abi::REF) {
            fast(self);
            self.known.remove(&r);
            return Ok(());
        }
        if self.cold() {
            slow(self)?;
            self.known.clear();
            return Ok(());
        }
        // What the register holds now: the analysis tells what it holds once written.
        let tag = match self.known.get(&r) {
            Some(&t) => self.int(t),
            None => self.b.load(MemKind::I32, self.base, (r * abi::WORD_BYTES + abi::TAG_OFFSET) as i32),
        };
        let reference = self.int(abi::REF);
        let plain = self.b.icmp(IntCC::Ult, tag, reference);
        let (yes, check, shared) = (self.b.create_block(), self.b.create_block(), self.b.create_block());
        let (no, done) = (self.b.create_block(), self.b.create_block());
        self.b.brif(plain, yes, &[], check, &[]);
        self.b.switch_to_block(check);
        let handle = self.bits(MemKind::I64, r);
        let count = self.b.load(MemKind::I32, handle, abi::STRONG_OFFSET);
        let fine = direct::shared(&mut self.b, count);
        self.b.brif(fine, shared, &[], no, &[]);
        self.b.switch_to_block(shared);
        let one = self.b.iconst(Type::I32, 1);
        let less = self.b.binary(Bin::Isub, count, one);
        self.b.store(MemKind::I32, handle, less, abi::STRONG_OFFSET);
        self.b.jump(yes, &[]);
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
        self.put_tag(self.base, at as i32, tag);
        self.b.store(kind, self.base, bits, (at + abi::BITS_OFFSET) as i32);
    }
    /// Store the tag of a value without `aux`, at `offset` from `address`. Both halves are
    /// written, side by side, so that the backend stores them as one and a later load of the
    /// whole head (see [`Self::head`]) gets them from that store.
    fn put_tag(&mut self, address: Value, offset: i32, tag: Value) {
        let none = self.int(0);
        self.b.store(MemKind::I32, address, tag, offset + abi::TAG_OFFSET as i32);
        self.b.store(MemKind::I32, address, none, offset + abi::AUX_OFFSET as i32);
    }
    /// The tag and `aux` of a register as one I64, to move a whole word.
    fn head(&mut self, r: u32) -> Value {
        self.b.load(MemKind::I64, self.base, (r * abi::WORD_BYTES + abi::TAG_OFFSET) as i32)
    }
    fn put_word(&mut self, r: u32, head: Value, bits: Value) {
        let at = r * abi::WORD_BYTES;
        self.b.store(MemKind::I64, self.base, head, (at + abi::TAG_OFFSET) as i32);
        self.b.store(MemKind::I64, self.base, bits, (at + abi::BITS_OFFSET) as i32);
    }
    fn all(&mut self, tests: &[Value]) -> Value {
        emit::all(&mut self.b, tests)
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

    /// Tell the runtime which rules the next service runs under, in a program that has several sets.
    fn record_rules(&mut self) -> Result<(), String> {
        let Some(index) = self.build.rule_index(self.rules)? else { return Ok(()) };
        let stack = self.b.load(MemKind::I64, self.ctx, 0);
        let index = self.b.iconst(Type::I64, i64::from(index));
        self.b.store(MemKind::I64, stack, index, std::mem::offset_of!(abi::CallStack, rules) as i32);
        Ok(())
    }

    /// The rule set recorded before a call of compiled code that records its own, in a program
    /// that has several.
    fn save_rules(&mut self) -> Option<(Value, Value)> {
        if self.build.sets.len() < 2 { return None; }
        let stack = self.b.load(MemKind::I64, self.ctx, 0);
        Some((stack, self.b.load(MemKind::I64, stack, std::mem::offset_of!(abi::CallStack, rules) as i32)))
    }
    fn restore_rules(&mut self, saved: Option<(Value, Value)>) {
        let Some((stack, set)) = saved else { return };
        self.b.store(MemKind::I64, stack, set, std::mem::offset_of!(abi::CallStack, rules) as i32);
    }

    fn raw(&mut self, service: Service, a: u32, b: u32, c: u32, imm: u32) -> Result<Value, String> {
        self.record_rules()?;
        let f = self.build.service(&mut self.b, &mut self.refs, service)?;
        let args = [self.ctx, self.base, self.int(a), self.int(b), self.int(c), self.int(imm)];
        Ok(self.b.call_fn(f, &args)[0])
    }
    fn call(&mut self, service: Service, a: u32, b: u32, c: u32, imm: u32) -> Result<(), String> {
        let status = self.raw(service, a, b, c, imm)?;
        self.known.clear();
        self.after(service, status)
    }
    /// Continue after `service` returned `status`: on OK here, else at the handler or the exit,
    /// parking the body when a call suspended it.
    fn after(&mut self, service: Service, status: Value) -> Result<(), String> {
        let ok = self.is_status(status, aot_abi::OK);
        let next = self.b.create_block();
        let fail = self.failure();
        let calls = matches!(service, Service::Call | Service::CallSite | Service::CallList | Service::Construct);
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

    /// Whether the fixed arguments of a call follow its callee and nothing reads them after it,
    /// so that the call may hand them to the callee.
    fn args_end(&self, callee: ir::Reg, args: &Args) -> bool {
        !args.open && args.regs.iter().enumerate().all(|(i, &r)| r == callee + 1 + i && self.ends.ends(self.pc, r))
    }

    /// A call, through the numeric twin of the callee when the operands allow it. With `hands`
    /// a direct call moves the closure to the callee's frame and the arguments to its registers.
    fn call_function(&mut self, a: u32, b: u32, c: u32, imm: u32, hands: bool) -> Result<(), String> {
        let Some(site) = self.sites.get(&(self.unit, self.pc)).filter(|_| !self.cold()) else { return self.plain_call(a, b, c, imm, hands) };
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
        let saved = self.save_rules();
        let out = self.b.call_fn(f, &args);
        self.restore_rules(saved);
        self.b.brif(out[0], failed, &[], deliver, &[]);
        self.b.switch_to_block(deliver);
        if site.want == 2 {
            if !self.never_held(a) { self.call(Service::Clear, a, 0, 0, 0)?; }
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
        self.plain_call(a, b, c, imm, hands)?;
        self.b.jump(done, &[]);
        self.b.switch_to_block(done);
        self.known.clear();
        Ok(())
    }

    /// A call through the service, by a call site that keeps its callee when the arguments are
    /// fixed and one result is wanted or none.
    fn plain_call(&mut self, a: u32, b: u32, c: u32, imm: u32, hands: bool) -> Result<(), String> {
        if imm != 0 || b == 0 || !matches!(c & (abi::RECEIVER - 1), 1 | 2) { return self.call(Service::Call, a, b, c, imm); }
        self.build.calls += 1;
        let site = self.build.calls;
        if b - 1 > direct::ARGS { return self.call(Service::CallSite, a, b, c, site); }
        // The helper enters the closure the site learned, see `direct`.
        self.record_rules()?;
        let f = direct::helper(self.build, &mut self.b, &mut self.refs, b - 1, hands, c & abi::RECEIVER != 0)?;
        let args = [self.ctx, self.base, self.int(a), self.int(c), self.int(site)];
        let status = self.b.call_fn(f, &args)[0];
        self.known.clear();
        self.after(Service::CallSite, status)
    }

    /// `R(a)` constructed with the `b - 1` arguments from `a + 1`, through the helper that enters
    /// the initializer itself when there are few enough of them.
    fn construct(&mut self, a: u32, b: u32) -> Result<(), String> {
        if b - 1 > direct::ARGS { return self.call(Service::Construct, a, b, 0, 0); }
        self.record_rules()?;
        let f = direct::construction(self.build, &mut self.b, &mut self.refs, b - 1)?;
        let args = [self.ctx, self.base, self.int(a), self.int(self.scratch + abi::SITE), self.int(0)];
        let status = self.b.call_fn(f, &args)[0];
        self.known.clear();
        self.after(Service::Construct, status)
    }

    /// Emit `fast` when `guard` holds and the service otherwise.
    fn fast(
        &mut self, guard: Value, fast: impl FnOnce(&mut Self), slow: impl FnOnce(&mut Self) -> Result<(), String>,
    ) -> Result<(), String> {
        if self.cold() {
            slow(self)?;
            self.known.clear();
            return Ok(());
        }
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
            Const::Text(_) | Const::Symbol(_) => return self.load_counted(dst, k),
            Const::Big { .. } | Const::Bytes(_) | Const::List(_) | Const::Tuple(_)
            | Const::Set(_) | Const::FrozenSet(_) | Const::Map(_) => return self.call(Service::Load, dst, 0, 0, k),
        };
        if self.cold() && !self.never_held(dst) && !self.tag_of(dst).is_some_and(|t| t < abi::REF) {
            self.call(Service::Load, dst, 0, 0, k)?;
            self.known.insert(dst, tag);
            return Ok(());
        }
        let guard = self.plain(dst);
        self.fast(guard, |l| {
            let (tag, bits) = (l.int(tag), l.b.iconst(Type::I64, bits));
            l.put(dst, tag, MemKind::I64, bits);
        }, |l| l.call(Service::Load, dst, 0, 0, k))?;
        self.known.insert(dst, tag);
        Ok(())
    }

    /// Copy the module's constant `k`, an immutable counted value, into `dst`.
    fn load_counted(&mut self, dst: u32, k: u32) -> Result<(), String> {
        self.overwrite(dst, |l| {
            let stack = l.b.load(MemKind::I64, l.ctx, 0);
            let constants = l.b.load(MemKind::I64, stack, std::mem::offset_of!(abi::CallStack, constants) as i32);
            let at = (k * abi::WORD_BYTES) as i32;
            let tag = l.b.load(MemKind::I32, constants, at + abi::TAG_OFFSET as i32);
            let head = l.b.load(MemKind::I64, constants, at + abi::TAG_OFFSET as i32);
            let bits = l.b.load(MemKind::I64, constants, at + abi::BITS_OFFSET as i32);
            l.retain(tag, bits);
            l.put_word(dst, head, bits);
        }, |l| l.call(Service::Load, dst, 0, 0, k))
    }

    fn copy(&mut self, dst: u32, src: u32) -> Result<(), String> {
        if dst == src { return Ok(()); }
        self.overwrite(dst, |l| {
            let (tag, head, bits) = (l.tag(src), l.head(src), l.bits(MemKind::I64, src));
            l.retain(tag, bits);
            l.put_word(dst, head, bits);
        }, |l| l.call(Service::Copy, dst, src, 0, 0))
    }

    /// Move the value of `src`, which nothing reads again, into `dst`, and leave `src` NIL.
    fn hand(&mut self, dst: u32, src: u32) -> Result<(), String> {
        if dst == src { return Ok(()); }
        let take = |l: &mut Self| {
            let (head, bits) = (l.head(src), l.bits(MemKind::I64, src));
            l.put_word(dst, head, bits);
            let zero = l.b.iconst(Type::I64, 0);
            l.put_word(src, zero, zero);
        };
        self.overwrite(dst, take, |l| {
            l.call(Service::Clear, dst, 0, 0, 0)?;
            take(l);
            Ok(())
        })?;
        self.known.insert(src, abi::NIL);
        Ok(())
    }

    /// Count one more owner of the value of `tag` and `bits` when it is a reference, as
    /// `Value::clone` does: a count at its sticky maximum stays.
    fn retain(&mut self, tag: Value, bits: Value) { direct::retain(&mut self.b, tag, bits) }

    fn arith(&mut self, op: Arith, a: u32, x: u32, rhs: &Operand, in_place: bool) -> Result<(), String> {
        let (k, y) = match rhs { Operand::Const(k) => (Some(k), 0), Operand::Reg(r) => (None, *r as u32) };
        let (c, imm) = match k {
            Some(k) => (self.build.pool.add(k), op as u32 | abi::CONSTANT),
            None => (y, op as u32),
        };
        let imm = if in_place { imm | abi::IN_PLACE } else { imm };
        let slow = move |l: &mut Self| l.call(Service::Arith, a, x, c, imm);
        if self.arith_known(op, a, x, rhs, slow)? { return Ok(()); }
        if self.cold() { return slow(self); }
        // A program on 32-bit integers rarely gets here with a double.
        if self.build.ir.usual == Number::Int32 { return slow(self); }
        let Some(number) = op.number() else { return slow(self) };
        let floats = self.float_arith_known(number) && matches!(k, None | Some(Const::Num(_)));
        let ints = self.int_arith_known(number) && matches!(k, None | Some(Const::Int(_)));
        let mixes = self.float_arith_known(number) && matches!(k, None | Some(Const::Num(_) | Const::Int(_)));
        if !floats && !ints && !mixes { return slow(self); }
        // Two numbers of one kind run inline, and an integer with a double as two doubles, as the
        // runtime takes them; anything else runs in the service.
        let (no, done) = (self.b.create_block(), self.b.create_block());
        let plain = self.plain(a);
        if floats {
            let mut tests = vec![self.has_tag(x, abi::NUM), plain];
            if k.is_none() { tests.push(self.has_tag(y, abi::NUM)); }
            let guard = self.all(&tests);
            let (yes, next) = (self.b.create_block(), if ints || mixes { self.b.create_block() } else { no });
            self.b.brif(guard, yes, &[], next, &[]);
            self.b.switch_to_block(yes);
            let lhs = self.bits(MemKind::F64, x);
            let rhs = match k { Some(Const::Num(n)) => self.b.f64const(*n), _ => self.bits(MemKind::F64, y) };
            let (tag, v) = (self.int(abi::NUM), self.float_arith(number, lhs, rhs));
            self.put(a, tag, MemKind::F64, v);
            self.b.jump(done, &[]);
            self.b.switch_to_block(next);
        }
        if mixes {
            let (x_int, x_num) = (self.has_tag(x, abi::INT), self.has_tag(x, abi::NUM));
            let test = match k {
                Some(Const::Num(_)) => x_int,
                Some(Const::Int(_)) => x_num,
                _ => {
                    let (y_int, y_num) = (self.has_tag(y, abi::INT), self.has_tag(y, abi::NUM));
                    let (first, second) = (self.b.binary(Bin::Band, x_int, y_num), self.b.binary(Bin::Band, x_num, y_int));
                    self.b.binary(Bin::Bor, first, second)
                }
            };
            let guard = self.all(&[test, plain]);
            let (yes, next) = (self.b.create_block(), if ints { self.b.create_block() } else { no });
            self.b.brif(guard, yes, &[], next, &[]);
            self.b.switch_to_block(yes);
            let lhs = self.double_of(x, x_int);
            let rhs = match k {
                Some(Const::Num(n)) => self.b.f64const(*n),
                Some(Const::Int(n)) => self.b.f64const(*n as f64),
                _ => {
                    let y_int = self.has_tag(y, abi::INT);
                    self.double_of(y, y_int)
                }
            };
            let (tag, v) = (self.int(abi::NUM), self.float_arith(number, lhs, rhs));
            self.put(a, tag, MemKind::F64, v);
            self.b.jump(done, &[]);
            self.b.switch_to_block(next);
        }
        if ints {
            let mut tests = vec![self.has_tag(x, abi::INT), plain];
            if k.is_none() { tests.push(self.has_tag(y, abi::INT)); }
            let guard = self.all(&tests);
            let yes = self.b.create_block();
            self.b.brif(guard, yes, &[], no, &[]);
            self.b.switch_to_block(yes);
            let lhs = self.bits(MemKind::I64, x);
            let rhs = match k { Some(Const::Int(n)) => self.b.iconst(Type::I64, *n), _ => self.bits(MemKind::I64, y) };
            let (tag, kind, v) = self.int_arith(number, lhs, rhs, no);
            let tag = self.int(tag);
            self.put(a, tag, kind, v);
            self.b.jump(done, &[]);
        }
        self.b.switch_to_block(no);
        slow(self)?;
        self.b.jump(done, &[]);
        self.b.switch_to_block(done);
        self.known.clear();
        Ok(())
    }

    /// The number in register `r` as a double: an integer, where `int` holds, converted, else the
    /// double it holds.
    fn double_of(&mut self, r: u32, int: Value) -> Value {
        let (whole, double) = (self.bits(MemKind::I64, r), self.bits(MemKind::F64, r));
        let converted = self.b.convert(ConvOp::FromSint, Type::F64, whole);
        self.b.select(int, converted, double)
    }

    /// Whether [`Self::float_arith`] computes `op` on two doubles as the runtime does. A division
    /// that raises for a zero divisor needs the service, and so does a remainder of a rule other
    /// than the floored one over doubles alone.
    fn float_arith_known(&self, op: ArithOp) -> bool {
        if matches!(op, ArithOp::Div | ArithOp::IDiv | ArithOp::Mod) && self.rules.has(Rules::ZERO_DIVISION_THROWS) { return false; }
        emit::float_op(op).is_some() || op == ArithOp::IDiv
            || op == ArithOp::Mod && self.rules.has(Rules::FLOOR_MOD) && self.rules.has(Rules::DOUBLE_NUMBERS)
    }

    /// `op` on two doubles as the runtime's float arithmetic computes it. Only for an operator
    /// [`Self::float_arith_known`] accepts.
    fn float_arith(&mut self, op: ArithOp, x: Value, y: Value) -> Value {
        if let Some(float) = emit::float_op(op) { return self.b.binary(float, x, y); }
        if op == ArithOp::Mod { return emit::float_floor_mod(&mut self.b, x, y); }
        let q = self.b.binary(Bin::Fdiv, x, y);
        self.b.unary(if self.rules.has(Rules::FLOOR_MOD) { UnaryOp::Floor } else { UnaryOp::Trunc }, q)
    }

    /// Whether [`Self::int_arith`] computes `op` on two integers.
    fn int_arith_known(&self, op: ArithOp) -> bool {
        matches!(op, ArithOp::Add | ArithOp::Sub | ArithOp::Mul | ArithOp::Div | ArithOp::IDiv | ArithOp::Mod)
    }

    /// `op` on two 64-bit integers as the runtime's integer arithmetic computes it: the tag, kind
    /// and value of the result. An overflow and a divisor of 0 or -1 go to `slow`, where the
    /// service applies the rules. Only for an operator [`Self::int_arith_known`] accepts.
    fn int_arith(&mut self, op: ArithOp, x: Value, y: Value, slow: Block) -> (u32, MemKind, Value) {
        let leave = |l: &mut Self, out: Value| {
            let next = l.b.create_block();
            l.b.brif(out, slow, &[], next, &[]);
            l.b.switch_to_block(next);
        };
        if let Some(checked) = emit::checked_op(op) {
            let (v, overflow) = emit::checked(&mut self.b, checked, x, y);
            leave(self, overflow);
            return (abi::INT, MemKind::I64, v);
        }
        if op == ArithOp::Div && self.rules.has(Rules::TRUE_DIVISION) {
            let zero = self.b.iconst(Type::I64, 0);
            let none = self.b.icmp(IntCC::Eq, y, zero);
            leave(self, none);
            let (p, q) = (self.b.convert(ConvOp::FromSint, Type::F64, x), self.b.convert(ConvOp::FromSint, Type::F64, y));
            return (abi::NUM, MemKind::F64, self.b.binary(Bin::Fdiv, p, q));
        }
        let special = emit::divisor_is_special(&mut self.b, y);
        leave(self, special);
        let round = if op != ArithOp::Div && self.rules.has(Rules::FLOOR_MOD) { emit::Round::Floor } else { emit::Round::Trunc };
        (abi::INT, MemKind::I64, emit::int_divide(&mut self.b, x, y, op != ArithOp::Mod, round))
    }

    /// Arithmetic on two operands of one known number type, without any test of their tags. False
    /// when the operator needs the service.
    fn arith_known(
        &mut self, op: Arith, a: u32, x: u32, rhs: &Operand, slow: impl FnOnce(&mut Self) -> Result<(), String>,
    ) -> Result<bool, String> {
        let Some(number) = op.number() else { return Ok(false) };
        let other = match rhs {
            Operand::Reg(y) => self.tag_of(*y as u32),
            Operand::Const(Const::Num(_)) => Some(abi::NUM),
            Operand::Const(Const::Int(_)) => Some(abi::INT),
            Operand::Const(Const::Int32(_)) => Some(abi::INT32),
            Operand::Const(_) => None,
        };
        let tag = match self.tag_of(x) {
            Some(t) if Some(t) == other => t,
            _ => return Ok(false),
        };
        let operand = |l: &mut Self, kind: MemKind| match rhs {
            Operand::Reg(y) => l.bits(kind, *y as u32),
            Operand::Const(Const::Num(n)) => l.b.f64const(*n),
            Operand::Const(Const::Int(n)) => l.b.iconst(Type::I64, *n),
            Operand::Const(Const::Int32(n)) => l.b.iconst(Type::I64, i64::from(*n)),
            Operand::Const(_) => l.b.iconst(Type::I64, 0),
        };
        let plain = self.tested_plain(a);
        match tag {
            abi::NUM => {
                if !self.float_arith_known(number) { return Ok(false); }
                let (left, right) = (self.bits(MemKind::F64, x), operand(self, MemKind::F64));
                let v = self.float_arith(number, left, right);
                self.store(a, abi::NUM, MemKind::F64, v, plain)?;
            }
            abi::INT | abi::INT32 => {
                // An overflow recomputes in the service, which applies the rules.
                let wrapping = emit::wrapping_op(number);
                if if tag == abi::INT { !self.int_arith_known(number) } else { wrapping.is_none() } { return Ok(false); }
                let (left, right) = (self.bits(MemKind::I64, x), operand(self, MemKind::I64));
                let (no, done) = (self.b.create_block(), self.b.create_block());
                if let (abi::INT32, Some(wrapping)) = (tag, wrapping) {
                    let v = self.b.binary(wrapping, left, right);
                    let narrow = self.b.convert(ConvOp::Wrap, Type::I32, v);
                    let back = self.b.convert(ConvOp::Sext, Type::I64, narrow);
                    let fits = self.b.icmp(IntCC::Eq, back, v);
                    let store = self.b.create_block();
                    self.b.brif(fits, store, &[], no, &[]);
                    self.b.switch_to_block(store);
                    self.store(a, tag, MemKind::I64, v, plain)?;
                } else {
                    let (tag, kind, v) = self.int_arith(number, left, right, no);
                    self.store(a, tag, kind, v, plain)?;
                }
                self.b.jump(done, &[]);
                self.b.switch_to_block(no);
                slow(self)?;
                self.b.jump(done, &[]);
                self.b.switch_to_block(done);
                self.known.clear();
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// The I32 truth value of a comparison of two registers of one known type.
    fn compare_known(&mut self, op: Compare, x: u32, y: u32) -> Option<Value> {
        let number = op.number()?;
        let (tx, ty) = (self.tag_of(x)?, self.tag_of(y)?);
        let kind = match tx {
            abi::NUM => MemKind::F64,
            abi::INT | abi::INT32 => MemKind::I64,
            abi::BOOL if matches!(op, Compare::Eq | Compare::Ne | Compare::Strict) => MemKind::I64,
            _ => return None,
        };
        if tx != ty { return None; }
        let (a, b) = (self.bits(kind, x), self.bits(kind, y));
        Some(emit::compare(&mut self.b, number, a, b))
    }

    /// An I32 truth value of a comparison.
    fn compare(&mut self, op: Compare, x: u32, y: u32) -> Result<Value, String> {
        let s = self.scratch;
        let Some(number) = op.number() else {
            self.call(Service::Compare, s, x, y, op as u32)?;
            return Ok(self.flag(s));
        };
        if let Some(v) = self.compare_known(op, x, y) { return Ok(v); }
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
        let v = emit::compare(&mut self.b, number, a, b);
        self.b.jump(out, &[v]);
        self.b.switch_to_block(mixed);
        let guard = both(self, abi::INT);
        self.b.brif(guard, ints, &[], slow, &[]);
        self.b.switch_to_block(ints);
        let (a, b) = (self.bits(MemKind::I64, x), self.bits(MemKind::I64, y));
        let v = emit::compare(&mut self.b, number, a, b);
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

    /// A comparison whose value goes to `dst`: two integers or two doubles compare inline, and
    /// the service decides the rest, whose hooks may give any value.
    fn compare_into(&mut self, dst: u32, op: Compare, x: u32, y: u32) -> Result<(), String> {
        if let Some(v) = self.compare_known(op, x, y) { return self.store_flag(dst, v); }
        let Some(number) = op.number().filter(|_| !self.cold()) else { return self.call(Service::Compare, dst, x, y, op as u32) };
        let (nums, mixed, ints) = (self.b.create_block(), self.b.create_block(), self.b.create_block());
        let (slow, done) = (self.b.create_block(), self.b.create_block());
        let both = |l: &mut Self, tag| {
            let tests = [l.has_tag(x, tag), l.has_tag(y, tag)];
            l.all(&tests)
        };
        // Each path starts from what holds before the comparison.
        let entry = self.known.clone();
        let guard = both(self, abi::NUM);
        self.b.brif(guard, nums, &[], mixed, &[]);
        for (block, tag, kind) in [(nums, abi::NUM, MemKind::F64), (ints, abi::INT, MemKind::I64)] {
            if tag == abi::INT {
                self.b.switch_to_block(mixed);
                self.known = entry.clone();
                let guard = both(self, abi::INT);
                self.b.brif(guard, ints, &[], slow, &[]);
            }
            self.b.switch_to_block(block);
            self.known = entry.clone();
            let (a, b) = (self.bits(kind, x), self.bits(kind, y));
            let v = emit::compare(&mut self.b, number, a, b);
            self.store_flag(dst, v)?;
            self.b.jump(done, &[]);
        }
        self.b.switch_to_block(slow);
        self.known = entry;
        self.call(Service::Compare, dst, x, y, op as u32)?;
        self.b.jump(done, &[]);
        self.b.switch_to_block(done);
        self.known.clear();
        Ok(())
    }

    /// Store the I32 truth value of a test as a bool.
    fn store_flag(&mut self, dst: u32, flag: Value) -> Result<(), String> {
        let bits = self.b.convert(ConvOp::Uext, Type::I64, flag);
        let plain = self.tested_plain(dst);
        self.store(dst, abi::BOOL, MemKind::I64, bits, plain)
    }

    /// Convert a register of a known type without a service. False when the service decides.
    fn convert_known(&mut self, dst: u32, src: u32, to: u32) -> Result<bool, String> {
        let Some(from) = self.tag_of(src) else { return Ok(false) };
        let text = self.proven(src) == ir::Type::Text;
        match (from, to) {
            (abi::NUM | abi::INT | abi::INT32 | abi::FLOAT32 | abi::BOOL, _) if from == to => self.copy(dst, src)?,
            (abi::TEXT, abi::REF) if text => self.copy(dst, src)?,
            (abi::INT | abi::INT32, abi::NUM) => {
                let bits = self.bits(MemKind::I64, src);
                let v = self.b.convert(ConvOp::FromSint, Type::F64, bits);
                let plain = self.tested_plain(dst);
                self.store(dst, abi::NUM, MemKind::F64, v, plain)?;
            }
            (abi::INT32, abi::INT) => {
                let bits = self.bits(MemKind::I64, src);
                let plain = self.tested_plain(dst);
                self.store(dst, abi::INT, MemKind::I64, bits, plain)?;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// The module constant that lists the names of a layout in slot order.
    fn layout_names(&mut self, layout: ir::LayoutId) -> u32 {
        let names = self.build.ir.layout_fields(layout).into_iter().map(|(name, _)| Const::text(name)).collect();
        self.build.pool.add(&Const::List(names))
    }

    /// `Typed`: check the tag of a register, or the type of a class, unless the analysis proved it.
    fn typed_value(&mut self, reg: u32, ty: ir::Type, proven: bool) -> Result<(), String> {
        if proven || self.proven(reg) == ty { return Ok(()); }
        let tag = match ty {
            ir::Type::Any => return Ok(()),
            ir::Type::Text => return self.call(Service::Check, reg, abi::CHECK_TEXT, 0, 0),
            ir::Type::Object(layout) => {
                let names = self.layout_names(layout);
                return self.call(Service::Check, reg, abi::CHECK_OBJECT, 0, names);
            }
            ir::Type::Bool => abi::BOOL,
            ir::Type::Int32 => abi::INT32,
            ir::Type::Int => abi::INT,
            ir::Type::Float32 => abi::FLOAT32,
            ir::Type::Num => abi::NUM,
        };
        let ok = self.has_tag(reg, tag);
        let (next, fail) = (self.b.create_block(), self.b.create_block());
        self.b.brif(ok, next, &[], fail, &[]);
        self.b.switch_to_block(fail);
        self.b.mark_cold();
        self.leave(Service::Fail, 0, abi::TYPE)?;
        self.b.switch_to_block(next);
        self.known.insert(reg, tag);
        Ok(())
    }

    /// The slot and type of a field of a class with a layout, when the register holds an instance of it.
    fn slot_of(&self, on: u32, name: &Const) -> Option<(usize, ir::Type)> {
        let (ir::Type::Object(layout), Const::Text(name)) = (self.proven(on), name) else { return None };
        self.build.ir.field_slot(layout, name)
    }

    /// The address of the word of a slot, when the object has it. Otherwise control goes to `slow`.
    fn slot_word(&mut self, on: u32, slot: usize, writes: bool, slow: Block) -> Value {
        let view = self.view(on, slow);
        self.even(view, true, slow);
        let field = if writes { std::mem::offset_of!(abi::Direct, stores) } else { std::mem::offset_of!(abi::Direct, fields) };
        let count = self.b.load(MemKind::I64U16, view, field as i32);
        let wanted = self.b.iconst(Type::I64, slot as i64);
        let inside = self.b.icmp(IntCC::Ugt, count, wanted);
        self.check(inside, slow);
        let data = self.b.load(MemKind::I64, view, std::mem::offset_of!(abi::Direct, data) as i32);
        let offset = self.b.iconst(Type::I64, i64::from(slot as u32 * abi::WORD_BYTES));
        self.b.binary(Bin::Iadd, data, offset)
    }

    /// Copy the word at `at` into `dst` when it is a bool or number, of tag `declared` when given,
    /// and `dst` holds no reference. Otherwise control goes to `slow`.
    fn load_scalar(&mut self, dst: u32, at: Value, declared: Option<u32>, slow: Block) {
        let there = self.b.load(MemKind::I32, at, abi::TAG_OFFSET as i32);
        let fits = match declared {
            Some(tag) => {
                let tag = self.int(tag);
                self.b.icmp(IntCC::Eq, there, tag)
            }
            None => self.scalar(there),
        };
        self.check(fits, slow);
        if let Some(plain) = self.tested_plain(dst) { self.check(plain, slow); }
        let bits = self.b.load(MemKind::I64, at, abi::BITS_OFFSET as i32);
        self.put(dst, there, MemKind::I64, bits);
    }

    /// Store a bool or number in `src` over the word at `at` when that holds no reference.
    /// Otherwise control goes to `slow`.
    fn store_scalar(&mut self, at: Value, src: u32, slow: Block) {
        let old = self.b.load(MemKind::I32, at, abi::TAG_OFFSET as i32);
        let plain = {
            let reference = self.int(abi::REF);
            self.b.icmp(IntCC::Ult, old, reference)
        };
        self.check(plain, slow);
        let tag = self.tag(src);
        let scalar = self.scalar(tag);
        self.check(scalar, slow);
        let bits = self.bits(MemKind::I64, src);
        self.put_tag(at, 0, tag);
        self.b.store(MemKind::I64, at, bits, abi::BITS_OFFSET as i32);
    }

    /// Two words of module storage for the cache of a field site: the shape a table had the field
    /// in last, and its slot there.
    fn site_cache(&mut self) -> Result<[Value; 2], String> {
        let n = self.build.caches;
        self.build.caches += 1;
        let ids = [CACHE + 2 * n, CACHE + 2 * n + 1];
        for (i, &id) in ids.iter().enumerate() { self.build.module.numeric_binding(CACHES, 2 * n + i as u32, id, 0.0)?; }
        Ok(ids.map(|id| self.b.symbol_addr(id)))
    }

    /// The address of the word of the slot the cache of a site names, when the table in `on`
    /// has the shape it names. Otherwise control goes to `slow`.
    fn cached_slot(&mut self, on: u32, cache: [Value; 2], writes: bool, slow: Block) -> Value {
        let view = self.view(on, slow);
        self.even(view, true, slow);
        let shape = self.b.load(MemKind::I64, view, std::mem::offset_of!(abi::Direct, shape) as i32);
        let cached = self.b.load(MemKind::I64, cache[0], 0);
        let zero = self.b.iconst(Type::I64, 0);
        let (same, some) = (self.b.icmp(IntCC::Eq, shape, cached), self.b.icmp(IntCC::Ne, shape, zero));
        let hit = self.all(&[same, some]);
        self.check(hit, slow);
        let field = if writes { std::mem::offset_of!(abi::Direct, writes) } else { std::mem::offset_of!(abi::Direct, slots) };
        let slots = self.b.load(MemKind::I64, view, field as i32);
        let open = self.b.icmp(IntCC::Ne, slots, zero);
        self.check(open, slow);
        let slot = self.b.load(MemKind::I64, cache[1], 0);
        let stride = self.b.iconst(Type::I64, i64::from(abi::WORD_BYTES));
        let offset = self.b.binary(Bin::Imul, slot, stride);
        self.b.binary(Bin::Iadd, slots, offset)
    }

    /// Keep what the service of a field site told in the scratch register `SITE` in the cache.
    fn fill_cache(&mut self, cache: [Value; 2]) {
        let at = ((self.scratch + abi::SITE) * abi::WORD_BYTES) as i32;
        let shape = self.b.load(MemKind::I64, self.base, at + abi::BITS_OFFSET as i32);
        let slot = self.b.load(MemKind::I64U32, self.base, at + abi::AUX_OFFSET as i32);
        self.b.store(MemKind::I64, cache[0], shape, 0);
        self.b.store(MemKind::I64, cache[1], slot, 0);
    }

    /// `on.name` through the cache of the site: a bool or number in the slot the cache names is
    /// copied, and the service finds anything else and fills the cache.
    fn get_cached(&mut self, dst: u32, on: u32, called: bool, name: u32) -> Result<(), String> {
        if self.cold() { return self.call(Service::GetField, dst, on, u32::from(called), name); }
        let cache = self.site_cache()?;
        let slow = self.b.create_block();
        let at = self.cached_slot(on, cache, false, slow);
        self.load_scalar(dst, at, None, slow);
        let site = (self.scratch + abi::SITE) << 1;
        let ask = move |l: &mut Self| {
            l.call(Service::GetField, dst, on, u32::from(called) | site, name)?;
            l.fill_cache(cache);
            Ok(())
        };
        if self.in_loop() { self.or(slow, |l| l.cached_length(dst, on, cache, ask)) } else { self.or(slow, ask) }
    }

    /// The length of the container in `on` into `dst`, when the cache of the site found the length
    /// of containers of its shape ([`abi::LENGTH_SLOT`]); `ask` otherwise.
    fn cached_length(&mut self, dst: u32, on: u32, cache: [Value; 2], ask: impl FnOnce(&mut Self) -> Result<(), String>) -> Result<(), String> {
        let slow = self.b.create_block();
        let view = self.view(on, slow);
        self.even(view, true, slow);
        let shape = self.b.load(MemKind::I64, view, std::mem::offset_of!(abi::Direct, shape) as i32);
        let (cached, slot) = (self.b.load(MemKind::I64, cache[0], 0), self.b.load(MemKind::I64, cache[1], 0));
        let length = self.b.iconst(Type::I64, i64::from(abi::LENGTH_SLOT));
        let tests = [self.b.icmp(IntCC::Eq, shape, cached), self.b.icmp(IntCC::Eq, slot, length)];
        let hit = self.all(&tests);
        self.check(hit, slow);
        self.count_into(dst, view, slow);
        self.or(slow, ask)
    }

    /// The method `on.name` and its receiver into `dst` and `dst + 1` through the [`abi::Method`]
    /// record of site `site`: a receiver whose view has the shape and prototype the record names,
    /// while no table its lookup read changed, finds the function there. The service finds the
    /// rest and keeps the record.
    /// Without `receives` only the function goes to `dst`, for a read that is only called, through
    /// [`Service::GetCalled`].
    fn method_cached(&mut self, dst: u32, on: u32, site: u32, name: u32, receives: bool) -> Result<(), String> {
        use std::mem::offset_of;
        let service = if receives { Service::Method } else { Service::GetCalled };
        if self.cold() { return self.call(service, dst, on, site, name); }
        let slow = self.b.create_block();
        let view = self.view(on, slow);
        self.even(view, true, slow);
        let record = self.method_record(view, site, offset_of!(abi::Method, passes), slow);
        let field = |f: usize| f as i32;
        // Own the function before the receiver's store can release anything.
        let at = field(offset_of!(abi::Method, function));
        let tag = self.b.load(MemKind::I32, record, at + abi::TAG_OFFSET as i32);
        let head = self.b.load(MemKind::I64, record, at + abi::TAG_OFFSET as i32);
        let bits = self.b.load(MemKind::I64, record, at + abi::BITS_OFFSET as i32);
        self.retain(tag, bits);
        if receives { self.copy(dst + 1, on)?; }
        self.overwrite(dst, |l| l.put_word(dst, head, bits), |l| {
            l.call(Service::Clear, dst, 0, 0, 0)?;
            l.put_word(dst, head, bits);
            Ok(())
        })?;
        self.or(slow, |l| l.call(service, dst, on, site, name))
    }

    /// The [`abi::Method`] record of site `site` when it holds for the table whose view is `view`:
    /// the view has the shape and prototype the record names, no table the lookup read changed
    /// since, and the I32 at `kind` in the record is not zero. Otherwise control goes to `slow`.
    fn method_record(&mut self, view: Value, site: u32, kind: usize, slow: Block) -> Value {
        use std::mem::{offset_of, size_of};
        let stack = self.b.load(MemKind::I64, self.ctx, 0);
        let count = self.b.load(MemKind::I64, stack, offset_of!(abi::CallStack, method_count) as i32);
        let index = self.b.iconst(Type::I64, i64::from(site - 1));
        let kept = self.b.icmp(IntCC::Ult, index, count);
        self.check(kept, slow);
        let first = self.b.load(MemKind::I64, stack, offset_of!(abi::CallStack, methods) as i32);
        let offset = self.b.iconst(Type::I64, i64::from(site - 1) * size_of::<abi::Method>() as i64);
        let record = self.b.binary(Bin::Iadd, first, offset);
        let field = |f: usize| f as i32;
        let (shape, proto) = (
            self.b.load(MemKind::I64, view, field(offset_of!(abi::Direct, shape))),
            self.b.load(MemKind::I64, view, field(offset_of!(abi::Direct, proto))),
        );
        let (kept_shape, kept_proto) = (
            self.b.load(MemKind::I64, record, field(offset_of!(abi::Method, shape))),
            self.b.load(MemKind::I64, record, field(offset_of!(abi::Method, proto))),
        );
        let counter = self.b.load(MemKind::I64, stack, offset_of!(abi::CallStack, changes) as i32);
        let now = self.b.load(MemKind::I32, counter, 0);
        let then = self.b.load(MemKind::I32, record, field(offset_of!(abi::Method, changes)));
        let marked = self.b.load(MemKind::I32, record, field(kind));
        let (zero, none) = (self.b.iconst(Type::I64, 0), self.int(0));
        let tests = [
            self.b.icmp(IntCC::Eq, shape, kept_shape),
            self.b.icmp(IntCC::Eq, proto, kept_proto),
            self.b.icmp(IntCC::Ne, proto, zero),
            self.b.icmp(IntCC::Eq, now, then),
            self.b.icmp(IntCC::Ne, marked, none),
        ];
        let hit = self.all(&tests);
        self.check(hit, slow);
        record
    }

    /// `on.name` where fields go through roles, through the [`abi::Method`] record of site `site`:
    /// a receiver whose view has the shape and prototype the record names, while no class the
    /// read went through changed, holds the field in the slot the record names. The service reads
    /// anything else and keeps the record.
    fn field_kept(&mut self, dst: u32, on: u32, site: u32, name: u32) -> Result<(), String> {
        use std::mem::offset_of;
        if self.cold() { return self.call(Service::GetKept, dst, on, site, name); }
        let slow = self.b.create_block();
        let view = self.view(on, slow);
        self.even(view, true, slow);
        let record = self.method_record(view, site, offset_of!(abi::Method, slot), slow);
        let slot = self.b.load(MemKind::I64U32, record, offset_of!(abi::Method, slot) as i32);
        let slots = self.b.load(MemKind::I64, view, offset_of!(abi::Direct, slots) as i32);
        let (one, stride) = (self.b.iconst(Type::I64, 1), self.b.iconst(Type::I64, i64::from(abi::WORD_BYTES)));
        let index = self.b.binary(Bin::Isub, slot, one);
        let offset = self.b.binary(Bin::Imul, index, stride);
        let at = self.b.binary(Bin::Iadd, slots, offset);
        let tag = self.b.load(MemKind::I32, at, abi::TAG_OFFSET as i32);
        let hole = self.int(abi::HOLE);
        let held = self.b.icmp(IntCC::Ne, tag, hole);
        self.check(held, slow);
        let head = self.b.load(MemKind::I64, at, abi::TAG_OFFSET as i32);
        let bits = self.b.load(MemKind::I64, at, abi::BITS_OFFSET as i32);
        self.retain(tag, bits);
        self.overwrite(dst, |l| l.put_word(dst, head, bits), |l| {
            l.call(Service::Clear, dst, 0, 0, 0)?;
            l.put_word(dst, head, bits);
            Ok(())
        })?;
        self.or(slow, |l| l.call(Service::GetKept, dst, on, site, name))
    }

    /// The [`abi::Global`] record of the global the constant `name` names, when the globals did not
    /// change since the service kept it. Otherwise control goes to `slow`.
    fn global_record(&mut self, name: u32, slow: Block) -> Value {
        use std::mem::{offset_of, size_of};
        let stack = self.b.load(MemKind::I64, self.ctx, 0);
        let count = self.b.load(MemKind::I64, stack, offset_of!(abi::CallStack, global_count) as i32);
        let index = self.b.iconst(Type::I64, i64::from(name));
        let kept = self.b.icmp(IntCC::Ult, index, count);
        self.check(kept, slow);
        let first = self.b.load(MemKind::I64, stack, offset_of!(abi::CallStack, globals) as i32);
        let offset = self.b.iconst(Type::I64, i64::from(name) * size_of::<abi::Global>() as i64);
        let record = self.b.binary(Bin::Iadd, first, offset);
        let counter = self.b.load(MemKind::I64, stack, offset_of!(abi::CallStack, writes) as i32);
        let now = self.b.load(MemKind::I32, counter, 0);
        let then = self.b.load(MemKind::I32, record, offset_of!(abi::Global, writes) as i32);
        let hit = self.b.icmp(IntCC::Eq, now, then);
        self.check(hit, slow);
        record
    }

    /// The global the constant `name` names into `dst`, from the cell its [`abi::Global`] record
    /// names while the globals did not change since the service kept it.
    fn get_global(&mut self, dst: u32, optional: u32, name: u32) -> Result<(), String> {
        if self.cold() { return self.call(Service::GetGlobal, dst, 0, optional, name); }
        let slow = self.b.create_block();
        let record = self.global_record(name, slow);
        let cell = self.b.load(MemKind::I64, record, std::mem::offset_of!(abi::Global, cell) as i32);
        let tag = self.b.load(MemKind::I32, cell, abi::TAG_OFFSET as i32);
        let hole = self.int(abi::HOLE);
        let held = self.b.icmp(IntCC::Ne, tag, hole);
        self.check(held, slow);
        let head = self.b.load(MemKind::I64, cell, abi::TAG_OFFSET as i32);
        let bits = self.b.load(MemKind::I64, cell, abi::BITS_OFFSET as i32);
        self.retain(tag, bits);
        self.overwrite(dst, |l| l.put_word(dst, head, bits), |l| {
            l.call(Service::Clear, dst, 0, 0, 0)?;
            l.put_word(dst, head, bits);
            Ok(())
        })?;
        self.or(slow, |l| l.call(Service::GetGlobal, dst, 0, optional, name))
    }

    /// The address of capture `index` of the running function, when it has captures. Otherwise
    /// control goes to `slow`.
    fn capture(&mut self, index: u32, slow: Block) -> Value {
        use std::mem::{offset_of, size_of};
        let stack = self.b.load(MemKind::I64, self.ctx, 0);
        let depth = self.b.load(MemKind::I64, stack, offset_of!(abi::CallStack, depth) as i32);
        let frames = self.b.load(MemKind::I64, stack, offset_of!(abi::CallStack, frames) as i32);
        let (one, size) = (self.b.iconst(Type::I64, 1), self.b.iconst(Type::I64, size_of::<abi::Frame>() as i64));
        let below = self.b.binary(Bin::Isub, depth, one);
        let skip = self.b.binary(Bin::Imul, below, size);
        let frame = self.b.binary(Bin::Iadd, frames, skip);
        let held = offset_of!(abi::Frame, function) as i32;
        let tag = self.b.load(MemKind::I32, frame, held + abi::TAG_OFFSET as i32);
        let reference = self.int(abi::REF);
        let is_object = self.b.icmp(IntCC::Eq, tag, reference);
        self.check(is_object, slow);
        let function = self.b.load(MemKind::I64, frame, held + abi::BITS_OFFSET as i32);
        let view = self.b.load(MemKind::I64, function, abi::VIEW_OFFSET as i32);
        let data = self.b.load(MemKind::I64, view, offset_of!(abi::Direct, data) as i32);
        let zero = self.b.iconst(Type::I64, 0);
        let some = self.b.icmp(IntCC::Ne, data, zero);
        self.check(some, slow);
        let offset = self.b.iconst(Type::I64, i64::from(index * abi::WORD_BYTES));
        self.b.binary(Bin::Iadd, data, offset)
    }

    /// The address of the word in the cell whose reference is at `at`. Otherwise control goes to `slow`.
    fn cell_word(&mut self, at: Value, slow: Block) -> Value {
        let tag = self.b.load(MemKind::I32, at, abi::TAG_OFFSET as i32);
        let reference = self.int(abi::REF);
        let is_object = self.b.icmp(IntCC::Eq, tag, reference);
        self.check(is_object, slow);
        let object = self.b.load(MemKind::I64, at, abi::BITS_OFFSET as i32);
        let view = self.b.load(MemKind::I64, object, abi::VIEW_OFFSET as i32);
        self.cell_at(view, slow)
    }

    /// The address of the word in a cell, from its view. Otherwise control goes to `slow`.
    fn cell_at(&mut self, view: Value, slow: Block) -> Value {
        self.even(view, false, slow);
        let one = self.b.iconst(Type::I64, 1);
        self.b.binary(Bin::Isub, view, one)
    }

    /// `dst =` capture `index` of the running function, or, with `cell`, what the cell it holds
    /// holds, read in place.
    fn get_capture(&mut self, dst: u32, index: u32, cell: bool) -> Result<(), String> {
        let service = if cell { Service::GetUpvalueCell } else { Service::GetUpvalue };
        if self.cold() { return self.call(service, dst, index, 0, 0); }
        let slow = self.b.create_block();
        let mut at = self.capture(index, slow);
        if cell { at = self.cell_word(at, slow); }
        let tag = self.b.load(MemKind::I32, at, abi::TAG_OFFSET as i32);
        if cell {
            let hole = self.int(abi::HOLE);
            let held = self.b.icmp(IntCC::Ne, tag, hole);
            self.check(held, slow);
        }
        let head = self.b.load(MemKind::I64, at, abi::TAG_OFFSET as i32);
        let bits = self.b.load(MemKind::I64, at, abi::BITS_OFFSET as i32);
        self.retain(tag, bits);
        self.overwrite(dst, |l| l.put_word(dst, head, bits), |l| {
            l.call(Service::Clear, dst, 0, 0, 0)?;
            l.put_word(dst, head, bits);
            Ok(())
        })?;
        self.or(slow, |l| l.call(service, dst, index, 0, 0))
    }

    /// The cell capture `index` of the running function holds `= src`: a bool or number replaces
    /// one in place, and the service does anything else.
    fn set_captured_cell(&mut self, src: u32, index: u32) -> Result<(), String> {
        if self.cold() { return self.call(Service::SetUpvalueCell, src, index, 0, 0); }
        let slow = self.b.create_block();
        let at = self.capture(index, slow);
        let at = self.cell_word(at, slow);
        self.store_scalar(at, src, slow);
        self.or(slow, |l| l.call(Service::SetUpvalueCell, src, index, 0, 0))
    }

    /// `name = src` for the global the constant `name` names: a bool or number replaces one in the
    /// cell its [`abi::Global`] record names, where the record allows that; the service does
    /// anything else.
    fn set_global(&mut self, src: u32, name: u32) -> Result<(), String> {
        use std::mem::offset_of;
        if self.cold() { return self.call(Service::SetGlobal, src, 0, 0, name); }
        let slow = self.b.create_block();
        let record = self.global_record(name, slow);
        let replaces = self.b.load(MemKind::I32, record, offset_of!(abi::Global, replaces) as i32);
        let none = self.int(0);
        let open = self.b.icmp(IntCC::Ne, replaces, none);
        self.check(open, slow);
        let cell = self.b.load(MemKind::I64, record, offset_of!(abi::Global, cell) as i32);
        self.store_scalar(cell, src, slow);
        self.or(slow, |l| l.call(Service::SetGlobal, src, 0, 0, name))
    }

    /// `on.name = src` through the cache of the site: a bool or number replaces what is in the
    /// slot the cache names when that is no reference, and the service does anything else and
    /// fills the cache.
    fn set_cached(&mut self, src: u32, on: u32, name: u32) -> Result<(), String> {
        if self.cold() { return self.call(Service::SetField, src, on, 0, name); }
        let cache = self.site_cache()?;
        let slow = self.b.create_block();
        let at = self.cached_slot(on, cache, true, slow);
        self.store_scalar(at, src, slow);
        let site = self.scratch + abi::SITE;
        self.or(slow, |l| {
            l.call(Service::SetField, src, on, site, name)?;
            l.fill_cache(cache);
            Ok(())
        })
    }

    /// `on.name` where `on` holds an instance of a class with a layout. A bool or number is
    /// copied from its slot, and the service finds anything else without a lookup of the name.
    fn get_slot(&mut self, dst: u32, on: u32, slot: usize, ty: ir::Type, name: u32) -> Result<(), String> {
        if self.cold() { return self.call(Service::GetSlot, dst, on, slot as u32, name); }
        let slow = self.b.create_block();
        let at = self.slot_word(on, slot, false, slow);
        let declared = match ty {
            ir::Type::Bool => Some(abi::BOOL),
            ir::Type::Int32 => Some(abi::INT32),
            ir::Type::Int => Some(abi::INT),
            ir::Type::Float32 => Some(abi::FLOAT32),
            ir::Type::Num => Some(abi::NUM),
            ir::Type::Any | ir::Type::Text | ir::Type::Object(_) => None,
        };
        self.load_scalar(dst, at, declared, slow);
        self.or(slow, |l| l.call(Service::GetSlot, dst, on, slot as u32, name))
    }

    /// `on.name = src` where `on` holds an instance of a class with a layout. A bool or number
    /// replaces what is in the slot when that is no reference. Anything else goes to the service,
    /// which still needs no lookup of the name.
    fn set_slot(&mut self, src: u32, on: u32, slot: usize, name: u32) -> Result<(), String> {
        if self.cold() { return self.call(Service::SetSlot, src, on, slot as u32, name); }
        let slow = self.b.create_block();
        let at = self.slot_word(on, slot, true, slow);
        self.store_scalar(at, src, slow);
        self.or(slow, |l| l.call(Service::SetSlot, src, on, slot as u32, name))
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
        emit::int_truth(&mut self.b, bits)
    }

    /// The truth of a register whose number type is known, without a test of its tag.
    fn truth_known(&mut self, r: u32) -> Option<Value> {
        let zero_is_false = self.rules.has(Rules::FALSY_ZERO);
        match self.tag_of(r)? {
            abi::BOOL => Some(self.flag(r)),
            abi::INT | abi::INT32 if zero_is_false => {
                let bits = self.bits(MemKind::I64, r);
                Some(emit::int_truth(&mut self.b, bits))
            }
            abi::INT | abi::INT32 | abi::NUM | abi::FLOAT32 if !zero_is_false => Some(self.int(1)),
            _ => None,
        }
    }

    fn truth(&mut self, r: u32) -> Result<Value, String> {
        if let Some(v) = self.truth_known(r) { return Ok(v); }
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
    /// Whether the current instruction lowers to its service alone, see [`LARGE`].
    fn cold(&self) -> bool { self.large && !self.in_loop() }

    fn access(&mut self, service: Service, a: u32, b: u32, c: u32, imm: u32) -> Result<(), String> {
        if self.direct(service, a, b, c, imm)? { Ok(()) } else { self.call(service, a, b, c, imm) }
    }

    /// Lower a service on elements, cells and ranges with its common case inline, unless the
    /// instruction is cold. False when there is none.
    fn direct(&mut self, service: Service, a: u32, b: u32, c: u32, imm: u32) -> Result<bool, String> {
        if let (Service::Iterate, Some(&at)) = (service, self.ranges.get(&a).filter(|_| self.iterators.get(&self.pc) == Some(&a))) {
            self.call(service, a, b, at + 1, imm)?;
            return Ok(true);
        }
        if let (Service::Next, Some(&at)) = (service, self.ranges.get(&b)) {
            self.next_of_range(a, b, c, at)?;
            return Ok(true);
        }
        if self.cold() { return Ok(false); }
        match service {
            Service::Len => self.length(a, b, |l| l.call(service, a, b, c, imm))?,
            // Only an element that exists and holds a number or bool is read or replaced here, so
            // the prototype chain is never involved.
            Service::GetIndex => {
                let slow = self.b.create_block();
                let at = self.element(b, c, false, slow);
                self.copy_plain(a, at, false, slow);
                self.or(slow, |l| l.call(service, a, b, c, imm))?;
            }
            Service::SetIndex => {
                let slow = self.b.create_block();
                self.store_element(a, b, c, slow);
                self.or(slow, |l| l.call(service, a, b, c, imm))?;
            }
            Service::GetCell | Service::SetCell => {
                let slow = self.b.create_block();
                let writes = service == Service::SetCell;
                let (cell, value) = if writes { (a, b) } else { (b, a) };
                let view = self.view(cell, slow);
                let at = self.cell_at(view, slow);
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
        let index = self.index_of(key, slow);
        self.element_in(view, index, writes, slow)
    }

    /// The whole number in `key`, an integer or a float without fraction. Otherwise control goes
    /// to `slow`.
    fn index_of(&mut self, key: u32, slow: Block) -> Value {
        let float = match self.tag_of(key) {
            Some(tag) => tag == abi::NUM,
            None => self.build.ir.usual == Number::Double,
        };
        if float {
            let fits = self.has_tag(key, abi::NUM);
            self.check(fits, slow);
            let n = self.bits(MemKind::F64, key);
            self.b.index_from_f64(n, Type::I64, slow)
        } else {
            let (tag, int, two) = (self.tag(key), self.int(abi::INT), self.int(2));
            let kind = self.b.binary(Bin::Isub, tag, int);
            let fits = self.b.icmp(IntCC::Ult, kind, two);
            self.check(fits, slow);
            self.bits(MemKind::I64, key)
        }
    }

    /// The address of the element at `index` in the table whose view is `view`.
    fn element_in(&mut self, view: Value, index: Value, writes: bool, slow: Block) -> Value {
        let base = self.b.iconst(Type::I64, i64::from(self.rules.index() == aot_abi::ONE_BASED));
        let at = self.b.binary(Bin::Isub, index, base);
        let field = if writes { std::mem::offset_of!(abi::Direct, writable) } else { std::mem::offset_of!(abi::Direct, readable) };
        let count = self.b.load(MemKind::I64U32, view, field as i32);
        let data = std::mem::offset_of!(abi::Direct, data) as i32;
        let stride = i64::from(abi::WORD_BYTES);
        emit::element_address(&mut self.b, at, count, stride, slow, |b| b.load(MemKind::I64, view, data))
    }

    /// Store `value` at the index in `key` of the table in `on`: over an element that holds a bool
    /// or number when the value is one too, or as one more element where the elements of a table
    /// with room for it end (see [`abi::Direct::room`]).
    fn store_element(&mut self, value: u32, on: u32, key: u32, slow: Block) {
        let view = self.view(on, slow);
        self.even(view, true, slow);
        let index = self.index_of(key, slow);
        let base = self.b.iconst(Type::I64, i64::from(self.rules.index() == aot_abi::ONE_BASED));
        let at = self.b.binary(Bin::Isub, index, base);
        let field = |f: usize| f as i32;
        let writable = self.b.load(MemKind::I64U32, view, field(std::mem::offset_of!(abi::Direct, writable)));
        let inside = self.b.icmp(IntCC::Ult, at, writable);
        let (replace, append, done) = (self.b.create_block(), self.b.create_block(), self.b.create_block());
        self.b.brif(inside, replace, &[], append, &[]);
        self.b.switch_to_block(replace);
        let address = self.element_at(view, at);
        self.copy_plain(value, address, true, slow);
        self.b.jump(done, &[]);
        self.b.switch_to_block(append);
        let readable = self.b.load(MemKind::I64U32, view, field(std::mem::offset_of!(abi::Direct, readable)));
        let room = self.b.load(MemKind::I64U32, view, field(std::mem::offset_of!(abi::Direct, room)));
        let end = self.b.icmp(IntCC::Eq, at, readable);
        self.check(end, slow);
        let fits = self.b.icmp(IntCC::Ult, readable, room);
        self.check(fits, slow);
        let tag = self.tag(value);
        let nil = self.int(abi::NIL);
        let some = self.b.icmp(IntCC::Ne, tag, nil);
        self.check(some, slow);
        let (head, bits) = (self.head(value), self.bits(MemKind::I64, value));
        self.retain(tag, bits);
        let address = self.element_at(view, at);
        self.b.store(MemKind::I64, address, head, abi::TAG_OFFSET as i32);
        self.b.store(MemKind::I64, address, bits, abi::BITS_OFFSET as i32);
        let one = self.b.iconst(Type::I64, 1);
        let next = self.b.binary(Bin::Iadd, at, one);
        let length = self.b.load(MemKind::I64, view, field(std::mem::offset_of!(abi::Direct, length)));
        self.b.store(MemKind::I64, length, next, 0);
        let next = self.b.convert(ConvOp::Wrap, Type::I32, next);
        self.b.store(MemKind::I32, view, next, field(std::mem::offset_of!(abi::Direct, readable)));
        self.b.store(MemKind::I32, view, next, field(std::mem::offset_of!(abi::Direct, writable)));
        let one = self.int(1);
        let count = self.b.binary(Bin::Iadd, next, one);
        self.b.store(MemKind::I32, view, count, field(std::mem::offset_of!(abi::Direct, count)));
        self.b.jump(done, &[]);
        self.b.switch_to_block(done);
    }

    /// The address of the element at the position `at`, which is in bounds.
    fn element_at(&mut self, view: Value, at: Value) -> Value {
        let data = self.b.load(MemKind::I64, view, std::mem::offset_of!(abi::Direct, data) as i32);
        let stride = self.b.iconst(Type::I64, i64::from(abi::WORD_BYTES));
        let offset = self.b.binary(Bin::Imul, at, stride);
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
            self.put_tag(address, 0, tag);
            self.b.store(MemKind::I64, address, bits, abi::BITS_OFFSET as i32);
        } else {
            let plain = self.plain(r);
            self.check(plain, slow);
            let bits = self.b.load(MemKind::I64, address, abi::BITS_OFFSET as i32);
            self.put(r, there, MemKind::I64, bits);
        }
    }

    /// `ForInNext` from `a`. When the step is [`Intrinsic::IndexStep`] and the next element is
    /// present and no reference, the key and element are read in place.
    fn for_in_next(&mut self, a: u32, count: u32) -> Result<(), String> {
        let ask = |l: &mut Self| l.call(Service::ForInNext, a, count, 0, 0);
        if count > 2 { return ask(self); }
        let slow = self.b.create_block();
        let native = self.has_tag(a, abi::NATIVE);
        self.check(native, slow);
        let id = self.bits(MemKind::I64, a);
        let step = self.b.iconst(Type::I64, i64::from(Intrinsic::IndexStep as u32));
        let stepping = self.b.icmp(IntCC::Eq, id, step);
        self.check(stepping, slow);
        let view = self.view(a + 1, slow);
        self.even(view, true, slow);
        let index = self.index_of(a + 2, slow);
        let one = self.b.iconst(Type::I64, 1);
        let next = self.b.binary(Bin::Iadd, index, one);
        let at = self.element_in(view, next, false, slow);
        let there = self.b.load(MemKind::I32, at, abi::TAG_OFFSET as i32);
        let scalar = self.scalar(there);
        self.check(scalar, slow);
        let outs: &[u32] = if count > 1 { &[a + 3, a + 4] } else { &[a + 3] };
        for &r in outs {
            let plain = self.plain(r);
            self.check(plain, slow);
        }
        let (tag, kind, key) = if self.rules.has(Rules::DOUBLE_NUMBERS) {
            (self.int(abi::NUM), MemKind::F64, self.b.convert(ConvOp::FromSint, Type::F64, next))
        } else {
            (self.int(abi::INT), MemKind::I64, next)
        };
        self.put(a + 2, tag, kind, key);
        self.put(a + 3, tag, kind, key);
        if count > 1 {
            let bits = self.b.load(MemKind::I64, at, abi::BITS_OFFSET as i32);
            self.put(a + 4, there, MemKind::I64, bits);
        }
        self.or(slow, ask)
    }

    fn length(&mut self, a: u32, on: u32, ask: impl FnOnce(&mut Self) -> Result<(), String>) -> Result<(), String> {
        let slow = self.b.create_block();
        let view = self.view(on, slow);
        self.even(view, true, slow);
        self.count_into(a, view, slow);
        self.or(slow, ask)
    }

    /// The count of the elements the view `view` describes into `a`, as a number of the language.
    /// Control goes to `slow` when the view does not count them.
    fn count_into(&mut self, a: u32, view: Value, slow: Block) {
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
    }

    /// `Next` where the iterator can be a range kept in the registers from `at`.
    fn next_of_range(&mut self, a: u32, b: u32, c: u32, at: u32) -> Result<(), String> {
        let guard = self.has_tag(b, abi::HOLE);
        let (inline, slow) = (self.b.create_block(), self.b.create_block());
        self.b.brif(guard, inline, &[], slow, &[]);
        self.b.switch_to_block(inline);
        for r in [a, c] {
            if self.never_held(r) { continue; }
            let plain = self.plain(r);
            self.fast(plain, |_| {}, |l| l.call(Service::Clear, r, 0, 0, 0))?;
        }
        let [n, end, step] = [0, 1, 2].map(|i| self.bits(MemKind::I64, at + i));
        let zero = self.b.iconst(Type::I64, 0);
        let more = emit::within_limit(&mut self.b, step, n, end, false);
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
        if self.clean.entering(self.pc, pc).is_some() {
            if let Some(&(block, _)) = self.preheaders.get(&(state, pc)) { return Ok(block); }
            self.entry((state, pc))?;
            let block = self.b.create_block();
            self.preheaders.insert((state, pc), (block, self.pc));
            return Ok(block);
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
        if count == 2 && open == 0 {
            // One value moves to register 0, where the caller takes it.
            if a != 0 {
                self.overwrite(0, |l| {
                    let (head, bits) = (l.head(a), l.bits(MemKind::I64, a));
                    l.put_word(0, head, bits);
                }, |l| {
                    l.call(Service::Clear, 0, 0, 0, 0)?;
                    let (head, bits) = (l.head(a), l.bits(MemKind::I64, a));
                    l.put_word(0, head, bits);
                    Ok(())
                })?;
                let nil = self.int(abi::NIL);
                self.put_tag(self.base, (a * abi::WORD_BYTES) as i32, nil);
            }
            let exit = self.returned_exit();
            self.b.jump(exit, &[]);
            return Ok(false);
        }
        let status = self.raw(Service::Return, a, count, 0, open)?;
        self.known.clear();
        let (one, rest) = (self.returned_exit(), self.b.create_block());
        let single = self.is_status(status, aot_abi::RETURNED);
        self.b.brif(single, one, &[], rest, &[]);
        self.b.switch_to_block(rest);
        self.after(Service::Return, status)?;
        let ok = self.int(aot_abi::OK);
        self.b.ret(&[ok]);
        Ok(false)
    }

    /// Release the registers a loop releases on the way in, entering it at `to`.
    fn release_entering(&mut self, to: Node, regs: &[u32]) -> Result<(), String> {
        let saved = (self.state, self.out, self.pc);
        (self.state, self.out, self.pc) = (to.0, to.0, to.1);
        self.releasing = true;
        for &r in regs {
            self.overwrite(r, |l| { let zero = l.b.iconst(Type::I64, 0); l.put_word(r, zero, zero); }, |l| l.call(Service::Clear, r, 0, 0, 0))?;
        }
        self.releasing = false;
        (self.state, self.out, self.pc) = saved;
        self.known.clear();
        Ok(())
    }

    fn returned_exit(&mut self) -> Block {
        if let Some(block) = self.returned { return block; }
        let block = self.b.create_block();
        self.returned = Some(block);
        block
    }

    /// The exit at `block` of every return of one value: the registers past register 0 are
    /// released and left NIL, as `aot_abi::RETURNED` promises. Most hold no reference by then, so
    /// a frame of few registers looks at all their tags at once and then clears them with plain
    /// stores; the others release one register after the other.
    fn clear_frame(&mut self, block: Block) -> Result<(), String> {
        const UNROLLED: u32 = 64;
        self.b.switch_to_block(block);
        self.known.clear();
        let size = self.scratch + abi::SCRATCH;
        let each = self.b.create_block();
        if size <= UNROLLED {
            // Counted tags, and only those, have a bit from that of REF up.
            let mut tags = self.int(0);
            for r in 1..size {
                let tag = self.b.load(MemKind::I32, self.base, (r * abi::WORD_BYTES + abi::TAG_OFFSET) as i32);
                tags = self.b.binary(Bin::Bor, tags, tag);
            }
            let reference = self.int(abi::REF);
            let counted = self.b.icmp(IntCC::Uge, tags, reference);
            let plain = self.b.create_block();
            self.b.brif(counted, each, &[], plain, &[]);
            self.b.switch_to_block(plain);
            let zero = self.b.iconst(Type::I64, 0);
            for r in 1..size { self.put_word(r, zero, zero); }
            let returned = self.int(aot_abi::RETURNED);
            self.b.ret(&[returned]);
        } else {
            self.b.jump(each, &[]);
        }
        self.b.switch_to_block(each);
        let clear = self.build.service(&mut self.b, &mut self.refs, Service::Clear)?;
        let (head, body, done) = (self.b.create_block(), self.b.create_block(), self.b.create_block());
        self.b.append_block_param(head, Type::I64);
        let first = self.b.iconst(Type::I64, 1);
        self.b.jump(head, &[first]);
        self.b.switch_to_block(head);
        let i = self.b.block_params(head)[0];
        let end = self.b.iconst(Type::I64, i64::from(size));
        let left = self.b.icmp(IntCC::Ult, i, end);
        self.b.brif(left, body, &[], done, &[]);
        self.b.switch_to_block(body);
        let word = self.b.iconst(Type::I64, i64::from(abi::WORD_BYTES));
        let skip = self.b.binary(Bin::Imul, i, word);
        let cell = self.b.binary(Bin::Iadd, self.base, skip);
        let index = self.b.convert(ConvOp::Wrap, Type::I32, i);
        direct::release(&mut self.b, clear, self.ctx, self.base, index, cell);
        let zero = self.b.iconst(Type::I64, 0);
        self.b.store(MemKind::I64, cell, zero, abi::TAG_OFFSET as i32);
        self.b.store(MemKind::I64, cell, zero, abi::BITS_OFFSET as i32);
        let one = self.b.iconst(Type::I64, 1);
        let next = self.b.binary(Bin::Iadd, i, one);
        self.b.jump(head, &[next]);
        self.b.switch_to_block(done);
        let returned = self.int(aot_abi::RETURNED);
        self.b.ret(&[returned]);
        Ok(())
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
    /// Await the value in `src` into `dst`, parking the function when it is not ready.
    fn wait(&mut self, dst: u32, src: u32) -> Result<(), String> {
        let done = self.b.create_block();
        self.park(Service::Await, dst, src, 0, Some(done))?;
        self.call(Service::Resumed, dst, 2, 0, 0)?;
        self.b.jump(done, &[]);
        self.b.switch_to_block(done);
        Ok(())
    }

    /// Add `by` to a number that stays in its kind. Doubles, and integers that do not overflow, are done here.
    fn increment(&mut self, a: u32, x: u32, by: i32) -> Result<(), String> {
        if self.cold() { return self.call(Service::Increment, a, x, 0, by as u32); }
        let [float, wide, narrow, slow, done] = std::array::from_fn(|_| self.b.create_block());
        let plain = self.plain(a);
        self.check(plain, slow);
        let tag = self.tag(x);
        let (nums, ints, small) = (self.int(abi::NUM), self.int(abi::INT), self.int(abi::INT32));
        let (is_num, is_int, is_small) = (self.b.icmp(IntCC::Eq, tag, nums), self.b.icmp(IntCC::Eq, tag, ints), self.b.icmp(IntCC::Eq, tag, small));
        let (not_num, not_int) = (self.b.create_block(), self.b.create_block());
        self.b.brif(is_num, float, &[], not_num, &[]);
        self.b.switch_to_block(not_num);
        self.b.brif(is_int, wide, &[], not_int, &[]);
        self.b.switch_to_block(not_int);
        self.b.brif(is_small, narrow, &[], slow, &[]);

        self.b.switch_to_block(float);
        let (v, k) = (self.bits(MemKind::F64, x), self.b.f64const(f64::from(by)));
        let sum = self.b.binary(Bin::Fadd, v, k);
        let tag = self.int(abi::NUM);
        self.put(a, tag, MemKind::F64, sum);
        self.b.jump(done, &[]);

        self.b.switch_to_block(wide);
        let (v, k) = (self.bits(MemKind::I64, x), self.b.iconst(Type::I64, i64::from(by)));
        let (sum, overflow) = self.b.checked_binary(CheckedOp::IaddOv, v, k);
        let store = self.b.create_block();
        self.b.brif(overflow, slow, &[], store, &[]);
        self.b.switch_to_block(store);
        let tag = self.int(abi::INT);
        self.put(a, tag, MemKind::I64, sum);
        self.b.jump(done, &[]);

        self.b.switch_to_block(narrow);
        let (v, k) = (self.bits(MemKind::I64, x), self.b.iconst(Type::I64, i64::from(by)));
        let sum = self.b.binary(Bin::Iadd, v, k);
        let low = self.b.convert(ConvOp::Wrap, Type::I32, sum);
        let back = self.b.convert(ConvOp::Sext, Type::I64, low);
        let fits = self.b.icmp(IntCC::Eq, back, sum);
        let store = self.b.create_block();
        self.b.brif(fits, store, &[], slow, &[]);
        self.b.switch_to_block(store);
        let tag = self.int(abi::INT32);
        self.put(a, tag, MemKind::I64, sum);
        self.b.jump(done, &[]);

        self.b.switch_to_block(slow);
        self.known.clear();
        self.call(Service::Increment, a, x, 0, by as u32)?;
        self.b.jump(done, &[]);
        self.b.switch_to_block(done);
        self.known.clear();
        Ok(())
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
            Op::GetPath { .. } | Op::GetHostField { .. } => return Err("a lookup that was not spelled out".into()),
            Op::Nop | Op::Reached | Op::Enter { .. } | Op::Leave => {}
            Op::Const { dst, value } => self.load(r(dst), value)?,
            Op::Copy { dst, src } if self.ends.ends(self.pc, *src) => self.hand(r(dst), r(src))?,
            Op::Copy { dst, src } => self.copy(r(dst), r(src))?,
            Op::Clear { count: 0, .. } => {}
            Op::Clear { first, count } if (r(first)..r(first) + r(count)).all(|x| self.never_held(x)) => {
                let (nil, zero) = (self.int(abi::NIL), self.b.iconst(Type::I64, 0));
                for x in r(first)..r(first) + r(count) {
                    let at = x * abi::WORD_BYTES;
                    self.put_tag(self.base, at as i32, nil);
                    self.b.store(MemKind::I64, self.base, zero, (at + abi::BITS_OFFSET) as i32);
                    self.known.insert(x, abi::NIL);
                }
            }
            Op::Clear { first, count } => self.call(Service::Clear, r(first), r(count) - 1, 0, 0)?,
            Op::Release { src } => self.call(Service::Clear, r(src), 0, 0, 0)?,

            Op::NewCell { dst, src } => self.call(Service::NewCell, r(dst), r(src), 0, 0)?,
            Op::GetCell { dst, cell, unset } => self.access(Service::GetCell, r(dst), r(cell), u32::from(*unset), 0)?,
            Op::SetCell { cell, src } => self.access(Service::SetCell, r(cell), r(src), 0, 0)?,
            Op::GetCapture { dst, index } => self.get_capture(r(dst), r(index), false)?,
            Op::GetCapturedCell { dst, index } => self.get_capture(r(dst), r(index), true)?,
            Op::SetCapturedCell { index, src } => self.set_captured_cell(r(src), r(index))?,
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
                self.get_global(r(dst), u32::from(*optional), name)?;
            }
            Op::SetGlobal { name, src } => { let name = self.build.pool.add(name); self.set_global(r(src), name)?; }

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
            Op::Truth { dst, src, negate } => match self.truth_known(r(src)) {
                Some(v) => {
                    let v = if *negate { emit::not(&mut self.b, v) } else { v };
                    self.store_flag(r(dst), v)?;
                }
                None => self.call(Service::Test, r(dst), r(src), 0, u32::from(*negate))?,
            },
            Op::Compare { dst, op, lhs, rhs } => self.compare_into(r(dst), *op, r(lhs), r(rhs))?,
            Op::Convert { dst, src, to, narrow } => if !self.convert_known(r(dst), r(src), *to)? {
                self.call(Service::Convert, r(dst), r(src), *narrow as u32, *to)?;
            },
            Op::Increment { dst, src, by } => self.increment(r(dst), r(src), *by)?,
            Op::Length { dst, src } => self.access(Service::Len, r(dst), r(src), 0, 0)?,
            Op::Concat { dst, parts } => { let at = first(parts); self.call(Service::Concat, r(dst), at, at + parts.len() as u32 - 1, 0)?; }
            Op::Format { dst, src, quoted, spec } => self.call(Service::Format, r(dst), r(src), spec.map_or(0, |r| r as u32), u32::from(*quoted))?,

            Op::GetIndex { dst, on, key } => self.access(Service::GetIndex, r(dst), r(on), r(key), 0)?,
            Op::SetIndex { on, key, src } => self.access(Service::SetIndex, r(src), r(on), r(key), 0)?,
            Op::GetField { dst, on, name, called } => {
                let slot = self.slot_of(r(on), name).filter(|_| !*called);
                let name = self.build.pool.add(name);
                match slot {
                    Some((slot, ty)) => self.get_slot(r(dst), r(on), slot, ty, name)?,
                    None if *called => {
                        self.build.methods += 1;
                        let site = self.build.methods;
                        self.method_cached(r(dst), r(on), site, name, false)?;
                    }
                    None if self.rules.has(Rules::FIELD_ROLES) => {
                        self.build.methods += 1;
                        let site = self.build.methods;
                        self.field_kept(r(dst), r(on), site, name)?;
                    }
                    None => self.get_cached(r(dst), r(on), *called, name)?,
                }
            }
            Op::SetField { on, name, src } => {
                let slot = self.slot_of(r(on), name);
                let name = self.build.pool.add(name);
                match slot {
                    Some((slot, _)) => self.set_slot(r(src), r(on), slot, name)?,
                    None => self.set_cached(r(src), r(on), name)?,
                }
            }
            Op::Method { dst, on, name } => {
                let name = self.build.pool.add(name);
                self.build.methods += 1;
                let site = self.build.methods;
                self.method_cached(r(dst), r(on), site, name, true)?;
            }
            Op::Delete { on, key, existed } => self.call(Service::Delete, r(on), r(key), r(existed), 0)?,
            Op::Contains { dst, item, on } => self.call(Service::Contains, r(dst), r(item), r(on), 0)?,
            Op::GetSlice { dst, on, range } => self.call(Service::Slice, r(dst), r(on), first(range), 0)?,
            Op::SetSlice { on, range, src } => self.call(Service::SetSlice, r(on), r(src), first(range), 0)?,
            Op::GetParent { dst, receiver, after, name } => {
                let name = self.build.pool.add(name);
                self.call(Service::GetSuper, r(dst), r(receiver), r(after), name)?;
            }
            Op::Accessor { on, key, function, setter, enumerable } => {
                let flags = u32::from(*setter) | if *enumerable { 0 } else { abi::ACCESSOR_HIDDEN };
                self.call(Service::Accessor, r(on), r(key), r(function), flags)?;
            }
            Op::GetPrivate { dst, on, class, member } => {
                let key = self.build.pool.add(&member.key()) | if member.shared { abi::SHARED_MEMBER } else { 0 };
                self.call(Service::GetPrivate, r(dst), r(on), r(class), key)?;
            }
            Op::SetPrivate { on, class, member, src } => {
                let key = self.build.pool.add(&member.key()) | if member.shared { abi::SHARED_MEMBER } else { 0 };
                self.call(Service::SetPrivate, r(src), r(on), r(class), key)?;
            }
            Op::Define { on, key, src, enumerable } => self.call(Service::Define, r(on), r(key), r(src), u32::from(*enumerable))?,

            Op::New { dst, kind, items } => {
                let pairs = matches!(*kind, abi::MAP | abi::OBJECT | abi::CLASS);
                self.call(Service::New, r(dst), first(items), items.len() as u32 / if pairs { 2 } else { 1 }, *kind)?;
            }
            Op::NewSized { dst, kind, items, keys } => {
                let room = if matches!(*kind, abi::MAP | abi::OBJECT | abi::CLASS) { *keys } else { *items };
                self.call(Service::New, r(dst), room, 0, *kind)?;
            }
            Op::NewObject { dst, kind, proto } => self.call(Service::NewObject, r(dst), r(proto), 0, *kind)?,
            Op::NewClass { dst, name, bases, .. } => {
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
                let replaced = matches!(results, Results::To { first, count } if first == callee && *count > 0);
                let hands = self.args_end(*callee, args) && (replaced || self.ends.ends(self.pc, *callee));
                self.call_function(r(callee), count, want | passes | site << abi::SITE_SHIFT, open, hands)?;
            }
            Op::TailCall { callee, receiver, args } => {
                let (count, open) = counted(r(callee) + 1, args);
                let passes = if receiver.is_some() { abi::RECEIVER } else { 0 };
                let hands = self.args_end(*callee, args) && self.ends.ends(self.pc, *callee);
                self.call_function(r(callee), count, passes, open, hands)?;
                return self.return_values(r(callee), 0, r(callee));
            }
            Op::CallList { dst, callee, list, names } => self.call(Service::CallList, r(dst), r(callee), r(list), names.map_or(0, |r| r as u32 + 1))?,
            Op::Construct { dst, args, .. } => self.construct(r(dst), args.len() as u32 + 1)?,
            Op::Return { values } => {
                let at = first(&values.regs);
                let (count, open) = counted(at, values);
                return self.return_values(at, count, open);
            }
            Op::Varargs { results } => { let (at, count) = wanted(results); self.call(Service::Varargs, at, count, 0, 0)?; }
            Op::RestList { dst, tuple } => self.call(Service::RestList, r(dst), 0, 0, u32::from(*tuple))?,
            Op::ArgCount { dst } => self.call(Service::ArgCount, r(dst), 0, 0, 0)?,
            Op::NewTarget { dst } => self.call(Service::NewTarget, r(dst), 0, 0, 0)?,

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
            Op::ForInNext { at, count } => self.for_in_next(r(at), r(count))?,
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
            Op::CheckSet { src, name } => {
                let name = self.build.pool.add(name);
                let unset = self.has_tag(r(src), abi::HOLE);
                let (fails, set) = (self.b.create_block(), self.b.create_block());
                self.b.brif(unset, fails, &[], set, &[]);
                self.b.switch_to_block(fails);
                self.leave(Service::Unset, 0, name)?;
                self.b.switch_to_block(set);
            }

            Op::Yield { values, results } => {
                let at = first(&values.regs);
                let (count, open) = counted(at, values);
                self.park(Service::Yield, at, count, open, None)?;
                let (into, count) = wanted(results);
                self.call(Service::Resumed, into, count, 0, 0)?;
            }
            Op::IterateAsync { dst, src } => self.call(Service::IterateAsync, r(dst), r(src), 0, 0)?,
            Op::NextAsync { dst, iterator, has } => {
                // Phase 0 starts the step and says whether there is anything to wait for, phase 1 reads what arrived.
                self.call(Service::NextAsync, r(dst), r(iterator), r(has), 0)?;
                let more = self.flag(r(has));
                let (wait, done) = (self.b.create_block(), self.b.create_block());
                self.b.brif(more, wait, &[], done, &[]);
                self.b.switch_to_block(wait);
                self.known.clear();
                self.wait(r(dst), r(dst))?;
                self.call(Service::NextAsync, r(dst), 0, r(has), 1)?;
                self.b.jump(done, &[]);
                self.b.switch_to_block(done);
                self.known.clear();
            }
            Op::CloseAsync { iterator } => {
                let (value, called) = (s, s + 1);
                self.call(Service::CloseIterator, r(iterator), value, called, 1)?;
                let ran = self.flag(called);
                let (wait, done) = (self.b.create_block(), self.b.create_block());
                self.b.brif(ran, wait, &[], done, &[]);
                self.b.switch_to_block(wait);
                self.known.clear();
                self.wait(value, value)?;
                self.b.jump(done, &[]);
                self.b.switch_to_block(done);
                self.known.clear();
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
                match id {
                    Intrinsic::Length if count == 1 && self.in_loop() =>
                        self.length(dst, at, |l| l.call(Service::Intrinsic, dst, at, 1, Intrinsic::Length as u32))?,
                    _ => self.call(Service::Intrinsic, dst, at, count, *id as u32)?,
                }
            }
            Op::Line { line, chunk } => { let chunk = self.build.pool.add(chunk); self.position(*line, chunk); }

            Op::Typed { reg, ty, proven } => self.typed_value(r(reg), *ty, *proven)?,
            Op::UseLayout { class, layout } => {
                let names = self.layout_names(*layout);
                self.call(Service::UseLayout, r(class), 0, 0, names)?;
            }

            Op::Jump { to } => return self.jump(*to),
            Op::Branch { test, when, to } => { let v = self.truth(r(test))?; self.branch(v, *when, *to)?; }
            Op::BranchNil { test, when, empty, to } => {
                let tag = self.tag(r(test));
                let limit = self.int(if *empty { abi::NULL } else { abi::NIL });
                let v = self.b.icmp(IntCC::Ule, tag, limit);
                self.branch(v, *when, *to)?;
            }
            Op::BranchCompare { op, lhs, rhs, when, to } => { let v = self.compare(*op, r(lhs), r(rhs))?; self.branch(v, *when, *to)?; }
            Op::BranchGiven { param, to } => { let missing = self.has_tag(r(param), abi::HOLE); self.branch(missing, false, *to)?; }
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
        let within = emit::within_limit(&mut self.b, step, n, limit, true);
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
