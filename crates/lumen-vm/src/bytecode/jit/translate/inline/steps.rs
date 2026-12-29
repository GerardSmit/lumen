//! Instructions of code entered on words that values do not cover, each run by itself
//! ([`crate::bytecode::jit::steps`]): what it reads is given as words, and what it writes comes back as
//! words. As behind a call, all that is read later has a reference of its own by then.
use super::made::{Lent, On, ROOM_CLASS};
use super::*;
use crate::bytecode::jit::steps::{h_leaf, h_next, h_step, leaf_of, HStep, StepSite, HELD, THREW};
use crate::bytecode::jit::words::{h_thrown, HThrown, MOST_ARGS};
use crate::bytecode::Insn;

/// The references a way has of its own around what may run any code, at most.
pub(super) const MOST_KEPT: usize = 48;

/// What an instruction that runs by itself reads and writes.
struct Parts {
    reads: analyze::RegSet,
    writes: analyze::RegSet,
    /// The registers read behind it, on any way.
    after: analyze::RegSet,
    ways: analyze::Succs,
}

/// Whether the instruction `i` at `at` of `q` can run without its being evaluated: a call on words, of
/// whatever function.
pub(super) fn runs_alone<L: Lang>(q: &Frozen<L>, at: usize, i: &Insn) -> bool {
    match i.op() {
        Some(Op::Call) => (1..=MOST_ARGS + 1).contains(&i.b()) && (1..=2).contains(&i.c()),
        _ => crate::bytecode::jit::steps::steps(q, at, i),
    }
}

/// Whether it can stand in all of a function that is entered on words, as far as it alone tells.
pub(super) fn fits_alone<L: Lang>(q: &Frozen<L>, at: usize, i: &Insn) -> bool {
    matches!(i.op(), Some(Op::PushHandler | Op::PopHandler)) || runs_alone(q, at, i)
}

/// Whether the leaf of `i` alone may run it: one that writes nothing the code may have read.
pub(super) fn is_leaf<L: Lang>(i: &Insn) -> bool {
    L::jit_leaf_writes(i).is_some() && leaf_of::<L>(i).is_some()
}

impl<L: Lang> Tr<'_, '_, L> {
    /// Have the instruction `i` at `at` of `body`, all of a function entered on words, run without its being
    /// evaluated.
    pub(super) fn by_itself(&mut self, body: &Body<'_, L>, s: &mut State, at: usize, i: &Insn) -> Option<Flow> {
        if i.op() != Some(Op::Call) {
            return self.step_out(body, s, at, i);
        }
        let a = i.a();
        let callee = self.read(body, s, a)?;
        let args = (1..i.b()).map(|k| self.read(body, s, a + k)).collect::<Option<Vec<_>>>()?;
        let recv = if L::CALL_RECEIVER && a > 0 { Some(self.read(body, s, a - 1)?) } else { None };
        self.call_words(body, s, words::Call { at, i: *i, to: None, callee, sure: false, passes: body.q.may_pass(at), recv, args })
    }

    /// Have every place that what comes may write, and that is read later in the registers `live` of
    /// `body`, by the functions it runs for or as one of `more`, be the value it has now. What the functions
    /// that run captured stays where it is.
    pub(super) fn leave_places(&mut self, body: &Body<'_, L>, s: &mut State, live: analyze::RegSet, on: On, more: &[Iv]) -> Option<()> {
        let (words, bail) = (Self::words()?, body.bail.get());
        let mut captured = vec![self.upvals];
        let mut b = body;
        loop {
            captured.extend(b.upvals);
            let Some(site) = &b.site else { break };
            b = site.up;
        }
        for v in self.read_later(body, s, live, on, more)? {
            if matches!(v, Iv::Mem(p, _) if !captured.contains(&p)) {
                let w = self.word_of(v, words, bail)?;
                s.made.push((v, Some(Iv::Word(w, words))));
            }
        }
        Some(())
    }

    /// Have the code ready in state `s` of `body` for what may run any code and gets the words of
    /// `operands`, which it gives. What is read later, in the registers `live` or by the functions around
    /// `body`, then has a reference of the code's own where only a place keeps it, and so have the operands
    /// with `hold`. What is not read has none. No store is pending.
    pub(super) fn ready_for_any(&mut self, body: &Body<'_, L>, s: &mut State, live: analyze::RegSet, on: On, operands: &[Iv], hold: bool) -> Option<Vec<V>> {
        let (words, bail) = (Self::words()?, body.bail.get());
        let floor = self.stretch.floor.min(s.owed.len());
        // Until it runs the interpreter may go on before it, which takes all that is there: only where nothing
        // goes before that does it do to keep less.
        let on = if matches!(on, On::Here) || !s.writes.is_empty() {
            On::Here
        } else {
            let here = self.read_later(body, s, live, On::Here, operands)?;
            if s.owed[floor..].iter().all(|o| here.iter().any(|v| v.word() == Some(o.0))) { on } else { On::Here }
        };
        let all_stay = !matches!(on, On::Here);
        self.leave_places(body, s, live, on, operands)?;
        let mut lent = Lent::default();
        for &v in operands {
            self.lend(s, v, words, bail, &mut lent)?;
        }
        let held = if hold { operands } else { &[] };
        // What only a place keeps, and its handle: no guard comes once something is made.
        let mut lost: Vec<(V, (V, V))> = Vec::new();
        for w in self.read_later(body, s, live, on, held)?.iter().filter_map(|v| v.word()) {
            if !self.stays(s, w) && !lost.iter().any(|x| x.0 == w) {
                lost.push((w, self.handle_in(words, w, bail)?));
            }
        }
        let mut way = Some(bail);
        let given = operands.iter().map(|&v| self.exist(s, v, words, &lent, &mut way)).collect::<Option<Vec<_>>>()?;
        let later = self.read_later(body, s, live, on, held)?;
        // An object that was made with the one it is in is kept by that alone.
        for w in later.iter().filter_map(|v| v.word()) {
            if !self.stays(s, w) && !lost.iter().any(|x| x.0 == w) {
                let counted = self.word_holds_handle(words.layout, w)?;
                lost.push((w, (counted, self.handle_of_word(&words.layout, w))));
            }
        }
        let is_read = |w: V| all_stay || given.contains(&w) || later.iter().any(|v| v.word() == Some(w));
        let keep: Vec<(V, (V, V))> = lost.into_iter().filter(|x| later.iter().any(|v| v.word() == Some(x.0))).collect();
        let (stay, mut gone): (Vec<_>, Vec<_>) = s.owed.split_off(floor).into_iter().partition(|o| is_read(o.0));
        s.owed.extend(stay);
        // An operand may be what another word is, or in what that is: then it goes only with what comes next.
        let kept = |w: V| self.stays(s, w) || keep.iter().any(|x| x.0 == w);
        if !given.iter().all(|&w| kept(w)) {
            s.owed.append(&mut gone);
        }
        if s.owed.len() + keep.len() > MOST_KEPT {
            crate::bytecode::jit::log_with(|| format!("{}: too many values are kept for what comes at {}", self.p.name, self.stretch.step));
            return None;
        }
        // No guard past here goes back before what comes.
        self.commit(&std::mem::take(&mut s.writes))?;
        for &(_, (counted, handle)) in &keep {
            self.retain(counted, handle);
        }
        s.owed.extend(keep.into_iter().map(|x| (x.0, words)));
        self.give_up(&gone);
        Some(given)
    }

    fn parts_of(&mut self, body: &Body<'_, L>, at: usize, i: &Insn, n: usize) -> Option<Parts> {
        let (reads, kills) = analyze::op_use_kill(body.q, i, n);
        let mut writes = analyze::RegSet::default();
        for (first, count) in super::super::facts::written::<L>(i)? {
            writes.range(first, first.saturating_add(count).min(n));
        }
        let ways = analyze::flow(body.q, at, i).0;
        if ways.iter().any(|&t| t <= at) {
            return None;
        }
        let on = if i.op().is_none() && L::ext_raises(i) { &[][..] } else { &ways[..] };
        let after = on.iter().fold(analyze::RegSet::default(), |all, &t| all.union(&self.live_at(body, t)));
        // One that it may leave as it is keeps what it had.
        let reads = reads.union(&writes.minus(&kills).intersect(&after));
        Some(Parts { reads, writes, after, ways })
    }

    /// The site of the instruction at `at` of `body`, and where the words are that it gets, `given`, and
    /// then gives: those of which registers.
    fn step_site(&mut self, body: &Body<'_, L>, at: usize, i: &Insn, p: &Parts, given: &[V]) -> (V, V, Vec<usize>) {
        let list = |set: &analyze::RegSet| set.iter().map(|r| r as u8).collect();
        let gives = p.writes.intersect(&p.after);
        let site = Rc::new(StepSite {
            of: body.q.at().cast(),
            pc: at as u32,
            leaf: leaf_of::<L>(i),
            reads: list(&p.reads),
            gives: list(&gives),
            clears: list(&p.reads.union(&p.writes)),
            next: [i.a(), i.c(), i.b() + 1].map(|r| gives.iter().position(|g| g == r).map(|k| k as u8)),
        });
        let gives: Vec<usize> = gives.iter().collect();
        let to = self.leave_given(given, gives.len());
        let at = self.ptrc(Rc::as_ptr(&site) as i64);
        self.pins.push(site);
        (at, to, gives)
    }

    /// The registers `gives` have the words at `from`, with a reference of the code's own.
    fn take_given(&mut self, s: &mut State, p: &Parts, from: V, gives: &[usize]) -> Option<()> {
        let words = Self::words()?;
        if s.owed.len() + gives.len() > MOST_KEPT {
            return None;
        }
        for r in p.writes.iter() {
            *s.env.get_mut(r)? = Slot::Unknown;
        }
        for (k, &r) in gives.iter().enumerate() {
            let w = self.fb.load_with(MemKind::I64, from, 8 * k as i32, MemFlags::new(ROOM_CLASS));
            s.owed.push((w, words));
            Self::set(s, r, Iv::Word(w, words))?;
        }
        s.fresh = true;
        Some(())
    }

    /// Have the instruction `i` at `at` of `body`, all of a function entered on words, run by itself.
    fn step_out(&mut self, body: &Body<'_, L>, s: &mut State, at: usize, i: &Insn) -> Option<Flow> {
        if !self.may_call(body) || !self.takes() {
            return None;
        }
        let p = self.parts_of(body, at, i, s.env.len())?;
        let operands = p.reads.iter().map(|r| self.read(body, s, r)).collect::<Option<Vec<_>>>()?;
        // What a handler here gets to is made of the registers as they are now.
        let hold = !s.handlers.is_empty();
        let mut live = p.after.minus(&p.writes);
        if hold {
            live = live.union(&self.live_at(body, at));
        }
        let given = self.ready_for_any(body, s, live, On::Here, &operands, hold)?;
        self.point(body, s, at)?;
        let bail = self.bail(body, s);
        body.bail.set(bail);
        let (site, room, gives) = self.step_site(body, at, i, &p, &given);
        let next = i.op() == Some(Op::IterNext) && p.reads.iter().eq([i.b(), i.b() + 1]);
        let step = if next { h_next::<L> } else { h_step::<L> } as HStep<L>;
        let f = self.helper(step as usize, &[PTR, PTR, PTR], Some(Type::I32));
        let how = self.fb.call_fn(f, &[self.frame, site, room])[0];
        let (on, other, thrown) = (self.fb.create_block(), self.fb.create_block(), self.fb.create_block());
        let jumps = p.ways.len() > 1;
        let odd = if jumps {
            let one = self.i32c(1);
            let past = self.fb.binary(BinaryOp::Isub, how, one);
            let two = self.i32c(2);
            self.fb.icmp(IntCC::Ult, past, two)
        } else {
            let zero = self.i32c(0);
            self.fb.icmp(IntCC::Ne, how, zero)
        };
        self.fb.brif(odd, other, &[], on, &[]);
        self.fb.switch_to_block(other);
        self.fb.mark_cold();
        let threw = self.i32c(THREW.into());
        let threw = self.fb.icmp(IntCC::Eq, how, threw);
        let idle = self.idle_way(s);
        self.fb.brif(threw, thrown, &[], idle, &[]);
        self.fb.switch_to_block(thrown);
        self.fb.mark_cold();
        self.leave_thrown(s, self.frame)?;
        self.fb.switch_to_block(on);
        self.on_words.calls = true;
        s.reads.clear();
        if L::ext_raises(i) {
            self.fb.jump(bail, &[]);
            return Some(Flow::Never);
        }
        self.take_given(s, &p, room, &gives)?;
        if !jumps {
            return Some(Flow::Next);
        }
        let held = self.i32c(HELD.into());
        let held = self.fb.icmp(IntCC::Eq, how, held);
        let next = at + i.len as usize;
        let target = p.ways.iter().copied().find(|&t| t != next)?;
        let negate = match i.op() {
            Some(op) => op == Op::JumpIfNot || op != Op::JumpIf && i.aux & CMP_NEGATE != 0,
            None => false,
        };
        Some(Flow::Branch(held, negate, target))
    }

    /// Have the instruction `i` at `at` of `body` run by its leaf alone, one that writes nothing the code
    /// may have read. Where that declines, the interpreter goes on.
    pub(super) fn leaf_out(&mut self, body: &Body<'_, L>, s: &mut State, at: usize, i: &Insn) -> Option<Flow> {
        let classes = L::jit_leaf_writes(i)?;
        if !self.may_call(body) || self.stretch.wide() || leaf_of::<L>(i).is_none() || !self.takes() {
            return None;
        }
        let words = Self::words()?;
        let p = self.parts_of(body, at, i, s.env.len())?;
        if p.ways.len() != 1 {
            return None;
        }
        let operands = p.reads.iter().map(|r| self.read(body, s, r)).collect::<Option<Vec<_>>>()?;
        let (mut bail, mut lent) = (body.bail.get(), Lent::default());
        for &v in &operands {
            self.lend(s, v, words, bail, &mut lent)?;
        }
        let mut way = Some(bail);
        let given = operands.iter().map(|&v| self.exist(s, v, words, &lent, &mut way)).collect::<Option<Vec<_>>>()?;
        // It may read what was stored.
        if way.is_none() || !s.writes.is_empty() {
            bail = self.flush(body, s, at)?;
        }
        let (site, room, gives) = self.step_site(body, at, i, &p, &given);
        let f = self.helper(h_leaf::<L> as HStep<L> as usize, &[PTR, PTR, PTR], Some(Type::I32));
        let writes = classes.iter().fold(AliasSet::of(ROOM_CLASS), |set, &class| set.with(class));
        let how = self.fb.call_fn_with(f, &[self.frame, site, room], CallEffects::writes(writes))[0];
        let zero = self.i32c(0);
        let ran = self.fb.icmp(IntCC::Eq, how, zero);
        self.guard_or(ran, bail);
        self.take_given(s, &p, room, &gives)?;
        Some(Flow::Next)
    }

    /// Go on where what ran at the point of `s` threw what the native frame `from` has.
    pub(super) fn leave_thrown(&mut self, s: &State, from: V) -> Option<()> {
        if !self.on_words.entered || !s.handlers.is_empty() {
            let away = self.thrown_way(s)?;
            self.fb.jump(away, &[from]);
            return Some(());
        }
        let owed: Vec<V> = s.owed.iter().map(|o| o.0).collect();
        let left = self.leave_given(&owed, 0);
        let count = self.i32c(owed.len() as i64);
        let f = self.helper(h_thrown::<L> as HThrown<L> as usize, &[PTR, PTR, PTR, Type::I32], None);
        self.fb.call_fn(f, &[self.frame, from, left, count]);
        let hole = self.i64c(Self::words()?.layout.hole as i64);
        self.fb.ret(&[hole]);
        Some(())
    }
}
