//! Points: what a stretch does once it had effects and a guard fails. The generic code would do
//! the effects again, so the way out is the interpreter, right behind them: a point holds what
//! every register was there, of the function and of the callees run in place, and
//! [`resume`] makes the frames, objects, cells and functions that were never made.
use super::stretch::{MadeFn, Miss};
use super::*;
use crate::bytecode::jit::words::MOST_OWED;
use crate::bytecode::jit::{Frame, RecordKind};
use crate::bytecode::{run, step, Closure, Thread};
use crate::exec::tier::{exit, EXIT_RESUME, EXIT_THROW};
use web_time::Instant;

/// A value a point needs: one that exists, or one still to be made.
#[derive(Clone, Copy)]
enum Source {
    Leaf(u32),
    Rec(u32),
    Cell(u32),
    Fn(u32),
}

/// A value that exists; numbers index `Resume::raw`.
///
/// Code keeps its points for as long as it lives, and there are many of them: only what remaking a frame needs.
enum Leaf {
    Nil,
    Num(u32),
    Bool(u32),
    /// With [`PackFns::unpack`].
    Word(u32, unsafe extern "C" fn(u64, *mut u8)),
    /// A register of the function.
    Reg(u32),
    /// The value at an address and offset.
    Mem(u32, i32),
}

struct Rec {
    of: std::sync::Arc<dyn RecordKind>,
    fields: Vec<Source>,
}

struct Fun {
    /// The prototype whose `NewClosure` makes it, and which of its functions.
    q: *const u8,
    child: usize,
    /// The function that makes it; none: that of the first level.
    maker: Option<Source>,
    upvals: Vec<Source>,
}

/// A frame at a point.
struct Level {
    regs: Vec<(u32, Source)>,
    /// Where it goes on: behind its call, when it made one.
    pc: usize,
    call: Option<CallAt>,
}

/// The call the next frame runs.
struct CallAt {
    pc: usize,
    a: usize,
    want: i32,
    callee: Source,
    recv: Option<Source>,
    args: Vec<Source>,
    /// [`Site::fills`].
    fills: Option<Source>,
}

#[derive(Default)]
struct Resume {
    /// Where native code leaves the raw values.
    raw: Box<[Cell<u64>]>,
    leaves: Vec<Leaf>,
    recs: Vec<Rec>,
    /// What the cells hold.
    cells: Vec<Source>,
    fns: Vec<Fun>,
    /// The function's frame first.
    levels: Vec<Level>,
    /// The function's exception handlers that stay, and those entered since.
    handlers: Option<(usize, Vec<Handler>)>,
    /// The words of `State::owed`, with [`PackFns::release`].
    owed: Vec<(u32, unsafe extern "C" fn(u64))>,
}

impl Resume {
    /// The same in no more memory than it needs.
    fn at_rest(mut self) -> Resume {
        self.leaves.shrink_to_fit();
        self.recs.shrink_to_fit();
        self.recs.iter_mut().for_each(|r| r.fields.shrink_to_fit());
        self.cells.shrink_to_fit();
        self.fns.shrink_to_fit();
        self.fns.iter_mut().for_each(|f| f.upvals.shrink_to_fit());
        self.levels.shrink_to_fit();
        for level in &mut self.levels {
            level.regs.shrink_to_fit();
            level.call.iter_mut().for_each(|c| c.args.shrink_to_fit());
        }
        self.handlers.iter_mut().for_each(|(_, entered)| entered.shrink_to_fit());
        self.owed.shrink_to_fit();
        self
    }
}

/// A place a stretch can be left at after effects.
pub(super) struct Point {
    /// Takes the `Miss` of the guard that failed.
    pub(super) block: Block,
    /// The way on when the call there threw, which takes the native frame that has the exception.
    thrown: Option<Block>,
    raw: Vec<(V, MemKind)>,
    resume: Resume,
}

/// A point being built: the records, cells and functions of the stretch it has so far.
#[derive(Default)]
struct Plan {
    raw: Vec<(V, MemKind)>,
    resume: Resume,
    recs: Vec<usize>,
    cells: Vec<usize>,
    fns: Vec<usize>,
}

impl Plan {
    fn raw(&mut self, v: V, kind: MemKind) -> u32 {
        self.raw.iter().position(|&(w, _)| w == v).unwrap_or_else(|| {
            self.raw.push((v, kind));
            self.raw.len() - 1
        }) as u32
    }
}

/// The values of a point, made as the frames need them.
struct Making<'r, L: Lang> {
    of: &'r Resume,
    /// The function of the first level.
    own: L::Value,
    leaves: Vec<L::Value>,
    cells: Vec<L::Value>,
    recs: Vec<Option<L::Value>>,
    fns: Vec<Option<L::Value>>,
}

impl<L: Lang> Making<'_, L> {
    fn value(&mut self, lang: &mut L, s: Source) -> L::Value {
        match s {
            Source::Leaf(k) => step::copy_val::<L>(&self.leaves[k as usize]),
            Source::Cell(k) => self.cells[k as usize].clone(),
            Source::Rec(k) => {
                let k = k as usize;
                if self.recs[k].is_none() {
                    let r = &self.of.recs[k];
                    let fields: Vec<L::Value> = r.fields.iter().map(|&f| self.value(lang, f)).collect();
                    let mut made = L::Value::default();
                    // SAFETY: these are what the fields hold.
                    unsafe { r.of.make((lang as *mut L).cast(), (fields.as_ptr().cast(), fields.len()), (&raw mut made).cast()) };
                    self.recs[k] = Some(made);
                }
                self.recs[k].clone().unwrap_or_default()
            }
            Source::Fn(k) => {
                let k = k as usize;
                if self.fns[k].is_none() {
                    let f = &self.of.fns[k];
                    let captured = f.upvals.iter().map(|&u| self.value(lang, u)).collect::<Vec<_>>();
                    let maker = match f.maker {
                        Some(maker) => self.value(lang, maker),
                        None => self.own.clone(),
                    };
                    // SAFETY: the code keeps the prototype.
                    let q = unsafe { &*f.q.cast::<Proto<L>>() };
                    self.fns[k] = Some(lang.new_closure_by(&maker, &q.protos[f.child], captured.into_iter()));
                }
                self.fns[k].clone().unwrap_or_default()
            }
        }
    }
}

/// Give the frames of the point `r` to the interpreter after the guard `miss` failed: the word
/// native code returns.
// SAFETY: native code passes its live frame, innermost on the thread, and a `Resume` and a `Miss`
// its payload owns, the raw values stored.
unsafe extern "C" fn resume<L: Lang>(frame: *mut Frame<L>, r: *const Resume, miss: *const Miss) -> u64 {
    let r = &*r;
    let (lang, th) = helpers::parts(frame);
    (*miss).left(lang, th, r.levels.first().map_or(0, |l| l.pc));
    let depth = th.frames.len();
    let on = remade(lang, th, r);
    rebuilt(th, depth);
    match on {
        Ok(pc) => exit(pc, EXIT_RESUME),
        Err((e, pc)) => {
            (*frame).exception = e;
            (*frame).tail.raised = 1;
            exit(pc, EXIT_THROW)
        }
    }
}

/// [`resume`] at the call of the point `r`, which threw what the native frame `from` has.
// SAFETY: as for `resume`.
unsafe extern "C" fn resume_thrown<L: Lang>(frame: *mut Frame<L>, r: *const Resume, from: *mut Frame<L>) -> u64 {
    let (lang, th) = helpers::parts(frame);
    let (thrown, raised) = (std::mem::take(&mut (*from).exception), (*from).tail.raised);
    let depth = th.frames.len();
    let on = remade(lang, th, &*r);
    rebuilt(th, depth);
    let (e, pc, raised) = match on {
        Ok(pc) => (thrown, pc, raised),
        Err((e, pc)) => (e, pc, 1),
    };
    (*frame).exception = e;
    (*frame).tail.raised = raised;
    exit(pc, EXIT_THROW)
}

/// [`resume`] of a function entered on words, which the interpreter runs to its end: the word it
/// returns.
// SAFETY: as for `resume`.
unsafe extern "C" fn resume_on_words<L: Lang>(frame: *mut Frame<L>, r: *const Resume, miss: *const Miss) -> u64 {
    let r = &*r;
    let (lang, th) = helpers::parts(frame);
    let own = th.frames.len() - 1;
    let miss = &*miss;
    if miss.is_poll() {
        miss.left(lang, th, r.levels.first().map_or(0, |l| l.pc));
    }
    let func = th.stack[th.frames[own].func as usize].clone();
    let since = Instant::now();
    let thrown = remade(lang, th, r).err();
    let w = crate::bytecode::jit::words::finish(lang, th, frame, own, thrown.map(|(e, pc)| (e, pc, true)));
    miss.left_on_words(lang, &func, since.elapsed().as_nanos() as u64);
    w
}

/// [`resume_thrown`] of a function entered on words: what [`resume_on_words`] gives.
// SAFETY: as for `resume`.
unsafe extern "C" fn resume_thrown_on_words<L: Lang>(frame: *mut Frame<L>, r: *const Resume, from: *mut Frame<L>) -> u64 {
    let (lang, th) = helpers::parts(frame);
    let (thrown, raised) = (std::mem::take(&mut (*from).exception), (*from).tail.raised != 0);
    let own = th.frames.len() - 1;
    let (e, pc, raised) = match remade(lang, th, &*r) {
        Ok(pc) => (thrown, pc, raised),
        Err((e, pc)) => (e, pc, true),
    };
    crate::bytecode::jit::words::finish(lang, th, frame, own, Some((e, pc, raised)))
}

/// The frames past `depth` are what native code left with.
fn rebuilt<L: Lang>(th: &mut Thread<L>, depth: usize) {
    th.jit.rebuilt = true;
    th.jit.above = (th.frames.len() - depth) as u32;
}

/// Make the frames of the point `r`, the first of them innermost on the thread: the pc the last one goes
/// on at, or throws at.
unsafe fn remade<L: Lang>(lang: &mut L, th: &mut Thread<L>, r: &Resume) -> Result<usize, (L::Value, usize)> {
    let own = *th.frames.last().unwrap_unchecked();
    let base = own.base as usize;
    let raw = |k: u32| r.raw[k as usize].get();
    let leaves = r.leaves.iter().map(|leaf| match *leaf {
        Leaf::Nil => L::Value::default(),
        Leaf::Num(k) => L::from_num(f64::from_bits(raw(k))),
        Leaf::Bool(k) => L::from_bool(raw(k) as u32 != 0),
        Leaf::Word(k, unpack) => {
            let mut v = std::mem::MaybeUninit::<L::Value>::uninit();
            unpack(raw(k), v.as_mut_ptr().cast());
            v.assume_init()
        }
        Leaf::Reg(at) => step::copy_val::<L>(&th.stack[base + at as usize]),
        Leaf::Mem(k, o) => step::copy_val::<L>(&*((raw(k) as usize).wrapping_add_signed(o as isize) as *const L::Value)),
    });
    let leaves = leaves.collect();
    let cells = r.cells.iter().map(|_| lang.new_cell(L::Value::default())).collect();
    let mut all = Making { of: r, own: th.stack[own.func as usize].clone(), leaves, cells, recs: vec![None; r.recs.len()], fns: vec![None; r.fns.len()] };
    if let Some((keep, _)) = &r.handlers {
        th.handlers.truncate(own.handlers as usize + keep);
    }
    // What the registers held may be all that keeps a value named above.
    let mut old = Vec::new();
    let mut on = Ok(0);
    for (k, level) in r.levels.iter().enumerate() {
        let base = th.frames.last().unwrap_unchecked().base as usize;
        for h in r.handlers.iter().flat_map(|(_, entered)| entered).filter(|h| h.depth == k) {
            step::push_handler(th, h.catch, base + h.reg);
        }
        let mut writes: Vec<(usize, Source)> = level.regs.iter().map(|&(r, v)| (r as usize, v)).collect();
        if let Some(call) = &level.call {
            // One that was passed on may have more arguments than the caller has registers.
            th.ensure(base + call.a + 1 + call.args.len());
            writes.extend(call.recv.map(|v| (call.a - 1, v)));
            writes.push((call.a, call.callee));
            writes.extend(call.args.iter().enumerate().map(|(n, &v)| (call.a + 1 + n, v)));
        }
        for (at, v) in writes {
            let v = all.value(lang, v);
            old.push(std::mem::replace(&mut th.stack[base + at], v));
        }
        on = Ok(level.pc);
        th.frames.last_mut().unwrap_unchecked().pc = level.pc as u32;
        let Some(call) = &level.call else { break };
        let func = base + call.a;
        let Callee::Closure(c) = L::callee(&th.stack[func]) else { unreachable!("the callee run in place") };
        let c: *const Closure<L> = c;
        let caller = th.frames.last().unwrap_unchecked().proto();
        run::note_tail(th, caller, call.pc);
        if let Some(target) = call.fills {
            let target = all.value(lang, target);
            lang.jit_fills(&target);
            old.push(target);
        }
        if let Err(e) = run::enter(lang, th, c, func, call.args.len(), call.want) {
            on = Err((e, call.pc));
            break;
        }
    }
    for (k, &v) in r.cells.iter().enumerate() {
        let v = all.value(lang, v);
        L::cell_set(&all.cells[k], v);
    }
    for &(k, release) in &r.owed {
        release(raw(k));
    }
    on
}

impl<L: Lang> Tr<'_, '_, L> {
    /// Go on from the instruction at `at` of `body`, in state `s` before it, when a later guard
    /// fails. `None` when a register read later has no one value, or a frame cannot be made.
    pub(super) fn point(&mut self, body: &Body<'_, L>, s: &mut State, at: usize) -> Option<()> {
        self.point_past(body, s, at, None)
    }

    /// [`Tr::point`], or for what the call `at` that is `past`, of what is `body`, threw.
    pub(super) fn point_past(&mut self, body: &Body<'_, L>, s: &mut State, at: usize, past: Option<&Site<'_, L>>) -> Option<()> {
        if !body.resumes() {
            return None;
        }
        let mut plan = Plan::default();
        let mut levels = Vec::new();
        let (mut b, mut env, mut pc, mut call) = (body, s.env.clone(), at, None::<CallAt>);
        loop {
            let around = call.as_ref().map(|c| (c.pc, pc, c.a));
            let live = match around.or(past.filter(|_| levels.is_empty()).map(|site| (site.pc, site.pc + site.len, site.a))) {
                Some((at, next, a)) => self.live_past(b, (at, next), analyze::RegSet::from_one(a)),
                None => self.live_at(b, pc),
            };
            let mut regs = Vec::new();
            for r in (0..env.len()).filter(|&r| live.contains(r)) {
                let v = match env[r] {
                    Slot::Unknown => return None,
                    Slot::Val(v) => v,
                    Slot::Entry if b.own.is_some() => self.own_value(r),
                    // Its frame is made with nothing in it.
                    Slot::Entry if b.whole => match self.entry_value(b, &mut env, r)? {
                        Iv::Nil => continue,
                        v => v,
                    },
                    Slot::Entry => continue,
                };
                if b.own.is_some() && matches!(v, Iv::Reg(x) if x == r) {
                    continue;
                }
                regs.push((r as u32, self.value_at(&mut plan, s, v)?));
            }
            levels.push(Level { regs, pc, call: call.take() });
            let Some(site) = &b.site else { break };
            let callee = self.value_at(&mut plan, s, site.callee)?;
            let recv = match b.recv {
                Some(v) => Some(self.value_at(&mut plan, s, v)?),
                None => None,
            };
            let args = b.args.iter().map(|&v| self.value_at(&mut plan, s, v)).collect::<Option<Vec<_>>>()?;
            let fills = match site.fills {
                Some(target) => Some(self.value_at(&mut plan, s, target)?),
                None => None,
            };
            call = Some(CallAt { pc: site.pc, a: site.a, want: site.want, callee, recv, args, fills });
            (b, env, pc) = (site.up, site.env.clone(), site.pc + site.len);
        }
        levels.reverse();
        if s.owed.len() > MOST_OWED {
            return None;
        }
        let owed = s.owed.iter().map(|&(w, words)| (plan.raw(w, MemKind::I64), words.release)).collect();
        let mut resume = plan.resume;
        resume.levels = levels;
        resume.owed = owed;
        if !s.handlers.is_empty() || s.popped != 0 {
            let entered = if self.on_words.entered { 0 } else { *self.an.handlers.get(self.cur)? };
            resume.handlers = Some((entered.checked_sub(s.popped)? as usize, s.handlers.clone()));
        }
        resume.raw = plan.raw.iter().map(|_| Cell::new(0)).collect();
        let block = self.fb.create_block();
        self.fb.append_block_param(block, PTR);
        self.stretch.points.push(Point { block, thrown: None, raw: plan.raw, resume });
        s.point = Some(self.stretch.points.len() - 1);
        s.fresh = false;
        Some(())
    }

    /// Where the call that the point of `s` is at goes when it threw, with the native frame that has the
    /// exception.
    pub(super) fn thrown_way(&mut self, s: &State) -> Option<Block> {
        let point = s.point?;
        if let Some(b) = self.stretch.points[point].thrown {
            return Some(b);
        }
        let b = self.fb.create_block();
        self.fb.append_block_param(b, PTR);
        self.stretch.points[point].thrown = Some(b);
        Some(b)
    }

    fn value_at(&mut self, plan: &mut Plan, s: &State, v: Iv) -> Option<Source> {
        let v = s.now(v)?;
        let leaf = match v {
            Iv::Nil => Leaf::Nil,
            Iv::Reg(r) => Leaf::Reg(r as u32),
            Iv::Num(x) => Leaf::Num(plan.raw(x, MemKind::F64)),
            Iv::Bool(b) => Leaf::Bool(plan.raw(b, MemKind::I32)),
            Iv::Word(w, words) => Leaf::Word(plan.raw(w, MemKind::I64), words.unpack),
            Iv::Mem(p, o) => Leaf::Mem(plan.raw(p, PTR_MEM), o),
            Iv::List(_) => return None,
            Iv::Rec(r) => {
                if let Some(k) = plan.recs.iter().position(|&x| x == r) {
                    return Some(Source::Rec(k as u32));
                }
                let k = plan.recs.len();
                plan.recs.push(r);
                let (of, fields) = (self.stretch.records[r].of.clone(), self.stretch.records[r].fields.clone());
                plan.resume.recs.push(Rec { of, fields: Vec::new() });
                plan.resume.recs[k].fields = fields.into_iter().map(|v| self.value_at(plan, s, v)).collect::<Option<_>>()?;
                return Some(Source::Rec(k as u32));
            }
            Iv::Cell(c) => {
                if let Some(k) = plan.cells.iter().position(|&x| x == c) {
                    return Some(Source::Cell(k as u32));
                }
                let k = plan.cells.len();
                plan.cells.push(c);
                plan.resume.cells.push(Source::Cell(k as u32));
                let Some(&Slot::Val(held)) = s.cells.get(c) else { return None };
                plan.resume.cells[k] = self.value_at(plan, s, held)?;
                return Some(Source::Cell(k as u32));
            }
            Iv::Fn(f) => {
                if let Some(k) = plan.fns.iter().position(|&x| x == f) {
                    return Some(Source::Fn(k as u32));
                }
                let k = plan.fns.len();
                plan.fns.push(f);
                let MadeFn { q, child, maker, ref upvals, .. } = self.stretch.fns[f];
                let upvals = upvals.clone();
                plan.resume.fns.push(Fun { q, child, maker: None, upvals: Vec::new() });
                if let Some(maker) = maker {
                    plan.resume.fns[k].maker = Some(self.value_at(plan, s, maker)?);
                }
                plan.resume.fns[k].upvals = upvals.into_iter().map(|v| self.value_at(plan, s, v)).collect::<Option<_>>()?;
                return Some(Source::Fn(k as u32));
            }
        };
        plan.resume.leaves.push(leaf);
        Some(Source::Leaf(plan.resume.leaves.len() as u32 - 1))
    }

    /// The registers of `body` read later before the instruction at `pc`.
    pub(super) fn live_at(&mut self, body: &Body<'_, L>, pc: usize) -> analyze::RegSet {
        if body.own.is_some() {
            return self.an.live_in[self.an.index(pc)];
        }
        self.lives_of(body.q).0.get(pc).copied().unwrap_or_default()
    }

    /// The registers of `body` read where an exception goes on that comes out of the instruction at `pc`.
    fn caught_at(&mut self, body: &Body<'_, L>, pc: usize) -> analyze::RegSet {
        self.lives_of(body.q).1.get(pc).copied().unwrap_or_default()
    }

    /// The registers of `body` read later than the call at `at`, before the instruction at `next`, which
    /// writes those of `gone`: where it throws they have what they had.
    pub(super) fn live_past(&mut self, body: &Body<'_, L>, (at, next): (usize, usize), gone: analyze::RegSet) -> analyze::RegSet {
        self.live_at(body, next).minus(&gone).union(&self.caught_at(body, at))
    }

    fn lives_of(&mut self, q: &Frozen<L>) -> &(Vec<analyze::RegSet>, Vec<analyze::RegSet>) {
        let of: *const u8 = q.at().cast();
        let k = self.stretch.lives.iter().position(|(p, _)| *p == of).unwrap_or_else(|| {
            self.stretch.lives.push((of, analyze::live_before(q)));
            self.stretch.lives.len() - 1
        });
        &self.stretch.lives[k].1
    }

    /// Follow moves of a result while each leaves just one live copy. Stop before any other work:
    /// a guard there could need the original result to resume.
    fn forwarded(&mut self, body: &Body<'_, L>, mut pc: usize, mut r: usize) -> (usize, usize) {
        while self.live_at(body, pc).contains(r) {
            let Some(i) = body.q.insn(pc).filter(|i| i.op() == Some(Op::Move) && i.b() == r) else { break };
            let next = pc + i.len as usize;
            if self.live_at(body, next).contains(r) {
                break;
            }
            (pc, r) = (next, i.a());
        }
        (pc, r)
    }

    /// Whether all that is of use of the value that the instruction before `pc` of `body` writes to the
    /// register `r` is what it counts as in a condition.
    pub(super) fn only_counts(&mut self, body: &Body<'_, L>, pc: usize, r: usize) -> bool {
        let (pc, r) = self.forwarded(body, pc, r);
        if !self.live_at(body, pc).contains(r) {
            return true;
        }
        let Some(i) = body.q.insn(pc) else { return false };
        matches!(i.op(), Some(Op::JumpIf | Op::JumpIfNot)) && i.a() == r
            && i.target(pc).is_some_and(|to| [pc + i.len as usize, to].into_iter().all(|to| !self.live_at(body, to).contains(r)))
    }

    /// Where the length of a fresh list goes and where to continue, if nothing else sees the list.
    pub(super) fn only_length(&mut self, body: &Body<'_, L>, pc: usize, r: usize) -> Option<(usize, usize)> {
        let (pc, r) = self.forwarded(body, pc, r);
        let i = body.q.insn(pc).filter(|i| i.b() == r)?;
        match i.op()? {
            Op::Len => {}
            Op::GetField if (L::JIT_SEQUENCE?.list)(0, false).counts(body.q.names(i.k())) => {}
            _ => return None,
        }
        let after = pc + i.len as usize;
        if body.own.is_some_and(|(_, end)| after > end) || i.a() != r && self.live_at(body, after).contains(r) {
            return None;
        }
        Some((i.a(), after))
    }

    /// Do the pending stores of `s` and go on with the instruction at `at` behind them: where its
    /// failed guards go now.
    pub(super) fn flush(&mut self, body: &Body<'_, L>, s: &mut State, at: usize) -> Option<Block> {
        if !body.resumes() {
            return None;
        }
        let writes = std::mem::take(&mut s.writes);
        self.commit(&writes)?;
        self.point(body, s, at)?;
        let bail = self.bail(body, s);
        body.bail.set(bail);
        Some(bail)
    }

    /// The code of the points of an evaluated stretch.
    pub(super) fn leave_points(&mut self) {
        let [missed, threw] = if self.on_words.entered {
            [resume_on_words::<L> as *const (), resume_thrown_on_words::<L> as *const ()]
        } else {
            [resume::<L> as *const (), resume_thrown::<L> as *const ()]
        };
        for p in std::mem::take(&mut self.stretch.points) {
            let resume = Rc::new(p.resume.at_rest());
            for (b, f) in [(Some(p.block), missed), (p.thrown, threw)] {
                let Some(b) = b.filter(|&b| self.fb.is_reached(b)) else { continue };
                self.fb.switch_to_block(b);
                self.fb.mark_cold();
                let why = self.fb.block_params(b)[0];
                let raw = self.ptrc(resume.raw.as_ptr() as i64);
                for (k, &(v, kind)) in p.raw.iter().enumerate() {
                    self.fb.store(kind, raw, v, 8 * k as i32);
                }
                let at = self.ptrc(Rc::as_ptr(&resume) as i64);
                self.pins.push(resume.clone());
                let f = self.helper(f as usize, &[PTR, PTR, PTR], Some(Type::I64));
                let word = self.fb.call_fn(f, &[self.frame, at, why])[0];
                if self.on_words.entered {
                    self.fb.ret(&[word]);
                } else {
                    self.ret_word(word);
                }
            }
        }
    }
}
