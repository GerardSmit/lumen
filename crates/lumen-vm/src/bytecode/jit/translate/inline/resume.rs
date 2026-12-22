//! Points: what a stretch does once it had effects and a guard fails. The generic code would do
//! the effects again, so the way out is the interpreter, right behind them: a point holds what
//! every register was there, of the function and of the callees run in place, and
//! [`resume`] makes the frames, objects, cells and functions that were never made.
use super::stretch::{MadeFn, Miss};
use super::*;
use crate::bytecode::jit::{Frame, RecordKind};
use crate::bytecode::{run, step, Closure, Thread};
use crate::exec::tier::{exit, EXIT_RESUME, EXIT_THROW};

/// A value a point needs: one that exists, or one still to be made.
#[derive(Clone, Copy)]
enum Source {
    Leaf(usize),
    Rec(usize),
    Cell(usize),
    Fn(usize),
}

/// A value that exists; numbers index `Resume::raw`.
enum Leaf {
    Nil,
    Num(usize),
    Bool(usize),
    Word(usize, PackFns),
    /// A register of the function.
    Reg(usize),
    /// The value at an address and offset.
    Mem(usize, i32),
}

struct Rec {
    of: Rc<dyn RecordKind>,
    fields: Vec<Source>,
}

struct Fun {
    /// The prototype whose `NewClosure` makes it, and of which of its functions.
    q: *const u8,
    child: usize,
    /// The frame that makes it.
    level: usize,
    upvals: Vec<Source>,
}

/// A frame at a point.
struct Level {
    regs: Vec<(usize, Source)>,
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
    /// The function's exception handlers that stay, and those entered since (register, catch pc).
    handlers: Option<(usize, Vec<(usize, usize)>)>,
    /// The words of `State::owed`.
    owed: Vec<(usize, PackFns)>,
}

/// A place a stretch can be left at after effects.
pub(super) struct Point {
    /// Takes the `Miss` of the guard that failed.
    pub(super) block: Block,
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
    fn raw(&mut self, v: V, kind: MemKind) -> usize {
        self.raw.iter().position(|&(w, _)| w == v).unwrap_or_else(|| {
            self.raw.push((v, kind));
            self.raw.len() - 1
        })
    }
}

/// The values of a point, made as the frames need them.
struct Making<'r, L: Lang> {
    of: &'r Resume,
    leaves: Vec<L::Value>,
    cells: Vec<L::Value>,
    recs: Vec<Option<L::Value>>,
    fns: Vec<Option<L::Value>>,
}

impl<L: Lang> Making<'_, L> {
    fn value(&mut self, lang: &mut L, th: &Thread<L>, s: Source) -> L::Value {
        match s {
            Source::Leaf(k) => step::copy_val::<L>(&self.leaves[k]),
            Source::Cell(k) => self.cells[k].clone(),
            Source::Rec(k) => {
                if self.recs[k].is_none() {
                    let r = &self.of.recs[k];
                    let fields: Vec<L::Value> = r.fields.iter().map(|&f| self.value(lang, th, f)).collect();
                    let mut made = L::Value::default();
                    // SAFETY: these are what the fields hold.
                    unsafe { r.of.make((lang as *mut L).cast(), (fields.as_ptr().cast(), fields.len()), (&raw mut made).cast()) };
                    self.recs[k] = Some(made);
                }
                self.recs[k].clone().unwrap_or_default()
            }
            Source::Fn(k) => {
                if self.fns[k].is_none() {
                    let f = &self.of.fns[k];
                    let upvals = f.upvals.iter().map(|&u| self.value(lang, th, u)).collect();
                    // SAFETY: the code keeps the prototype; the frame that makes the function is
                    // innermost and holds its closure.
                    let (q, parent) = unsafe { (&*f.q.cast::<Proto<L>>(), &*th.frames.last().unwrap_unchecked().closure) };
                    let made = lang.new_closure_in(parent, Closure::new(q.protos[f.child].clone(), upvals));
                    self.fns[k] = Some(made);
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
    (*miss).left(lang, th, &*(*frame).chunk, r.levels.first().map_or(0, |l| l.pc));
    let own = *th.frames.last().unwrap_unchecked();
    let base = own.base as usize;
    let depth = th.frames.len();
    let raw = |k: usize| r.raw[k].get();
    let leaves = r.leaves.iter().map(|leaf| match *leaf {
        Leaf::Nil => L::Value::default(),
        Leaf::Num(k) => L::from_num(f64::from_bits(raw(k))),
        Leaf::Bool(k) => L::from_bool(raw(k) as u32 != 0),
        Leaf::Word(k, words) => {
            let mut v = std::mem::MaybeUninit::<L::Value>::uninit();
            (words.unpack)(raw(k), v.as_mut_ptr().cast());
            v.assume_init()
        }
        Leaf::Reg(at) => step::copy_val::<L>(&th.stack[base + at]),
        Leaf::Mem(k, o) => step::copy_val::<L>(&*((raw(k) as usize).wrapping_add_signed(o as isize) as *const L::Value)),
    });
    let leaves = leaves.collect();
    let cells = r.cells.iter().map(|_| lang.new_cell(L::Value::default())).collect();
    let mut all = Making { of: r, leaves, cells, recs: vec![None; r.recs.len()], fns: vec![None; r.fns.len()] };
    if let Some((keep, entered)) = &r.handlers {
        th.handlers.truncate(own.handlers as usize + keep);
        for &(slot, catch) in entered {
            step::push_handler(th, catch, base + slot);
        }
    }
    // What the registers held may be all that keeps a value named above.
    let mut old = Vec::new();
    let mut word = 0;
    for (k, level) in r.levels.iter().enumerate() {
        for f in (0..r.fns.len()).filter(|&f| r.fns[f].level == k) {
            all.value(lang, th, Source::Fn(f));
        }
        let base = th.frames.last().unwrap_unchecked().base as usize;
        let mut writes: Vec<(usize, Source)> = level.regs.clone();
        if let Some(call) = &level.call {
            writes.extend(call.recv.map(|v| (call.a - 1, v)));
            writes.push((call.a, call.callee));
            writes.extend(call.args.iter().enumerate().map(|(n, &v)| (call.a + 1 + n, v)));
        }
        for (at, v) in writes {
            let v = all.value(lang, th, v);
            old.push(std::mem::replace(&mut th.stack[base + at], v));
        }
        word = exit(level.pc, EXIT_RESUME);
        let Some(call) = &level.call else { break };
        th.frames.last_mut().unwrap_unchecked().pc = level.pc as u32;
        let func = base + call.a;
        let Callee::Closure(c) = L::callee(&th.stack[func]) else { unreachable!("the callee run in place") };
        let c: *const Closure<L> = c;
        let caller = th.frames.last().unwrap_unchecked().proto();
        run::note_tail(th, caller, call.pc);
        if let Err(e) = run::enter(lang, th, c, func, call.args.len(), call.want) {
            (*frame).exception = e;
            (*frame).tail.raised = 1;
            word = exit(call.pc, EXIT_THROW);
            break;
        }
    }
    for (k, &v) in r.cells.iter().enumerate() {
        let v = all.value(lang, th, v);
        L::cell_set(&all.cells[k], v);
    }
    for &(k, words) in &r.owed {
        (words.release)(raw(k));
    }
    th.jit.rebuilt = true;
    th.jit.above = (th.frames.len() - depth) as u32;
    word
}

impl<L: Lang> Tr<'_, '_, L> {
    /// Go on from the instruction at `at` of `body`, in state `s` before it, when a later guard
    /// fails. `None` when a register read later has no one value, or a frame cannot be made.
    pub(super) fn point(&mut self, body: &Body<'_, L>, s: &mut State, at: usize) -> Option<()> {
        if !body.resumes() {
            return None;
        }
        let mut plan = Plan::default();
        let mut levels = Vec::new();
        let (mut b, mut env, mut pc, mut call) = (body, s.env.clone(), at, None::<CallAt>);
        loop {
            let mut live = self.live_at(b, pc);
            if let Some(c) = &call {
                live.remove(c.a);
            }
            let mut regs = Vec::new();
            for (r, slot) in env.iter().enumerate().filter(|&(r, _)| live.contains(r)) {
                let v = match *slot {
                    Slot::Unknown => return None,
                    Slot::Val(v) => v,
                    Slot::Entry if b.own.is_some() => self.own_value(r),
                    Slot::Entry => continue,
                };
                if b.own.is_some() && matches!(v, Iv::Reg(x) if x == r) {
                    continue;
                }
                regs.push((r, self.value_at(&mut plan, s, v)?));
            }
            levels.push(Level { regs, pc, call: call.take() });
            let Some(site) = &b.site else { break };
            let callee = self.value_at(&mut plan, s, site.callee)?;
            let recv = match b.recv {
                Some(v) => Some(self.value_at(&mut plan, s, v)?),
                None => None,
            };
            let args = b.args.iter().map(|&v| self.value_at(&mut plan, s, v)).collect::<Option<Vec<_>>>()?;
            call = Some(CallAt { pc: site.pc, a: site.a, want: site.want, callee, recv, args });
            (b, env, pc) = (site.up, site.env.clone(), site.pc + site.len);
        }
        levels.reverse();
        let owed = s.owed.iter().map(|&(w, words)| (plan.raw(w, MemKind::I64), words)).collect();
        let mut resume = plan.resume;
        resume.levels = levels;
        resume.owed = owed;
        if !s.handlers.is_empty() || s.popped != 0 {
            let keep = self.an.handlers.get(self.cur)?.checked_sub(s.popped)?;
            resume.handlers = Some((keep as usize, s.handlers.clone()));
        }
        resume.raw = plan.raw.iter().map(|_| Cell::new(0)).collect();
        let block = self.fb.create_block();
        self.fb.append_block_param(block, PTR);
        self.stretch.points.push(Point { block, raw: plan.raw, resume });
        s.point = Some(self.stretch.points.len() - 1);
        s.fresh = false;
        Some(())
    }

    fn value_at(&mut self, plan: &mut Plan, s: &State, v: Iv) -> Option<Source> {
        let v = s.now(v)?;
        let leaf = match v {
            Iv::Nil => Leaf::Nil,
            Iv::Reg(r) => Leaf::Reg(r),
            Iv::Num(x) => Leaf::Num(plan.raw(x, MemKind::F64)),
            Iv::Bool(b) => Leaf::Bool(plan.raw(b, MemKind::I32)),
            Iv::Word(w, words) => Leaf::Word(plan.raw(w, MemKind::I64), words),
            Iv::Mem(p, o) => Leaf::Mem(plan.raw(p, PTR_MEM), o),
            Iv::List(_) => return None,
            Iv::Rec(r) => {
                if let Some(k) = plan.recs.iter().position(|&x| x == r) {
                    return Some(Source::Rec(k));
                }
                let (of, fields) = (self.stretch.records[r].of.clone(), self.stretch.records[r].fields.clone());
                let fields = fields.into_iter().map(|v| self.value_at(plan, s, v)).collect::<Option<_>>()?;
                plan.recs.push(r);
                plan.resume.recs.push(Rec { of, fields });
                return Some(Source::Rec(plan.recs.len() - 1));
            }
            Iv::Cell(c) => {
                if let Some(k) = plan.cells.iter().position(|&x| x == c) {
                    return Some(Source::Cell(k));
                }
                let k = plan.cells.len();
                plan.cells.push(c);
                plan.resume.cells.push(Source::Cell(k));
                let Some(&Slot::Val(held)) = s.cells.get(c) else { return None };
                plan.resume.cells[k] = self.value_at(plan, s, held)?;
                return Some(Source::Cell(k));
            }
            Iv::Fn(f) => {
                if let Some(k) = plan.fns.iter().position(|&x| x == f) {
                    return Some(Source::Fn(k));
                }
                let k = plan.fns.len();
                plan.fns.push(f);
                let MadeFn { q, child, level, ref upvals, .. } = self.stretch.fns[f];
                let upvals = upvals.clone();
                plan.resume.fns.push(Fun { q, child, level, upvals: Vec::new() });
                plan.resume.fns[k].upvals = upvals.into_iter().map(|v| self.value_at(plan, s, v)).collect::<Option<_>>()?;
                return Some(Source::Fn(k));
            }
        };
        plan.resume.leaves.push(leaf);
        Some(Source::Leaf(plan.resume.leaves.len() - 1))
    }

    /// The registers of `body` read later before the instruction at `pc`.
    pub(super) fn live_at(&mut self, body: &Body<'_, L>, pc: usize) -> analyze::RegSet {
        if body.own.is_some() {
            return self.an.live_in[self.an.index(pc)];
        }
        let q: *const u8 = body.q.at().cast();
        let lives = match self.stretch.lives.iter().find(|(p, _)| *p == q) {
            Some((_, lives)) => lives,
            None => {
                self.stretch.lives.push((q, analyze::live_before(body.q)));
                &self.stretch.lives[self.stretch.lives.len() - 1].1
            }
        };
        lives.get(pc).copied().unwrap_or_default()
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
        for p in std::mem::take(&mut self.stretch.points) {
            if !self.fb.is_reached(p.block) {
                continue;
            }
            self.fb.switch_to_block(p.block);
            self.fb.mark_cold();
            let miss = self.fb.block_params(p.block)[0];
            let resume = Rc::new(p.resume);
            let raw = self.ptrc(resume.raw.as_ptr() as i64);
            for (k, (v, kind)) in p.raw.into_iter().enumerate() {
                self.fb.store(kind, raw, v, 8 * k as i32);
            }
            let at = self.ptrc(Rc::as_ptr(&resume) as i64);
            self.pins.push(resume);
            let f = self.helper(self::resume::<L> as *const () as usize, &[PTR, PTR, PTR], Some(Type::I64));
            let word = self.fb.call_fn(f, &[self.frame, at, miss])[0];
            self.ret_word(word);
        }
    }
}
