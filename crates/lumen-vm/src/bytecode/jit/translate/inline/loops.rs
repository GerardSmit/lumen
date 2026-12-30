//! Loops of callees run in place. The header of one is a block whose parameters are what the loop
//! changes: registers, cells and the fields of objects that were not made. What those are, and in
//! which form, is known once an iteration was evaluated, so a loop is evaluated until what the ways
//! back to its header give is what the header takes.
//!
//! In a loop that makes calls or stores objects, what is read before may lose the place that keeps it.
//! There the code has a reference of its own to each value that a turn or what follows the loop reads,
//! of the header's parameters one that every way back gives anew, and a turn gives back all others.
//!
//! An object, cell or function that a turn makes, or that one puts another in the place of, is made
//! before the loop. Not so where only one register has the object, and gets another of the same fields: the loop
//! has one object there then, whose fields change.
use super::made::{Lent, On};
use super::*;
use crate::bytecode::jit::translate::{INNER_BUDGET, WORDS_BUDGET};
use crate::bytecode::ticks::PERIOD;
use crate::bytecode::jit::words::{h_call_goes_on, HCallGoesOn};

/// Evaluations of a loop at most.
const TRIES: usize = 10;
/// Turns of a loop at most that are evaluated one after another.
const EACH: usize = 8;

/// The ways out of a part of a body: those that return, those to instructions past it, and those back
/// to its start.
#[derive(Default)]
pub(super) struct Ends {
    pub(super) rets: Vec<(Block, State)>,
    pub(super) leaves: BTreeMap<usize, Vec<(Block, State)>>,
    pub(super) backs: Vec<(Block, State)>,
}

/// What a loop may change.
#[derive(Clone, Copy, PartialEq)]
enum Place {
    /// As [`State::at`] numbers them.
    Slot(usize),
    /// The unmade object before the loop, and which field.
    Field(usize, usize),
}

#[derive(Clone, Copy, PartialEq)]
enum Form {
    Num,
    Bool,
    Word,
}

struct Carried {
    place: Place,
    form: Form,
    /// It was taken for a number and is not always one.
    mixed: bool,
    /// The tags of the words that a turn was found to give, besides those that come into the loop.
    tags: u64,
}

impl Carried {
    fn first(place: Place, v: Iv) -> Carried {
        let form = match v {
            Iv::Num(_) => Form::Num,
            Iv::Bool(_) => Form::Bool,
            _ => Form::Word,
        };
        Carried { place, form, mixed: false, tags: 0 }
    }
}

/// The loops of `q`, each by its first pc and where its code ends ([`analyze::end_of`]); `None` when one is
/// entered anywhere else.
pub(super) fn loops_of<L: Lang>(q: &Frozen<L>) -> Option<Vec<(usize, usize)>> {
    if q.apart {
        return None;
    }
    let mut loops: Vec<(usize, usize)> = Vec::new();
    for (pc, i) in q.insns().filter(|(_, i)| i.op() == Some(Op::JumpBack)) {
        let h = i.target(pc).filter(|&t| t <= pc)?;
        match loops.iter_mut().find(|l| l.0 == h) {
            Some(l) => l.1 = pc,
            None => loops.push((h, pc)),
        }
    }
    if loops.is_empty() {
        return Some(loops);
    }
    let ends: Vec<_> = loops.iter().map(|&l| analyze::end_of(l, &loops)).collect();
    for (l, last) in loops.iter_mut().zip(ends) {
        l.1 = last + q.insn(last)?.len as usize;
    }
    for (pc, i) in q.insns() {
        let into = |t: usize| loops.iter().any(|&(h, end)| h < t && t < end && !(h..end).contains(&pc));
        if analyze::flow(q, pc, &i).0.into_iter().any(into) {
            return None;
        }
    }
    Some(loops)
}

/// Code words that a call runs at least when what is known around it no longer matters to it.
const LONG: f32 = 2048.0;
/// Turns that a loop is taken to have which was not seen to have few.
const MANY: f32 = 16.0;

/// Whether a call of `q` most likely takes so long, in its loops and those of what it calls, that it gains
/// nothing from being part of the code around it, which would only take longer to compile, once for each
/// such call. A function that calls what it is given does gain, and one that [computes with](computes_with) it
/// may.
pub(super) fn runs_long<L: Lang>(q: &Frozen<L>) -> bool {
    work(q, 3).is_some_and(|words| words >= LONG)
}

/// Whether a loop of `q` computes with what a call gives it in register `r`. Where that is a constant, what the
/// loop does is known better in place, however long it runs.
pub(super) fn computes_with<L: Lang>(q: &Frozen<L>, r: usize) -> bool {
    let Some(loops) = loops_of(q).filter(|all| !all.is_empty()) else { return false };
    let mut seen = vec![false; q.code.len()];
    let mut work = vec![0];
    while let Some(at) = work.pop() {
        let Some(i) = q.insn(at).filter(|_| !std::mem::replace(&mut seen[at], true)) else { continue };
        let arith = i.op().is_some_and(|op| ArithOp::of(op).is_some());
        if arith && loops.iter().any(|&(h, end)| (h..end).contains(&at)) && analyze::uses(q, &i, q.max_stack as usize).contains(r) {
            return true;
        }
        let kept = super::super::facts::written::<L>(&i).is_some_and(|all| !all.iter().any(|&(first, n)| (first..first.saturating_add(n)).contains(&r)));
        if kept {
            work.extend(analyze::flow(q, at, &i).0.into_iter().filter(|&t| t < seen.len()));
        }
    }
    false
}

/// About how many code words a call of `q` runs, with those of what it calls, `deep` calls deep; `None` when
/// it is not known what that is.
fn work<L: Lang>(q: &Frozen<L>, deep: usize) -> Option<f32> {
    let loops = loops_of(q)?;
    let insns: Vec<_> = q.insns().collect();
    let turns = |&(h, end): &(usize, usize)| {
        let body = &insns[insns.partition_point(|i| i.0 < h)..insns.partition_point(|i| i.0 < end)];
        match q.jit.few_trips(body) {
            _ if q.jit.idle(body) => 1.0,
            Some((_, n)) if n != 0 => f32::from(n),
            Some(_) => MANY / 4.0,
            None => MANY,
        }
    };
    let loops: Vec<_> = loops.iter().map(|l| (l.0..l.1, turns(l))).collect();
    let mut runs = vec![0f32; q.code.len() + 1];
    runs[0] = 1.0;
    let mut all = 0.0;
    for &(at, i) in &insns {
        runs[at] *= loops.iter().find(|(l, _)| l.start == at).map_or(1.0, |l| l.1);
        let n = runs[at];
        if n == 0.0 {
            continue;
        }
        all += n * f32::from(i.len);
        if i.op() == Some(Op::Call) && q.jit.math_at(at).is_none() {
            match q.jit.native_at(at) {
                Some(site) if matches!(site.what, NativeUse::Each(_) | NativeUse::Body(_)) => return None,
                Some(_) => {}
                None => {
                    let r = q.jit.callee_at(at)?;
                    if deep > 0 && !std::ptr::eq(r, q) {
                        all += n * work(r, deep - 1)?;
                    }
                }
            }
        }
        let jumped = q.jit.jumped(at, i);
        for t in analyze::flow(q, at, &i).0.into_iter().filter(|&t| t > at) {
            let mut left = loops.iter().filter(|(l, _)| l.contains(&at) && !l.contains(&t)).map(|l| l.1).peekable();
            let share = match jumped {
                _ if left.peek().is_some() => 1.0 / left.product::<f32>(),
                Some(j) => if i.target(at) == Some(t) { j } else { 1.0 - j },
                None => 1.0,
            };
            if let Some(to) = runs.get_mut(t) {
                *to += n * share;
            }
        }
    }
    Some(all)
}

impl<L: Lang> Tr<'_, '_, L> {
    /// Evaluate the loop `h..end` of `body` from `s`, the state before it, turn after turn, where what is
    /// known decides whether there is another: over the elements of a list that was not made, for one.
    fn each_turn(&mut self, body: &Body<'_, L>, s: &State, h: usize, end: usize, budget: &mut usize) -> Option<Ends> {
        let of = (std::ptr::from_ref(body.q).cast::<u8>(), h);
        if self.stretch.suspended.is_some() || self.stretch.open.contains(&of) {
            return None;
        }
        let (mark, kept, left, bail) = (self.fb.mark(), self.stretch.kept(), *budget, body.bail.get());
        let (mut all, mut at) = (Ends::default(), Some(s.clone()));
        for turn in 0..=EACH {
            let words = if turn == 0 { 0 } else { end - h };
            let (Some(s), true) = (at.take(), turn < EACH && *budget >= words) else { break };
            *budget -= words;
            self.stretch.deciding = true;
            let ends = self.region(body, (h, end), Some(h), s, budget);
            if self.stretch.undecided || self.stretch.stuck() {
                break;
            }
            all.rets.extend(ends.rets);
            for (t, ways) in ends.leaves {
                all.leaves.entry(t).or_default().extend(ways);
            }
            if ends.backs.is_empty() {
                return Some(all);
            }
            at = self.merge(body, ends.backs, Some(h));
        }
        self.stretch.undecided = false;
        self.stretch.unstick();
        self.stretch.open.push(of);
        self.fb.abandon(mark);
        self.stretch.back_to(kept);
        body.bail.set(bail);
        *budget = left;
        None
    }

    /// Evaluate the loop `h..end` of `body` from `s`, the state before it; `None` when it does not
    /// evaluate.
    pub(super) fn looped(&mut self, body: &Body<'_, L>, mut s: State, h: usize, end: usize, budget: &mut usize) -> Option<Ends> {
        if let Some(ends) = self.each_turn(body, &s, h, end, budget) {
            return Some(ends);
        }
        s.renew();
        if !s.writes.is_empty() {
            self.flush(body, &mut s, h)?;
        }
        // An iteration may write what one before it read.
        s.reads.clear();
        let live = self.live_at(body, h);
        let mut written = analyze::RegSet::default();
        for (_, i) in body.q.insns().skip_while(|(pc, _)| *pc < h).take_while(|(pc, _)| *pc < end) {
            written = written.union(&analyze::kills(body.q, &i, s.env.len()));
        }
        for r in 0..s.env.len() {
            s.env[r] = if live.contains(r) { Slot::Val(self.read(body, &mut s, r)?) } else { Slot::Unknown };
        }
        let changes = |s: &State, carried: &mut Vec<Carried>| {
            for (r, slot) in s.env.iter().enumerate().filter(|&(r, _)| written.contains(r)) {
                let known = carried.iter().any(|c| c.place == Place::Slot(r));
                if let Slot::Val(v) = slot {
                    if !known && !v.unmade() {
                        carried.push(Carried::first(Place::Slot(r), *v));
                    }
                }
            }
        };
        let mut carried = Vec::new();
        changes(&s, &mut carried);
        let (around, floor) = (std::mem::replace(&mut self.stretch.giving, false), self.stretch.floor);
        let mut ends = None;
        for _ in 0..TRIES {
            let mark = self.fb.mark();
            let left = *budget;
            let kept = self.stretch.kept();
            let mut make = Vec::new();
            let turned = self.turn(body, &s, h, end, &mut carried, &mut make, budget);
            self.stretch.floor = floor;
            if std::mem::take(&mut self.stretch.wants) {
                if self.stretch.turning != 0 && !around {
                    // So has the loop around it.
                    self.stretch.wants = true;
                    break;
                }
                self.stretch.giving = true;
                self.stretch.unstick();
            } else {
                match turned {
                    Some(None) => {}
                    Some(done) => {
                        ends = done;
                        break;
                    }
                    None => break,
                }
            }
            self.fb.abandon(mark);
            self.stretch.back_to(kept);
            *budget = left;
            if !make.is_empty() {
                let giving = std::mem::replace(&mut self.stretch.giving, around);
                let made = self.make_before(body, &mut s, h, &make);
                self.stretch.giving = giving;
                if made.is_none() {
                    break;
                }
                carried.retain(|c| self.carried_value(&s, c.place).is_some());
                changes(&s, &mut carried);
            }
        }
        self.stretch.giving = around;
        ends
    }

    /// Have the unmade things `all` exist before the loop at `h` of `body`, in state `s`.
    fn make_before(&mut self, body: &Body<'_, L>, s: &mut State, h: usize, all: &[Iv]) -> Option<()> {
        if !body.resumes() || !self.takes() {
            return None;
        }
        let (words, bail) = (Self::words()?, self.bail(body, s));
        let mut lent = Lent::default();
        for &v in all {
            self.lend(s, v, words, bail, &mut lent)?;
        }
        let mut way = Some(bail);
        for &v in all {
            self.exist(s, v, words, &lent, &mut way)?;
        }
        s.renew();
        self.point(body, s, h)
    }

    /// Evaluate the loop of [`Tr::looped`] with a header that takes `carried`. When the ways back to
    /// it have something else to give, only `carried` is brought up to date, and `make` gets what has to be
    /// made before: `Some(None)`.
    #[allow(clippy::too_many_arguments)]
    fn turn(
        &mut self, body: &Body<'_, L>, s: &State, h: usize, end: usize, carried: &mut Vec<Carried>, make: &mut Vec<Iv>, budget: &mut usize,
    ) -> Option<Option<Ends>> {
        let head = self.fb.create_block();
        self.fb.head_block(head);
        let bail = self.bail(body, s);
        let mut args = Vec::with_capacity(carried.len() + 1);
        let mut at = s.clone();
        // The unmade objects the loop changes, and what they are in it.
        let mut changed: Vec<(usize, Vec<Iv>)> = Vec::new();
        // The parameters that are words, and what comes in for them.
        let mut words: Vec<(V, V)> = Vec::new();
        // The tags they are taken to have, by what is carried.
        let mut kinds: Vec<Option<(V, u64)>> = vec![None; carried.len()];
        for (k, c) in carried.iter().enumerate() {
            let given = self.carried_value(s, c.place)?;
            let tags = self.fb.current_block().and_then(|b| self.tags_at(given, b)).filter(|_| c.tags != u64::MAX);
            let given = self.formed(given, c.form, bail)?;
            args.push(given);
            let v = match c.form {
                Form::Num => Iv::Num(self.fb.append_block_param(head, Type::F64)),
                Form::Bool => Iv::Bool(self.fb.append_block_param(head, Type::I32)),
                Form::Word => {
                    let w = self.fb.append_block_param(head, Type::I64);
                    words.push((w, given));
                    kinds[k] = tags.map(|tags| (w, tags | c.tags));
                    Iv::Word(w, Self::words()?)
                }
            };
            match c.place {
                Place::Slot(k) => match k.checked_sub(at.env.len()) {
                    None => at.env[k] = Slot::Val(v),
                    Some(k) => at.cells[k] = Slot::Val(v),
                },
                Place::Field(r, k) => {
                    if !changed.iter().any(|(of, _)| *of == r) {
                        changed.push((r, self.stretch.records[r].fields.clone()));
                    }
                    changed.iter_mut().find(|(of, _)| *of == r)?.1[k] = v;
                }
            }
        }
        // A function without a loop has no budget of its own.
        let turns = (L::SAFEPOINTS && !self.metered && self.budget.is_none()).then(|| {
            args.push(self.i64c(INNER_BUDGET));
            self.fb.append_block_param(head, Type::I64)
        });
        let mut inside: Vec<(usize, usize)> = Vec::with_capacity(changed.len());
        for (r, fields) in changed {
            let v = self.stretch.like(r, fields);
            if let Iv::Rec(x) = v {
                inside.push((r, x));
            }
            at.made.push((Iv::Rec(r), Some(v)));
        }
        at.renew();
        let giving = self.stretch.giving;
        let kept = if giving { self.keep(body, &mut at, h, &words, bail)? } else { 0 };
        self.stretch.floor = if giving { kept } else { at.owed.len() };
        self.fb.jump(head, &args);
        self.fb.switch_to_block(head);
        kinds.iter().flatten().for_each(|&(w, tags)| self.learn_tags(w, tags));
        // How many they are for one caller says nothing about another.
        if L::BRANCH_FEEDBACK {
            let insns: Vec<_> = body.q.insns().skip_while(|i| i.0 < h).take_while(|i| i.0 < end).collect();
            if body.q.jit.few_trips(&insns).is_some_and(|x| x.0) {
                self.fb.mark_few_trips(0);
            } else if body.q.jit.many_trips(&insns) {
                self.fb.mark_many_trips();
            }
        }
        if body.resumes() {
            self.point(body, &mut at, h)?;
        }
        let (turns, run) = self.turn_poll(&at, turns);
        self.stretch.turning += 1;
        let before = *budget;
        let mut ends = self.region(body, (h, end), Some(h), at.clone(), budget);
        self.stretch.turning -= 1;
        if self.stretch.stuck() {
            return None;
        }
        if let Some(run) = run {
            self.fb.set_unique(run, (before - *budget).max(1) as i64);
        }
        let mut backs = std::mem::take(&mut ends.backs);
        for (at_end, b) in &mut backs {
            self.fb.switch_to_block(*at_end);
            b.renew();
            if b.handlers != at.handlers || b.popped != at.popped || (!body.resumes() && (b.fresh || !b.writes.is_empty())) {
                return None;
            }
        }
        self.follow(body, &at, h, &mut backs);
        if self.differs(body, s, &at, h, &backs, &inside, carried, make)? {
            return Some(None);
        }
        let mut other = false;
        for (c, kind) in carried.iter_mut().zip(&kinds) {
            let Some((_, tags)) = *kind else { continue };
            for (b, e) in &backs {
                let given = self.carried_value(e, c.place).and_then(|v| self.tags_at(v, *b)).unwrap_or(u64::MAX);
                if given & !tags != 0 {
                    c.tags |= given;
                    other = true;
                }
            }
        }
        if other {
            return Some(None);
        }
        for (b, mut e) in backs {
            self.fb.switch_to_block(b);
            if e.fresh {
                self.point(body, &mut e, h)?;
            }
            let bail = self.bail(body, &e);
            let given = carried.iter().map(|c| self.carried_value(&e, c.place)).collect::<Option<Vec<_>>>()?;
            let mut args = Vec::with_capacity(carried.len() + 1);
            let mut lent = Lent::default();
            for (c, &v) in carried.iter().zip(&given) {
                args.push(if v.unmade() {
                    self.lend(&e, v, Self::words()?, bail, &mut lent)?;
                    None
                } else {
                    Some(self.formed(v, c.form, bail)?)
                });
            }
            let mut counts = Vec::new();
            for (w, _) in args.iter().zip(&*carried).filter(|(_, c)| giving && c.form == Form::Word) {
                let Some(w) = *w else { continue };
                match e.owed[kept..].iter().position(|o| o.0 == w) {
                    Some(k) => drop(e.owed.remove(kept + k)),
                    None => counts.push(self.handle_in(Self::words()?, w, bail)?),
                }
            }
            if giving && e.writes.is_empty() {
                lent.find_last(self, &e, &given, &e.owed[kept..]);
            }
            let mut way = Some(bail);
            for (arg, v) in args.iter_mut().zip(given).filter(|(arg, _)| arg.is_none()) {
                let w = self.exist(&mut e, v, Self::words()?, &lent, &mut way)?;
                *arg = Some(w);
                match e.owed[kept..].iter().position(|o| o.0 == w) {
                    Some(k) => drop(e.owed.remove(kept + k)),
                    None => counts.push(self.handle_in(Self::words()?, w, bail)?),
                }
            }
            let mut args = args.into_iter().collect::<Option<Vec<_>>>()?;
            args.extend(turns);
            self.commit(&e.writes)?;
            for (counted, handle) in counts {
                self.retain(counted, handle);
            }
            if giving {
                self.give_up(&e.owed[kept..]);
            }
            self.fb.jump(head, &args);
        }
        Some(Some(ends))
    }

    /// Give the code a reference of its own to what is read in the loop at `h` or later, in the state
    /// `at` before its header, and one for each of its parameters `params`, which come with what is given
    /// for them. How many the code has for as long as the loop runs: those of the parameters are behind.
    fn keep(&mut self, body: &Body<'_, L>, at: &mut State, h: usize, params: &[(V, V)], bail: Block) -> Option<usize> {
        let words = Self::words()?;
        let mut held = Vec::new();
        let live = self.live_at(body, h);
        for v in self.read_later(body, at, live, On::Here, &[])? {
            let w = match v {
                Iv::Word(w, _) if params.iter().any(|p| p.0 == w) || self.stays(at, w) => continue,
                Iv::Word(w, _) => w,
                Iv::Mem(p, _) if self.is_variable(p) => {
                    let w = self.word_of(v, words, bail)?;
                    at.made.push((v, Some(Iv::Word(w, words))));
                    w
                }
                _ => continue,
            };
            held.push(w);
        }
        at.renew();
        let counts = held.iter().chain(params.iter().map(|p| &p.1)).map(|&w| self.handle_in(words, w, bail)).collect::<Option<Vec<_>>>()?;
        for (counted, handle) in counts {
            self.retain(counted, handle);
        }
        at.owed.extend(held.into_iter().map(|w| (w, words)));
        let kept = at.owed.len();
        at.owed.extend(params.iter().map(|p| (p.0, words)));
        Some(kept)
    }

    /// Where a register has an unmade object in the state `at` of the header at `h`, and on the ways `backs` to it
    /// another one with the same fields, have the first one be what became the second, if nobody can tell: no other
    /// place has either of them.
    fn follow(&mut self, body: &Body<'_, L>, at: &State, h: usize, backs: &mut [(Block, State)]) {
        let live = self.live_at(body, h);
        for r in (0..at.env.len()).filter(|&r| live.contains(r)) {
            let Slot::Val(v) = at.env[r] else { continue };
            let Some(v @ Iv::Rec(x)) = at.now(v) else { continue };
            let mut now = Vec::with_capacity(backs.len());
            for (_, b) in backs.iter() {
                let Some(Slot::Val(w)) = b.env.get(r).copied() else { break };
                let Some(w @ Iv::Rec(y)) = b.now(w) else { break };
                if b.now(v).is_some_and(|v| v.same(w)) {
                    now.push(None);
                    continue;
                }
                if !self.stretch.one_kind(x, y) {
                    break;
                }
                let places = self.places(body, b, &live, On::Here, &[]);
                let mut then = State { made: b.made.clone(), ..State::new(0) };
                then.made.retain(|(of, _)| !of.same(v));
                then.made.push((v, Some(w)));
                let same = |x: Option<Iv>, y: Option<Iv>| match (x, y) {
                    (Some(x), Some(y)) => x.same(y),
                    (x, y) => x.is_none() && y.is_none(),
                };
                let other = places.iter().any(|&p| !same(b.now(p), then.now(p)));
                if other || places.iter().filter(|&&p| b.now(p).is_some_and(|p| p.same(w))).count() != 1 {
                    break;
                }
                now.push(Some(then.made));
            }
            if now.len() == backs.len() {
                for ((_, b), made) in backs.iter_mut().zip(now) {
                    if let Some(made) = made {
                        b.made = made;
                    }
                }
            }
        }
    }

    /// Whether `backs`, the states before the jumps back to the header, which had the state `at`, need
    /// other parameters than `carried`, which then has them, or things to be made before the loop, which
    /// `make` gets.
    #[allow(clippy::too_many_arguments)]
    fn differs(
        &mut self, body: &Body<'_, L>, s: &State, at: &State, h: usize, backs: &[(Block, State)], inside: &[(usize, usize)],
        carried: &mut Vec<Carried>, make: &mut Vec<Iv>,
    ) -> Option<bool> {
        if backs.is_empty() {
            return Some(false);
        }
        let (live, wide, mut differs) = (self.live_at(body, h), self.stretch.wide(), false);
        // An object that was changed is still the one the header has.
        let stays = |now: Iv, given: &[Iv]| given.iter().zip(backs).all(|(v, (_, b))| b.now(now).is_some_and(|now| now.same(*v)));
        let n = at.env.len();
        let mut places: Vec<usize> = (0..n).filter(|&k| live.contains(k)).collect();
        let mut fields: Vec<(usize, usize, Vec<usize>)> = Vec::new();
        let mut seen: Vec<Iv> = Vec::new();
        // The unmade things that the header has, each with what it is before the loop.
        let mut stay: Vec<(Iv, Iv)> = Vec::new();
        for v in self.places(body, at, &live, On::Here, &[]) {
            let Some(v) = at.now(v).filter(|v| v.unmade()) else { continue };
            if seen.iter().any(|x| x.same(v)) {
                continue;
            }
            seen.push(v);
            // As it is before the loop.
            let before = if let Iv::Rec(x) = v { Iv::Rec(inside.iter().find(|i| i.1 == x).map_or(x, |i| i.0)) } else { v };
            stay.push((v, before));
            // One that some ways through a turn make, and others do not, is nothing they all know.
            let Some(now) = backs.iter().map(|(_, b)| b.now(v)).collect::<Option<Vec<_>>>() else {
                make.push(before);
                continue;
            };
            match v {
                // One that gets fields in the loop is another object after each turn.
                Iv::Rec(x) => match now.iter().map(|v| if let Iv::Rec(y) = v { Some(*y) } else { None }).collect::<Option<Vec<_>>>() {
                    Some(now) if now.iter().all(|&y| self.stretch.one_kind(x, y)) => fields.push((x, if let Iv::Rec(r) = before { r } else { x }, now)),
                    _ => make.push(before),
                },
                Iv::Cell(c) if now.iter().all(|x| x.same(v)) => places.push(n + c),
                _ if now.iter().all(|x| x.same(v)) => {}
                _ => make.push(before),
            }
        }
        for k in places {
            let (Slot::Val(before), Slot::Val(now)) = (s.at(k), at.at(k)) else { continue };
            let given = backs.iter().map(|(_, b)| if let Slot::Val(v) = b.at(k) { b.now(v) } else { None }).collect::<Option<Vec<_>>>();
            let Some(given) = given.or_else(|| before.unmade().then(Vec::new)) else {
                return None;
            };
            let stays = !given.is_empty() && stays(now, &given);
            if !stays && before.unmade() {
                make.push(before);
                continue;
            }
            differs |= self.carry(carried, Place::Slot(k), before, stays, &given, wide)?;
        }
        for (x, r, now) in fields {
            for k in 0..self.stretch.records[x].fields.len() {
                let field = |s: &State, r: usize| s.now(*self.stretch.records[r].fields.get(k)?);
                let given = now.iter().zip(backs).map(|(&y, (_, b))| field(b, y)).collect::<Option<Vec<_>>>()?;
                let (before, stays) = (field(s, r)?, stays(field(at, x)?, &given));
                if !stays && before.unmade() {
                    make.push(before);
                    continue;
                }
                differs |= self.carry(carried, Place::Field(r, k), before, stays, &given, wide)?;
            }
        }
        // What a turn makes for one place is not to be another object in a place that still has it unmade.
        for c in carried.iter().filter(|c| c.form == Form::Word) {
            for (_, b) in backs {
                let Some(v) = self.carried_value(b, c.place).filter(|v| v.unmade()) else { continue };
                let made = self.unmade_in(b, v)?;
                for &(x, before) in &stay {
                    let same = b.now(x).is_some_and(|now| made.iter().any(|y| y.same(now)));
                    if same && !make.iter().any(|y| y.same(before)) {
                        make.push(before);
                    }
                }
            }
        }
        Some(differs || !make.is_empty())
    }

    /// [`carry`], when the loop takes the references of what the ways back make.
    fn carry(&mut self, carried: &mut Vec<Carried>, place: Place, before: Iv, stays: bool, given: &[Iv], wide: bool) -> Option<bool> {
        let differs = carry(carried, place, before, stays, given, wide)?;
        if given.iter().any(|v| v.unmade()) && !stays && !self.stretch.giving {
            self.stretch.wants = true;
            return None;
        }
        Some(differs)
    }

    /// What is at `place` in the state `s`.
    fn carried_value(&self, s: &State, place: Place) -> Option<Iv> {
        match place {
            Place::Slot(k) => match s.at(k) {
                Slot::Val(v) => s.now(v),
                _ => None,
            },
            Place::Field(r, k) => {
                let Iv::Rec(r) = s.now(Iv::Rec(r))? else { return None };
                s.now(*self.stretch.records[r].fields.get(k)?)
            }
        }
    }

    fn formed(&mut self, v: Iv, form: Form, bail: Block) -> Option<V> {
        match (form, v) {
            (Form::Num, v) => self.value_num(v, bail),
            (Form::Bool, Iv::Bool(b)) => Some(b),
            (Form::Bool, _) => None,
            (Form::Word, v) => self.word_of(v, Self::words()?, bail),
        }
    }

    /// The safepoint of a loop in the state `at` of its header: leave for the interpreter when the
    /// thread asks for it, or after many turns, unless code that is entered on words finds that there is nothing
    /// to leave for. `turns` is how many are left when the function counts
    /// none; what is left of them after this one, and the constant that is to be the code words that a turn
    /// runs, if anything counts them.
    fn turn_poll(&mut self, at: &State, turns: Option<V>) -> (Option<V>, Option<V>) {
        let bits = self.urgent();
        let zero = self.i32c(0);
        let mut due = self.fb.icmp(IntCC::Ne, bits, zero);
        let run = self.counted.map(|_| self.fb.iconst_unique(Type::I64, 1));
        if let Some(run) = run {
            due = self.count_run(run, due);
        }
        if self.metered {
            due = self.count_tick(-PERIOD, due);
        }
        let left = turns.or_else(|| self.budget.map(|b| self.fb.use_var(b)));
        let mut left = left.map(|n| {
            let one = self.i64c(1);
            let n = self.fb.binary(BinaryOp::Isub, n, one);
            // The loop around it polls for both, unless that takes too long.
            let none = self.i64c(0);
            let over = self.fb.icmp(IntCC::Slt, n, none);
            due = self.fb.binary(BinaryOp::Bor, due, over);
            n
        });
        let on = self.fb.create_block();
        let away = self.poll_way(at);
        match left.filter(|_| self.on_words.entered && run.is_none()) {
            Some(n) => {
                left = Some(self.fb.append_block_param(on, Type::I64));
                let ask = self.fb.create_block();
                self.fb.brif(due, ask, &[], on, &[n]);
                self.fb.switch_to_block(ask);
                self.fb.mark_cold();
                let f = self.helper(h_call_goes_on::<L> as HCallGoesOn<L> as usize, &[PTR], Some(Type::I32));
                let idle = self.fb.call_fn_with(f, &[self.frame], CallEffects::writes(AliasSet::of(AliasClass::HEAP)))[0];
                let full = self.i64c(if turns.is_some() { INNER_BUDGET } else { INNER_BUDGET + WORDS_BUDGET });
                self.fb.brif(idle, on, &[full], away, &[]);
            }
            None => self.fb.brif(due, away, &[], on, &[]),
        }
        self.fb.switch_to_block(on);
        if let (Some(b), Some(n), None) = (self.budget, left, turns) {
            self.fb.def_var(b, n);
        }
        (turns.and(left), run)
    }
}

/// Have `carried` take `place` in a form that all of `given` have, unless what the header has there
/// `stays`; `before`, which exists, came into the loop. Whether that changed it; `None` when there is no
/// such form.
fn carry(carried: &mut Vec<Carried>, place: Place, before: Iv, stays: bool, given: &[Iv], wide: bool) -> Option<bool> {
    let known = carried.iter_mut().find(|c| c.place == place);
    if known.is_none() && stays {
        return Some(false);
    }
    let num = |v: &Iv| matches!(v, Iv::Num(_));
    let truth = |v: &Iv| matches!(v, Iv::Bool(_));
    // One read from elsewhere is a number most likely when the loop makes numbers of it.
    let usual = num(&before) || (!wide && matches!(before, Iv::Reg(_) | Iv::Word(..) | Iv::Mem(..)));
    let form = if given.iter().all(num) && usual && !known.as_ref().is_some_and(|c| c.mixed) {
        Form::Num
    } else if truth(&before) && given.iter().all(truth) {
        Form::Bool
    } else {
        Form::Word
    };
    match known {
        None => carried.push(Carried { place, form, mixed: false, tags: 0 }),
        Some(c) if c.form == form => return Some(false),
        Some(c) => (c.mixed, c.form) = (c.form != Form::Word, form),
    }
    Some(true)
}
