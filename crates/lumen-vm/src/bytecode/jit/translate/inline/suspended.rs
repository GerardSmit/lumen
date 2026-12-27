//! A private suspension in a loop. The ordinary inliner evaluates the body
//! between yields. Its record fields are loop parameters, and a point has
//! everything needed to park the body at the last yield without running it.

use super::*;
use crate::bytecode::Insn;

pub(super) struct Loop {
    call: usize,
    iterator: usize,
    head: usize,
    yields: Vec<usize>,
    /// Exclusive instruction index, as for a stretch.
    pub(super) end: usize,
}

/// Between two suspension points nothing observable may happen. A guard may
/// therefore retreat to the preceding point, even halfway through an expression.
fn local<L: Lang>(i: &Insn) -> bool {
    match i.op() {
        Some(Op::Nop | Op::Move | Op::LoadNil | Op::LoadBool | Op::LoadInt | Op::LoadK
            | Op::Add | Op::Sub | Op::Mul | Op::Div | Op::Mod | Op::Neg | Op::Not
            | Op::AddK | Op::SubK | Op::MulK | Op::DivK | Op::ModK | Op::PowK
            | Op::IsKind | Op::Eq | Op::Ne | Op::Lt | Op::Le | Op::Gt | Op::Ge
            | Op::Jump | Op::JumpX | Op::JumpBack | Op::JumpIf | Op::JumpIfNot | Op::JumpIfNil
            | Op::JumpIfEq | Op::JumpIfNe | Op::JumpIfLt | Op::JumpIfLe | Op::JumpIfGt | Op::JumpIfGe) => true,
        None => matches!(L::jit_ext(i), ExtJit::Move { .. } | ExtJit::Int32 { .. } | ExtJit::Equal { .. }),
        _ => false,
    }
}

/// Cut the graph at yields. Each remaining path must finish or yield again.
/// A loop that can run indefinitely between yields needs its own poll.
fn cuts<L: Lang>(q: &Frozen<L>) -> Option<Vec<usize>> {
    if q.apart || q.locked || L::JIT_FRAME_VISIBLE || q.bind || q.vararg || q.nupvals != 0
        || q.code.len() > MAX_WORDS || q.max_stack > 64
    {
        return None;
    }
    let mut yields = Vec::new();
    let mut incoming = vec![0usize; q.code.len()];
    let mut count = 0;
    for (pc, i) in q.insns() {
        count += 1;
        match i.op() {
            Some(Op::Yield) if i.b() == 2 && (1..=2).contains(&i.c()) && pc + 1 < q.code.len() => yields.push(pc),
            Some(Op::Return) if (1..=2).contains(&i.b()) => {}
            _ if local::<L>(&i) => {
                for t in analyze::flow(q, pc, &i).0 {
                    *incoming.get_mut(t)? += 1;
                }
            }
            _ => return None,
        }
    }
    if !(1..=8).contains(&yields.len()) { return None; }
    let mut ready: Vec<_> = q.insns().filter_map(|(pc, _)| (incoming[pc] == 0).then_some(pc)).collect();
    while let Some(pc) = ready.pop() {
        count -= 1;
        let i = q.insn(pc)?;
        if i.op() == Some(Op::Yield) { continue; }
        for t in analyze::flow(q, pc, &i).0 {
            incoming[t] -= 1;
            if incoming[t] == 0 { ready.push(t); }
        }
    }
    (count == 0).then_some(yields)
}

impl<L: Lang> Tr<'_, '_, L> {
    /// Only dead copies may intervene between the call and the loop. The
    /// alternate path that asks for an iterator is bypassed by the start guard.
    pub(super) fn private_loop(&self, k: usize) -> Option<Rc<Loop>> {
        let (call, i) = self.an.insns[k];
        if i.op() != Some(Op::Call) || i.c() != 2 || i.b() == 0 || self.p.worn(call) >= stretch::TRIES { return None; }
        let producer = self.p.jit.parked_at(call)?;
        if !only_calls(self.p, call) || std::ptr::eq(producer.body(), self.p) || self.p.locked || self.fixed_slot(call).is_some() {
            return None;
        }
        let seq = L::JIT_SEQUENCE?;
        let mut src = i.a();
        let mut n = k + 1;
        let iterator = loop {
            let (_, i) = *self.an.insns.get(n)?;
            n += 1;
            if let Some((dst, from)) = (seq.start)(&i) {
                if src != usize::from(from) { return None; }
                break usize::from(dst);
            }
            match i.op() {
                Some(Op::Move) if i.b() == src && !self.an.live_in.get(n)?.contains(src) => src = i.a(),
                Some(Op::Nop) => {}
                _ => return None,
            }
        };
        let (pc, test) = *self.an.insns.get(n)?;
        let head = if test.op() == Some(Op::JumpIfNil) && test.a() == iterator + 1 && test.aux & CMP_NEGATE != 0 {
            test.target(pc).filter(|&t| t > pc)?
        } else { pc };
        let step = self.p.insn(head)?;
        if step.op() != Some(Op::IterNext) || step.b() != iterator || !self.p.jit.steps_resume(head) { return None; }
        if [step.a(), step.c()].iter().any(|&r| r == iterator || r == iterator + 1) || step.a() == step.c() { return None; }
        let start = self.an.index(head);
        if src != iterator && src != iterator + 1 && self.an.live_in[start].contains(src) { return None; }
        let last = self.an.headers.iter().filter(|h| h.pc == head).map(|h| h.back).max()?;
        let end = self.an.index(last) + 1;
        if end <= start || end - k > stretch::MAX_LEN || self.an.insns[start..end].iter().any(|&(pc, i)| {
            (i.op() == Some(Op::JumpBack) && i.target(pc) != Some(head)) || self.fixed_slot(pc).is_some()
        }) { return None; }
        let yields = cuts(producer.body())?;
        Some(Rc::new(Loop { call, iterator, head, end, yields }))
    }

    /// Also cover whole functions entered on packed words. Only borrow the
    /// caller's values across this loop when no earlier store or release is due.
    pub(super) fn words_loop(&self, s: &State, at: usize, i: &Insn) -> Option<Rc<Loop>> {
        if i.op() != Some(Op::Call) || !self.on_words.entered || cfg!(target_family = "wasm")
            || self.stretch.turning != 0 || !self.stretch.open.is_empty() || self.stretch.suspended.is_some()
            || !s.writes.is_empty() || !s.owed.is_empty() || self.stretch.wants
        {
            return None;
        }
        self.private_loop(self.an.index(at))
    }

    /// As for a call evaluated in place, restore the caller's guard context
    /// before evaluation goes on, including when the ordinary call must run.
    pub(super) fn suspension_on_words(&mut self, body: &Body<'_, L>, plan: Rc<Loop>, s: State, budget: &mut usize) -> Option<Flow> {
        let around = self.stretch.enter(body.q);
        let bail = body.bail.get();
        self.stretch.suspended = Some(plan.clone());
        let ways = self.inline_suspension(body, &plan, s, budget);
        self.stretch.suspended = None;
        self.stretch.leave(around);
        self.stretch.step = plan.call;
        body.bail.set(bail);
        ways.map(Flow::Stepped)
    }

    pub(super) fn inline_suspension(
        &mut self, body: &Body<'_, L>, plan: &Loop, mut s: State, budget: &mut usize,
    ) -> Option<Vec<(usize, Block, State)>> {
        let (q, pc, r) = (body.q, plan.call, plan.iterator);
        let i = q.insn(pc)?;
        let parked = q.jit.parked_at(pc)?;
        let g = parked.body();
        let spec = &parked.spec;
        if spec.params > g.max_stack as usize { return None; }
        let words = Self::words()?;
        self.begin_at(body, pc);
        // A whole function has no generic entry at the call instruction.
        if body.whole { self.point(body, &mut s, pc)?; }
        let bail = self.blame(s.point);
        let callee = self.read(body, &mut s, i.a())?;
        let word = self.word_of(callee, words, bail)?;
        let expected = self.ptrc(g.at() as i64);
        let method = self.i64c(parked.next as i64);
        self.pin(parked.pin.clone());
        self.inlined.push(g);
        let f = self.helper(spec.start as usize, &[PTR, Type::I64, PTR, Type::I64], Some(Type::I64));
        let binding = self.fb.call_fn(f, &[self.lang, word, expected, method])[0];
        let zero = self.i64c(0);
        let ok = self.fb.icmp(IntCC::Ne, binding, zero);
        self.guard_or(ok, bail);
        let mut fields = vec![callee, Iv::Word(binding, words), Iv::Num(self.fb.f64const(0.0))];
        for k in 0..g.max_stack as usize {
            let v = if k < spec.params && k + 1 < i.b() { self.read(body, &mut s, i.a() + k + 1)? } else { Iv::Nil };
            if v.unmade() { return None; }
            fields.push(v);
        }
        let record = self.record(spec.of.clone(), fields);
        self.called(&mut s, &i, record)?;
        Self::set(&mut s, r, record)?;
        Self::set(&mut s, r + 1, Iv::Word(method, words))?;
        let end = self.an.insns.get(plan.end).map_or(q.code.len(), |&(pc, _)| pc);
        // Peel the first step. For a single yield the backedge now goes
        // directly to its continuation, with no switch on every turn.
        let mut first = self.region(body, (plan.head, end), Some(plan.head), s, budget);
        if self.stretch.stuck() || first.backs.is_empty() { return None; }
        let at = self.merge(body, std::mem::take(&mut first.backs), Some(plan.head))?;
        let turns = self.looped(body, at, plan.head, end, budget)?;
        if !first.rets.is_empty() || !turns.rets.is_empty() || self.stretch.stuck() { return None; }
        let mut onward = Vec::new();
        for (t, ways) in first.leaves.into_iter().chain(turns.leaves) {
            if t < end { return None; }
            if self.live_at(body, t).contains(r) {
                // Cleanup can be outside the loop. Its call of the close
                // method can publish the receiver, so it needs a real frame.
                for (b, mut state) in ways {
                    self.fb.switch_to_block(b);
                    self.leave_suspended(body, &mut state, t)?;
                }
            } else if body.whole {
                for (b, mut state) in ways {
                    // The next guard resumes after the completed iteration.
                    state.fresh = true;
                    onward.push((t, b, state));
                }
            } else {
                self.leave(body, t, ways);
            }
        }
        Some(onward)
    }

    fn leave_suspended(&mut self, body: &Body<'_, L>, s: &mut State, at: usize) -> Option<Flow> {
        self.point(body, s, at)?;
        let out = self.idle_way(s);
        self.fb.jump(out, &[]);
        Some(Flow::Never)
    }

    /// A step reads only its own iterator. Leave at the exact instruction
    /// before a close, an escape or a call that can observe the suspended frame.
    pub(super) fn consumer_step(&mut self, body: &Body<'_, L>, s: &mut State, at: usize, i: Insn, budget: &mut usize) -> Option<Flow> {
        let plan = self.stretch.suspended.as_ref()?;
        if at == plan.head {
            return self.resume_in_place(body, s, at, i, budget);
        }
        let r = plan.iterator;
        let (used, killed) = analyze::op_use_kill(body.q, &i, s.env.len());
        if [r, r + 1].iter().any(|&r| used.contains(r) || killed.contains(r))
            || !(local::<L>(&i) || matches!(i.op(), Some(Op::PushHandler | Op::PopHandler)))
        {
            return self.leave_suspended(body, s, at);
        }
        self.leaf_step(body, s, at, i, budget)
    }

    fn resume_in_place(&mut self, body: &Body<'_, L>, s: &mut State, at: usize, i: Insn, budget: &mut usize) -> Option<Flow> {
        let plan = self.stretch.suspended.clone()?;
        let parked = body.q.jit.parked_at(plan.call)?;
        let g = parked.body();
        let yields = &plan.yields;
        let test = at + i.len as usize;
        let j = body.q.insn(test)?;
        if j.a() != i.c() { return None; }
        let (more, done) = Self::step_ways(&j, test)?;
        let Iv::Rec(r) = self.read(body, s, i.b())? else { return None };
        let fields = self.stretch.records[r].fields.clone();
        let Iv::Num(pc) = fields[2] else { return None };
        let inner = Body {
            q: g, recv: None, args: Vec::new(), upvals: None, only: None, made: None, func: Some(fields[0]),
            words: None, bail: Cell::new(body.bail.get()), depth: body.depth + 1, own: None,
            whole: false, site: None, ways: None,
        };
        let mut paths = Vec::new();
        let known = self.fb.func.const_bits(pc).map(|w| f64::from_bits(w) as usize);
        if known == Some(0) && parked.spec.receiver.is_some_and(|r| self.live_at(&inner, 0).contains(r)) {
            return None;
        }
        let mut starts = if let Some(start) = known { vec![start] } else { yields.iter().map(|p| p + 1).collect() };
        while let Some(start) = starts.pop() {
            let other = if starts.is_empty() { None } else {
                let expected = self.fb.f64const(start as f64);
                let here = self.fb.fcmp(FloatCC::Eq, pc, expected);
                let (yes, no) = (self.fb.create_block(), self.fb.create_block());
                self.fb.brif(here, yes, &[], no, &[]);
                self.fb.switch_to_block(yes);
                Some(no)
            };
            let mut inside = s.clone();
            inside.env = fields[3..].iter().copied().map(Slot::Val).collect();
            let ends = self.region_from(&inner, (0, g.code.len()), None, inside, budget, Some((start, yields)));
            if self.stretch.stuck() { return None; }
            for (b, _) in ends.rets {
                self.fb.switch_to_block(b);
                let mut finished = self.sequence_end(s.clone(), &i);
                // There must be no observer of the completed iterator. Never
                // describe it at an exit as if it were still at its last yield.
                finished.env[i.b()] = Slot::Unknown;
                paths.push((done, b, finished));
            }
            for (stop, edges) in ends.leaves {
                let y = g.insn(stop)?;
                if y.op() != Some(Op::Yield) { return None; }
                let after = stop + 1;
                let live = self.live_at(&inner, after);
                for (b, mut state) in edges {
                    self.fb.switch_to_block(b);
                    let value = self.read(&inner, &mut state, y.a())?;
                    let mut saved = fields.clone();
                    if known != Some(after) { saved[2] = Iv::Num(self.fb.f64const(after as f64)); }
                    for (k, slot) in saved[3..].iter_mut().enumerate() {
                        *slot = if k == y.a() || !live.contains(k) { Iv::Nil } else { self.read(&inner, &mut state, k)? };
                    }
                    let mut next = s.clone();
                    next.made.push((Iv::Rec(r), Some(self.stretch.like(r, saved))));
                    Self::set(&mut next, i.a(), value)?;
                    Self::set(&mut next, i.c(), Iv::Bool(self.i32c(1)))?;
                    // A consumer guard must see the yield that just happened.
                    next.fresh = true;
                    paths.push((more, self.fb.current_block()?, next));
                }
            }
            if let Some(no) = other { self.fb.switch_to_block(no); }
        }
        Some(Flow::Stepped(paths))
    }
}
