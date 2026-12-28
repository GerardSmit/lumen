//! Calls of a stretch that need no function object: natives that work on words, and closures of
//! the stretch that are run in place, called or walked over a list, without being made.
use super::steps::MOST_KEPT;
use super::stretch::{MadeFn, Out};
use super::*;
use crate::bytecode::insn::{a_of, b_of};
use crate::bytecode::jit::frozen::StandIn;
use crate::bytecode::jit::steps::{h_fill_cell, h_make_cell, h_make_fn, FnSite, HFillCell, HMakeCell, HMakeFn};
use crate::bytecode::jit::{GlobalPlace, NewFn, SlotLayout, WordFn, WordGives, MOST_VALUES};
use crate::bytecode::{Insn, CAPTURE_REG};
use std::sync::Arc;

/// An object a stretch makes for a place that keeps it.
struct Making {
    of: Arc<dyn RecordKind>,
    words: PackFns,
    /// Where native code leaves the words of the fields.
    fields: Box<[Cell<u64>]>,
    /// The fields (bit `k`: field `k`) made for it, whose references it takes.
    moved: u32,
    /// Whether another object takes it: that one declines for both.
    inner: bool,
}

/// The handle of the object of `m`; zero, nothing made, when the ordinary instruction has to run.
// SAFETY: native code passes its interpreter and a `Making` its payload owns, the fields stored.
unsafe extern "C" fn make<L: Lang>(lang: *mut u8, m: *const Making) -> u64 {
    let m = &*m;
    if !m.inner && m.of.busy(lang) {
        for (_, w) in m.fields.iter().enumerate().filter(|&(k, _)| m.moved >> k & 1 != 0) {
            (m.words.release)(w.get());
        }
        return 0;
    }
    let words = std::slice::from_raw_parts(m.fields.as_ptr().cast(), m.fields.len());
    m.of.words(lang, words, m.moved)
}

pub(super) use crate::bytecode::jit::ROOM_CLASS;

/// What a call that makes something does, which writes `writes` besides the memory that it takes.
fn made_by(writes: &[AliasClass]) -> CallEffects {
    CallEffects::writes(writes.iter().fold(AliasSet::NONE, |set, &class| set.with(class)))
}

/// The most references that a stretch takes over on one way.
const MOST_TAKEN: usize = 8;

/// The most fields of an object [`make`] makes.
const MAX_FIELDS: usize = crate::bytecode::jit::MOST_VALUES;

/// A value about to be stored in one of several ways.
struct Stored {
    word: V,
    /// Whether it holds a counted handle, and that; none: it is a number, a boolean or nil.
    held: Option<(V, V)>,
    /// The place gets the reference that the code has.
    moves: bool,
}

/// The words of the existing values that something is about to be made of, taken while a failed guard
/// still goes back.
#[derive(Default)]
pub(super) struct Lent {
    words: Vec<(Iv, V)>,
    /// What is made of those.
    of: Vec<Iv>,
    /// The words of the functions that make some of `Stretching::fns`.
    makers: Vec<(usize, V)>,
    /// Those that are read nowhere but in one place of what is made: that may take over their reference.
    last: Vec<V>,
}

impl Lent {
    fn word(&self, v: Iv) -> Option<V> {
        self.words.iter().find(|(of, _)| of.same(v)).map(|w| w.1)
    }

    /// Find [`Lent::last`] where nothing but the values `all` is read from now on in state `s`. The code
    /// has a reference to each of `owed`.
    pub(super) fn find_last<L: Lang>(&mut self, tr: &Tr<'_, '_, L>, s: &State, all: &[Iv], owed: &[(V, PackFns)]) {
        let (mut todo, mut unmade, mut read) = (all.to_vec(), Vec::<Iv>::new(), Vec::new());
        while let Some(v) = todo.pop() {
            let Some(v) = s.now(v) else { return };
            if !v.unmade() {
                read.extend(self.word(v).or(v.word()));
            } else if !unmade.iter().any(|x| x.same(v)) {
                unmade.push(v);
                let Some(parts) = tr.parts(s, v) else { return };
                todo.extend(parts);
            }
        }
        self.last = owed.iter().map(|o| o.0).filter(|w| read.iter().filter(|r| *r == w).count() == 1).collect();
    }
}

/// What comes behind the store of a value.
#[derive(Clone, Copy)]
struct After {
    /// A value read later is kept by nothing but the place it was read from.
    borrows: bool,
    /// The value stored is not read again.
    last: bool,
}

/// Where code goes on that something is kept for.
#[derive(Clone, Copy)]
pub(super) enum On {
    /// In the functions that the body runs for: it returned.
    Out,
    /// Here, or in the interpreter with the frames of all of them.
    Here,
    /// At this instruction, before which only this register changes, and there no frame is made of a
    /// function that is about to return.
    Past(usize, Option<usize>),
}

/// Instructions before a return that [`returns`] looks at.
const MOVED: usize = 4;

/// Whether the code from the instruction at `pc` of `q` on does no more than to return: nil, or what one of
/// the registers `has` got before.
pub(super) fn returns<L: Lang>(q: &Frozen<L>, mut pc: usize, has: impl Fn(usize) -> bool) -> bool {
    let mut moved = analyze::RegSet::default();
    for _ in 0..MOVED {
        let Some(i) = q.insn(pc) else { return false };
        let known = |r: usize| moved.contains(r) || has(r);
        match i.op() {
            Some(Op::Return) => return i.b() == 1 || i.b() == 2 && known(i.a()),
            Some(Op::Move) if known(i.b()) => moved.insert(i.a()),
            Some(Op::LoadNil) => moved.range(i.a(), i.a() + i.b() + 1),
            _ => return false,
        }
        pc += i.len as usize;
    }
    false
}

/// Add what the registers `live` of `env` hold to `to`.
fn held(env: &[Slot], live: &analyze::RegSet, to: &mut Vec<Iv>) {
    for (_, slot) in env.iter().enumerate().filter(|&(r, _)| live.contains(r)) {
        if let Slot::Val(v) = slot {
            to.push(*v);
        }
    }
}

/// The body of a function that was not made or is known, about to run in place.
pub(super) struct Entry<'a, L: Lang> {
    q: &'a Frozen<L>,
    func: Iv,
    /// `Body::made` and `Body::only`: one of them.
    made: Option<usize>,
    captured: Option<&'a super::super::super::frozen::Captured<L>>,
    words: Option<Bound>,
    only: Option<Rc<[bool]>>,
}

impl<'a, L: Lang> Tr<'a, '_, L> {
    /// The cell the `NewCell` of a stretch would make of `v`.
    pub(super) fn make_cell(&mut self, s: &mut State, v: Iv) -> Option<Iv> {
        if !self.stretch.on {
            return None;
        }
        let k = self.stretch.cells.len();
        self.stretch.cells.push(self.stretch.step);
        s.cells.resize(k, Slot::Unknown);
        s.cells.push(Slot::Val(v));
        Some(Iv::Cell(k))
    }

    /// The function the `NewClosure` `i` at `at` of a stretch would make, and the pc behind it.
    pub(super) fn make_fn(&mut self, body: &Body<'_, L>, s: &mut State, at: usize, i: &Insn) -> Option<(Iv, usize)> {
        if !self.stretch.on {
            return None;
        }
        let next = at + i.len as usize;
        // One that never ran is not looked into: it can be made.
        let child = body.q.child(i.du());
        let count = body.q.whole().protos.get(i.du())?.nupvals as usize;
        let mut upvals = Vec::with_capacity(count);
        for k in 0..count {
            let w = *body.q.code.get(next + k)?;
            upvals.push(if a_of(w) as u8 == CAPTURE_REG { self.read(body, s, b_of(w))? } else { self.upvalue(body, s, b_of(w))? });
        }
        self.stretch.fns.push(MadeFn { q: body.q.at().cast(), f: child.map(|f| std::ptr::from_ref(f).cast()), child: i.du(), maker: body.func, upvals, words: body.words, pc: self.stretch.step });
        Some((Iv::Fn(self.stretch.fns.len() - 1), next + count))
    }

    /// Whether nothing but its registers and lists of its arguments is made for a call of `q` with `nargs`
    /// arguments.
    fn enters_plain(q: &Frozen<L>, nargs: usize) -> bool {
        match L::JIT_LATE {
            Some(late) => (late.plain)(q.whole()),
            None => !matches!(L::jit_entry_reg(q.whole(), 0, nargs), EntryReg::Unknown),
        }
    }

    /// The body of the unmade function `f`, if it runs in place for `nargs` arguments.
    pub(super) fn enter_made(&mut self, f: usize, (depth, within): (usize, Within), nargs: usize, budget: &mut usize) -> Option<Entry<'a, L>> {
        let made = &self.stretch.fns[f];
        // SAFETY: the unit has the functions evaluated.
        let q: &'a Frozen<L> = unsafe { &*made.f?.cast() };
        let words = made.words;
        if !Self::enters_plain(q, nargs) {
            return None;
        }
        let found = leaf_ways(q, depth, within);
        let ways = found.as_ref().as_ref().ok().filter(|w| w.words <= *budget)?;
        *budget -= ways.words;
        self.inlined.push(q);
        Some(Entry { q, func: Iv::Fn(f), made: Some(f), captured: None, words, only: ways.only.clone() })
    }

    /// The function `f`, which the code's closure keeps, for the native that the instruction at `at` of
    /// `body` calls with it.
    pub(super) fn enter_known<'b>(&mut self, body: &Body<'b, L>, at: usize, f: Iv, nargs: usize, budget: &mut usize) -> Option<Entry<'b, L>> {
        let known = self.known_call(body, at, f)?;
        let (q, depth) = (known.function(), body.depth + 1);
        if !super::nests(q, depth) || !Self::enters_plain(q, nargs) {
            return None;
        }
        let found = leaf_ways(q, depth, Within::Stretch);
        let ways = found.as_ref().as_ref().ok().filter(|w| w.words <= *budget)?;
        let words = self.bind_known(known, false)?;
        *budget -= ways.words;
        self.guard_epoch(body.bail.get());
        self.inlined.push(q);
        Some(Entry { q, func: f, made: None, captured: q.captured(), words: Some(words), only: ways.only.clone() })
    }

    /// The call `site` of the unmade function `f`.
    pub(super) fn made_call(&mut self, s: &mut State, f: usize, recv: Option<Iv>, args: Vec<Iv>, site: Site<'_, L>, budget: &mut usize) -> Option<Answer> {
        let depth = site.up.depth + 1;
        let within = if self.calls(site.up) { Within::Points } else { Within::Stretch };
        let e = self.enter_made(f, (depth, within), args.len(), budget)?;
        let bail = Cell::new(site.up.bail.get());
        let inner = Body { q: e.q, recv, args, upvals: None, only: e.captured, made: e.made, func: Some(e.func), words: e.words, bail, depth, own: None, whole: false, site: Some(site), ways: e.only };
        self.descend(&inner, s, budget)
    }

    /// The lists of the arguments of `inner` are in its registers `env` from the start: both ways of a branch
    /// have the same one.
    pub(super) fn enter_lists(&mut self, inner: &Body<'_, L>, env: &mut [Slot]) {
        for r in 0..if self.stretch.on { env.len() } else { 0 } {
            let EntryReg::List { from, function } = L::jit_entry_reg(inner.q.whole(), r, inner.args.len()) else { continue };
            let mut fields = inner.args.get(from..).unwrap_or_default().to_vec();
            let Some(of) = L::jit_entry_list(inner.q.whole(), r, fields.len()).filter(|_| fields.len() <= MOST_VALUES) else { continue };
            if function {
                let Some(func) = inner.func else { continue };
                fields.push(func);
            }
            env[r] = Slot::Val(self.record(of, fields));
        }
    }

    /// Look past wrappers that just return the answer. The normal evaluator
    /// still runs their moves and returns, preserving the state of each way.
    fn projects_answer(&self, site: &Site<'_, L>, records: [usize; 2], handlers: &[Handler]) -> bool {
        if site.want != 1 || site.fills.is_some() || !site.up.resumes() {
            return false;
        }
        let next = site.pc + site.len;
        if Self::only_returns(site.up, next, Some(site.a), handlers) {
            return site.up.site.as_ref().is_some_and(|outer| self.projects_answer(outer, records, handlers));
        }
        let q = site.up.q;
        q.insn(next).is_some_and(|i| i.b() == site.a && self.projection(q, &i, records))
    }

    /// Run `inner` from `s`. For one answer, put its effects in `s`. For two
    /// unlike records, keep the separate effects until the caller reads them.
    pub(super) fn descend(&mut self, inner: &Body<'_, L>, s: &mut State, budget: &mut usize) -> Option<Answer> {
        let env = std::mem::replace(&mut s.env, vec![Slot::Entry; inner.q.max_stack as usize]);
        self.enter_lists(inner, &mut s.env);
        let rets = self.run(inner, s.clone(), budget);
        if self.stretch.on && inner.site.as_ref().is_some_and(|site|
            self.unlike_records(&rets, 0).is_some_and(|rs| self.projects_answer(site, rs, &s.handlers))
        ) {
            s.env = env;
            for (end, _) in &rets {
                self.fb.switch_to_block(*end);
                self.count_call();
            }
            return Some(Answer::Apart(rets));
        }
        let (v, after) = self.join_returns(inner, rets)?;
        self.count_call();
        *s = State { env, ..after };
        Some(Answer::One(v))
    }

    /// Store `v`, of any kind, over the element `index` of the ordinary list `obj` for the
    /// instruction at `at` of `body`, before the one at `next`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn place(&mut self, body: &Body<'_, L>, s: &mut State, (at, next): (usize, usize), obj: Iv, index: V, v: Iv) -> Option<()> {
        let es = L::JIT_ELEM?;
        let (plain, words) = (es.plain?, es.words);
        if !body.resumes() || !self.may_make(s, v) {
            return None;
        }
        if !s.writes.is_empty() {
            self.flush(body, s, at)?;
        }
        let after = self.room_after(body, s, (at, next), &[obj, v], v, true)?;
        let bail = body.bail.get();
        let obj = self.value_addr(obj, es.tags, bail)?;
        let to = (plain.at)(&mut self.fb, obj, index, bail);
        self.replace(s, (to, plain.class, None), None, v, words, after, bail)?;
        if !after.borrows {
            s.forget_lent();
        }
        s.fresh = true;
        Some(())
    }

    /// Store `v`, of any kind, as the element `index` of `obj` for the instruction at `at` of `body`,
    /// before the one at `next`: over another one, or where there was none. `grew`: lists got one at
    /// their end there. An index that is not known to be a number is most likely one.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn put_elem(&mut self, body: &Body<'_, L>, s: &mut State, (at, next): (usize, usize), obj: Iv, index: Iv, v: Iv, grew: bool) -> Option<()> {
        let es = L::JIT_ELEM?;
        let (plain, put, words, host) = (es.plain?, es.put?, es.words, self.host?);
        if !body.resumes() || !self.may_make(s, v) {
            return None;
        }
        let number = if let Some(Iv::Num(n)) = s.now(v) { Some(n) } else { None };
        let obj = self.exists_now(body, s, at, obj, words)?;
        let after = self.room_after(body, s, (at, next), &[obj, index, v], v, false)?;
        let new = self.stored(body, s, at, v, words, after)?;
        let bail = body.bail.get();
        let on = self.word_of(obj, words, bail)?;
        let index = s.now(index)?;
        let key = self.word_of(index, words, bail)?;
        let addr = self.value_addr(obj, es.tags, bail)?;
        let none = self.word_of(Iv::Nil, words, bail)?;
        let (done, miss) = (self.fb.create_block(), self.fb.create_block());
        let was = self.fb.append_block_param(done, Type::I64);
        let index = if let Iv::Num(n) = index { n } else { self.number_or(words, key, miss) };
        if let Some(n) = number {
            es.set_num_fn(false)?(&mut self.fb, addr, index, n, miss);
            self.fb.jump(done, &[none]);
        } else {
            let to = (plain.at)(&mut self.fb, addr, index, miss);
            let old = self.fb.load_with(MemKind::I64, to, 0, MemFlags::new(plain.class));
            self.fb.store_with(MemKind::I64, to, new.word, 0, MemFlags::new(plain.class));
            self.count_stored(&new);
            self.fb.jump(done, &[old]);
        }
        self.fb.switch_to_block(miss);
        let given = [on, new.word, key];
        if let Some(append) = es.append.and_then(|f| f.inline).filter(|_| grew) {
            let miss = self.fb.create_block();
            let added = append(&mut self.fb, std::ptr::from_ref(host).cast(), &mut self.pins, given, miss).is_some();
            if added {
                self.drop_moved(&new, words);
            }
            self.fb.jump(if added { done } else { miss }, &[none][..usize::from(added)]);
            self.fb.switch_to_block(miss);
        }
        self.fb.mark_cold();
        let f = self.helper(put.call as usize, &[PTR, Type::I64, Type::I64, Type::I64], Some(Type::I64));
        self.put_by_call((f, put.call_effects()), &[self.lang, given[0], given[1], given[2]], &new, words, done, bail);
        self.fb.switch_to_block(done);
        self.stored_now(s, &new);
        self.goes(s, was, words, after.borrows)?;
        s.reads.clear();
        s.fresh = true;
        Some(())
    }

    /// Store `v`, of any kind, in the cell `c` for the instruction at `at` of `body`, before the one at
    /// `next`.
    pub(super) fn put_cell(&mut self, body: &Body<'_, L>, s: &mut State, (at, next): (usize, usize), c: Iv, v: Iv) -> Option<()> {
        let cell = self.spec.cell?;
        let words = cell.packed?;
        if !body.resumes() || !self.may_make(s, v) {
            return None;
        }
        if !s.writes.is_empty() {
            self.flush(body, s, at)?;
        }
        let after = self.room_after(body, s, (at, next), &[c, v], v, true)?;
        let bail = body.bail.get();
        let ptr = self.cell_handle(c, bail)?;
        let known = if let Iv::Word(w, _) = c { self.fb.func.const_bits(w) } else { None };
        self.guard_unrelied(ptr, known, bail);
        let past = self.i64c((cell.offset)().into());
        let to = self.fb.binary(BinaryOp::Iadd, ptr, past);
        let to = self.i64_to_ptr(to);
        self.replace(s, (to, cell.class, None), None, v, words, after, bail)?;
        if !after.borrows {
            s.forget_lent();
        }
        s.fresh = true;
        Some(())
    }

    /// Store `v`, of any kind, in the variable that the `SetGlobal` at `at` of `body` assigns, before the
    /// instruction at `next`.
    pub(super) fn put_global(&mut self, body: &Body<'_, L>, s: &mut State, (at, next): (usize, usize), v: Iv) -> Option<()> {
        let emit = L::JIT_GLOBAL_SET.filter(|_| !self.aot)?;
        let (host, bound, words) = (self.host?, body.words?, Self::words()?);
        if !body.resumes() || !self.may_make(s, v) {
            return None;
        }
        // What was read of variables is what they held then.
        let live = self.live_at(body, next);
        self.leave_places(body, s, live, On::Here, &[v])?;
        let mut reads = std::mem::take(&mut s.reads);
        reads.retain(|r| [r.obj, r.value].iter().all(|&v| !matches!(s.now(v), Some(Iv::Mem(..)) | None)));
        s.reads = reads;
        if !s.writes.is_empty() {
            self.flush(body, s, at)?;
        }
        let after = self.room_after(body, s, (at, next), &[v], v, false)?;
        let bail = body.bail.get();
        let place = emit(&mut self.fb, host, &mut self.pins, body.q.whole(), at, self.lang, bound, bail)?;
        match place {
            GlobalPlace::Word(to) => {
                let slot = L::JIT_SLOT_FIELD?;
                let SlotLayout::Word(words) = slot.layout else { return None };
                self.replace(s, (to, slot.class, None), None, v, words, after, bail)?;
                // It may be a field that was read of its object.
                s.reads.clear();
            }
            GlobalPlace::Value(p, o) => {
                self.global_at(p);
                let old = self.word_of(Iv::Mem(p, o), words, bail)?;
                let v = s.now(v)?;
                let own = v.unmade() || after.last && v.word().is_some_and(|w| s.owed.iter().any(|o| o.0 == w));
                let v = if own { Iv::Word(self.owned(s, v, words, after, bail)?, words) } else { v };
                let Out::Slot { word, payload, held } = self.value_out(v, Kind::Boxed, bail)? else { return None };
                if let Some((counted, handle)) = held.filter(|_| !own) {
                    let counted = counted.unwrap_or_else(|| self.i32c(1));
                    self.retain(counted, handle);
                }
                self.fb.store(MemKind::I64, p, word, o);
                if let Some(payload) = payload {
                    self.fb.store(MemKind::I64, p, payload, o + PAYLOAD);
                }
                self.goes(s, old, words, after.borrows)?;
                if !after.borrows {
                    s.forget_lent();
                }
            }
        }
        s.fresh = true;
        Some(())
    }

    /// Whether `v` can be made here if it was not: what it takes besides itself then stays with a
    /// reference of the code's own.
    fn may_make(&mut self, s: &State, v: Iv) -> bool {
        let mut todo = vec![v];
        while let Some(v) = todo.pop() {
            match s.now(v) {
                Some(Iv::Rec(r)) => todo.extend(&self.stretch.records[r].fields),
                Some(Iv::Cell(_) | Iv::Fn(_)) => return self.takes(),
                Some(Iv::List(_)) | None => return false,
                _ => {}
            }
        }
        true
    }

    /// Store `v`, of any kind, in the field `field` of `obj` that the site of the instruction `i` at `at`
    /// of `body` found, or that objects get there.
    pub(super) fn put_field(&mut self, body: &Body<'_, L>, s: &mut State, (at, i): (usize, &Insn), field: FieldAt<L>, obj: Iv, v: Iv) -> Option<()> {
        let (fs, slot, q) = (L::JIT_FIELD?, L::JIT_SLOT_FIELD?, body.q);
        let SlotLayout::Word(words) = slot.layout else { return None };
        if !body.resumes() || !self.may_make(s, v) {
            return None;
        }
        let FieldAt { cells, key, k } = field;
        let adds = self.adds_field(cells) || !self.aot && self.stretch.wide();
        let after = self.room_after(body, s, (at, at + i.len as usize), &[obj, v], v, !adds)?;
        let replaces = if adds {
            self.add_field(body, s, at, field, obj, v, after)?
        } else {
            if !s.writes.is_empty() {
                self.flush(body, s, at)?;
            }
            let bail = body.bail.get();
            let name = k.map_or(std::ptr::null(), |k| std::ptr::from_ref(&q.consts[k]).cast());
            let addr = self.value_addr(obj, fs.tags, bail)?;
            let values = self.field_values(cells);
            let v = s.now(v)?;
            self.guard_write(v, &values.writes, bail)?;
            let was = values.reads.filter(|_| self.guard_given(bail));
            let to = (slot.set?)(&mut self.fb, cells, name, addr, bail)?;
            let class = self.class_of(slot.class, key);
            // What it was read to be there is one value with that, also for who counts references.
            let there = s.reads.iter().find(|r| r.placed && r.key == key && r.obj.same(obj)).and_then(|r| s.now(r.value));
            let old = match there {
                Some(Iv::Word(w, _)) => Some(w),
                Some(v @ (Iv::Num(_) | Iv::Nil | Iv::Bool(_))) => self.plain_word(words.layout, v),
                _ => None,
            };
            self.replace(s, (to, class, was), old, v, words, after, bail)?;
            true
        };
        let lent = |v: Iv| matches!(v, Iv::Word(..) | Iv::Mem(..));
        s.reads.retain(|r| !r.key.may_alias(key) && (after.borrows || !replaces || !lent(r.obj) && !lent(r.value)));
        if let Some(value) = s.now(v) {
            s.reads.push(Field { obj, key, value, placed: true });
        }
        s.fresh = true;
        Some(())
    }

    /// Whether objects got the field of a store at the site with `cells`.
    pub(super) fn adds_field(&self, cells: *const Cell<L::Ic>) -> bool {
        let (Some(set), Some(host)) = (L::JIT_FIELD.and_then(|f| f.set), self.host.filter(|_| !self.aot)) else { return false };
        (set.adds)(std::ptr::from_ref(host).cast(), cells)
    }

    /// [`Tr::put_field`] where `obj` may not have the field yet: whether it may have had one.
    #[allow(clippy::too_many_arguments)]
    fn add_field(&mut self, body: &Body<'_, L>, s: &mut State, at: usize, field: FieldAt<L>, obj: Iv, v: Iv, after: After) -> Option<bool> {
        let (fs, slot, q) = (L::JIT_FIELD?, L::JIT_SLOT_FIELD?, body.q);
        let (set, words, class) = (fs.set?, fs.words, MemFlags::new(self.class_of(slot.class, field.key)));
        let (cells, name) = (field.cells, field.k.map_or(std::ptr::null(), |k| std::ptr::from_ref(&q.consts[k]).cast()));
        let new = self.stored(body, s, at, v, words, after)?;
        let bail = body.bail.get();
        let on = self.word_of(obj, words, bail)?;
        let addr = self.value_addr(obj, fs.tags, bail)?;
        let none = self.word_of(Iv::Nil, words, bail)?;
        let done = self.fb.create_block();
        let was = self.fb.append_block_param(done, Type::I64);
        let mut replaces = false;
        let miss = self.fb.create_block();
        let (values, stored) = (self.field_values(cells), Iv::Word(new.word, words));
        let own = slot.set.and_then(|at| {
            let to = at(&mut self.fb, cells, name, addr, miss)?;
            self.guard_write(stored, &values.writes, miss)?;
            Some(to)
        });
        match own {
            Some(to) => {
                let old = self.fb.load_with(MemKind::I64, to, 0, class);
                self.fb.store_with(MemKind::I64, to, new.word, 0, class);
                self.count_stored(&new);
                self.fb.jump(done, &[old]);
                replaces = true;
            }
            None => self.fb.jump(miss, &[]),
        }
        self.fb.switch_to_block(miss);
        let miss = self.fb.create_block();
        let host = self.host.map(|host| std::ptr::from_ref(host).cast());
        if self.adds_field(cells) {
            self.guard_write(stored, &values.adds, miss)?;
        }
        if host.is_some_and(|host| self.fb.name_field(field.key.name, |fb| (set.create)(fb, host, cells, addr, new.word, miss))) {
            self.count_stored(&new);
            self.fb.jump(done, &[none]);
        } else {
            self.fb.jump(miss, &[]);
        }
        self.fb.switch_to_block(miss);
        let full = (fs.full)(cells);
        if !full {
            self.fb.mark_cold();
        }
        let find = fs.key.filter(|_| full || self.stretch.wide());
        let named = find.zip(self.host).and_then(|(key, host)| key(std::ptr::from_ref(host).cast(), q.at().cast(), field.k?));
        match named {
            Some((key, keep)) => {
                self.pin(keep);
                let key = self.i64c(key as i64);
                let site = self.field_misses(q.at().cast(), at, cells, full);
                let f = self.helper(super::stretch::other_put::<L> as *const () as usize, &[PTR, PTR, Type::I64, Type::I64, Type::I64], Some(Type::I64));
                let writes = set.writes.iter().fold(AliasSet::NONE, |all, &class| all.with(class));
                self.put_by_call((f, CallEffects::writes(writes)), &[self.frame, site, on, new.word, key], &new, words, done, bail);
                replaces = true;
            }
            None => self.fb.jump(bail, &[]),
        }
        self.fb.switch_to_block(done);
        self.stored_now(s, &new);
        if replaces {
            self.goes(s, was, words, after.borrows)?;
        }
        Some(replaces)
    }

    /// `obj`, made if it was not, for the instruction at `at` of `body`.
    pub(super) fn exists_now(&mut self, body: &Body<'_, L>, s: &mut State, at: usize, obj: Iv, words: PackFns) -> Option<Iv> {
        Some(match s.now(obj)? {
            obj if obj.unmade() => Iv::Word(self.given(body, s, at, obj, words)?, words),
            obj => obj,
        })
    }

    /// The word of `v` for the instruction at `at` of `body`. What was not made is, with a reference of the
    /// code's own, and a failed guard goes back to behind that.
    pub(super) fn given(&mut self, body: &Body<'_, L>, s: &mut State, at: usize, v: Iv, words: PackFns) -> Option<V> {
        let (v, bail) = (s.now(v)?, body.bail.get());
        if !v.unmade() {
            return self.word_of(v, words, bail);
        }
        if !self.takes() {
            return None;
        }
        let mut lent = Lent::default();
        self.lend(s, v, words, bail, &mut lent)?;
        let w = self.exist(s, v, words, &lent, &mut Some(bail))?;
        self.flush(body, s, at)?;
        Some(w)
    }

    /// `v`, of any kind, for the store of the instruction at `at` of `body` in one of several ways. No
    /// other store is pending then.
    fn stored(&mut self, body: &Body<'_, L>, s: &mut State, at: usize, v: Iv, words: PackFns, after: After) -> Option<Stored> {
        let bare = matches!(s.now(v)?, Iv::Num(_) | Iv::Nil | Iv::Bool(_));
        let made = s.now(v)?.unmade();
        let word = self.given(body, s, at, v, words)?;
        if !s.writes.is_empty() {
            self.flush(body, s, at)?;
        }
        let held = if bare { None } else { Some(self.handle_in(words, word, body.bail.get())?) };
        let moves = (made || after.last) && s.owed.iter().any(|o| o.0 == word);
        Some(Stored { word, held, moves })
    }

    /// The place that `new` is in now has a reference to it.
    fn count_stored(&mut self, new: &Stored) {
        if let Some((counted, handle)) = new.held.filter(|_| !new.moves) {
            self.retain(counted, handle);
        }
    }

    /// The place that `new` is in took a reference besides the one it was to get.
    fn drop_moved(&mut self, new: &Stored, words: PackFns) {
        if new.moves {
            let on = self.fb.create_block();
            self.release_word(new.word, words, on);
            self.fb.switch_to_block(on);
        }
    }

    /// `new` is stored on every way.
    fn stored_now(&mut self, s: &mut State, new: &Stored) {
        if new.moves {
            s.give(new.word);
        }
    }

    /// Store by the call of `put` ([`ElemSpec::put`]) with the words `given`, then go to `done` with what
    /// was there; to `bail` when that takes the ordinary instruction.
    ///
    /// [`ElemSpec::put`]: crate::bytecode::jit::ElemSpec::put
    fn put_by_call(&mut self, (f, effects): (lumen_codegen::ir::FuncRef, CallEffects), given: &[V], new: &Stored, words: PackFns, done: Block, bail: Block) {
        let old = self.fb.call_fn_with(f, given, effects)[0];
        let hole = self.i64c(words.layout.hole as i64);
        let ok = self.fb.icmp(IntCC::Ne, old, hole);
        self.guard_or(ok, bail);
        self.drop_moved(new, words);
        self.fb.jump(done, &[old]);
    }

    /// Whether the code may keep one more value that lost its place until nothing it reads can need that:
    /// when a value goes tells nobody anything where that runs no code of the language.
    fn goes_late(&mut self, s: &State) -> bool {
        // What it had before a loop stays with it.
        let most = if self.on_words.entered { MOST_KEPT } else { MOST_KEPT.min(self.stretch.floor + MOST_TAKEN) };
        self.stretch.on && self.spec.rc.is_some_and(|rc| rc.quiet) && s.owed.len() < most && self.takes()
    }

    /// The code got the reference of the value of `old`, which lost its place. See [`After::borrows`].
    fn goes(&mut self, s: &mut State, old: V, words: PackFns, borrows: bool) -> Option<()> {
        if borrows {
            return self.goes_late(s).then(|| s.owed.push((old, words)));
        }
        let on = self.fb.create_block();
        self.release_word(old, words, on);
        self.fb.switch_to_block(on);
        Some(())
    }

    /// Store `v` over the word at `to`, whose reference is released. `was`: the tags that the value there may have, `old`:
    /// its word, where that is known. Where a value read later is kept by that place alone, it must not be the last one.
    #[allow(clippy::too_many_arguments)]
    fn replace(&mut self, s: &mut State, (to, class, was): (V, AliasClass, Option<u64>), old: Option<V>, v: Iv, words: PackFns, after: After, bail: Block) -> Option<()> {
        let old = old.unwrap_or_else(|| self.fb.load_with(MemKind::I64, to, 0, MemFlags::new(class)));
        if let Some(tags) = was {
            self.learn_tags(old, tags);
        }
        let borrows = after.borrows;
        if borrows && self.goes_late(s) {
            let w = self.owned(s, v, words, after, bail)?;
            self.fb.store_with(MemKind::I64, to, w, 0, MemFlags::new(class));
            if !self.is_plain(&words.layout, old) {
                s.owed.push((old, words));
            }
            return Some(());
        }
        let on = self.fb.create_block();
        let own = after.last && v.word().is_some_and(|w| s.owed.iter().any(|o| o.0 == w));
        if matches!(v, Iv::Word(..) | Iv::Reg(_) | Iv::Mem(..)) && !own {
            // The value that is there already moves no counts.
            let w = self.word_of(v, words, bail)?;
            let same = self.fb.icmp(IntCC::Eq, w, old);
            let other = self.fb.create_block();
            self.fb.brif(same, on, &[], other, &[]);
            self.fb.switch_to_block(other);
        }
        if borrows {
            // It keeps being the last one.
            if self.stretch.wider() {
                return None;
            }
            self.guard_kept(words, old, bail)?;
        }
        let w = self.owned(s, v, words, after, bail)?;
        self.fb.store_with(MemKind::I64, to, w, 0, MemFlags::new(class));
        self.release_word(old, words, on);
        self.fb.switch_to_block(on);
        Some(())
    }

    /// Guard that dropping a reference to the value of `old` frees nothing.
    fn guard_kept(&mut self, words: PackFns, old: V, bail: Block) -> Option<()> {
        let rc = self.spec.rc?;
        let (counted, payload) = self.counted_word(words.layout, old)?;
        let (count, on) = (self.fb.create_block(), self.fb.create_block());
        self.fb.brif(counted, count, &[], on, &[]);
        self.fb.switch_to_block(count);
        let (kind, ty) = if rc.wide { (MemKind::I64, Type::I64) } else { (MemKind::I32, Type::I32) };
        let ptr = self.i64_to_ptr(payload);
        let n = self.fb.load_with(kind, ptr, rc.offset, MemFlags::new(crate::bytecode::jit::translate::RC_CLASS));
        let one = self.fb.iconst(ty, 1);
        let shared = self.fb.icmp(IntCC::Ugt, n, one);
        self.fb.brif(shared, on, &[], bail, &[]);
        self.fb.switch_to_block(on);
        Some(())
    }

    /// [`Tr::after`] at `next`, for the instruction at `at` of `body` that reads `operands` and stores the one
    /// of them that is `v`. Where the code has no room to keep the value that loses its place, all that is read
    /// later has a reference of its own then, and what was kept before goes. `guards`: a guard that the value
    /// does not go will do.
    fn room_after(&mut self, body: &Body<'_, L>, s: &mut State, (at, next): (usize, usize), operands: &[Iv], v: Iv, guards: bool) -> Option<After> {
        let after = self.after(body, s, next, v);
        if !after.borrows || self.goes_late(s) || guards && !self.stretch.wider() {
            return Some(after);
        }
        if !self.takes() {
            return None;
        }
        let live = self.live_at(body, next);
        self.ready_for_any(body, s, live, On::Here, operands, true)?;
        s.forget_lent();
        self.point(body, s, at)?;
        let bail = self.bail(body, s);
        body.bail.set(bail);
        Some(self.after(body, s, next, v))
    }

    /// What is read at `at` of `body` or later, there or in the functions it runs for, when `v` is stored.
    fn after(&mut self, body: &Body<'_, L>, s: &State, at: usize, v: Iv) -> After {
        let live = self.live_at(body, at);
        let one_of = |x: Iv, all: &[Iv]| s.now(x).is_none_or(|x| all.iter().any(|v| v.same(x)));
        let on = On::Past(at, None);
        let places = self.places(body, s, &live, on, &[]);
        let last = s.now(v).is_some_and(|v| !places.iter().any(|&x| one_of(x, &[v])));
        let (Some(all), Some(made)) = (self.read_later(body, s, live, on, &[]), self.unmade_in(s, v)) else {
            return After { borrows: true, last };
        };
        // What is made for the place is kept by that alone, and so is what is in it.
        let borrows = places.iter().any(|&x| one_of(x, &made))
            || all.iter().any(|v| match *v {
                Iv::Word(w, _) => !self.stays(s, w),
                Iv::Mem(p, _) => p != self.upvals,
                _ => false,
            });
        After { borrows, last }
    }

    /// Only hand over storage owned here, never a loop input or a value with a later
    /// use or a surviving borrow. The language still has to check for other owners.
    pub(super) fn last_temporary(&mut self, body: &Body<'_, L>, s: &State, next: usize, v: Iv) -> bool {
        let Some(w) = v.word() else { return false };
        s.owed.iter().skip(self.stretch.floor).any(|o| o.0 == w)
            && matches!(self.after(body, s, next, v), After { last: true, borrows: false })
    }

    /// The unmade things that `v` is made of, and `v` if it is one.
    pub(super) fn unmade_in(&self, s: &State, v: Iv) -> Option<Vec<Iv>> {
        let (mut found, mut more): (Vec<Iv>, Vec<Iv>) = (Vec::new(), vec![v]);
        while let Some(v) = more.pop() {
            let v = s.now(v)?;
            if v.unmade() && !found.iter().any(|x| x.same(v)) {
                more.extend(self.parts(s, v)?);
                found.push(v);
            }
        }
        Some(found)
    }

    /// Whether the functions that run have nothing to do past the instruction at `pc` of `body` than to return,
    /// `body` with what register `a` has by then: nobody asks what it was given any more.
    fn only_returns(body: &Body<'_, L>, pc: usize, a: Option<usize>, handlers: &[Handler]) -> bool {
        let returns = returns(body.q, pc, |r| a == Some(r));
        returns && !body.itself() && body.site.is_some() && !handlers.iter().any(|h| h.depth == body.depth)
    }

    /// Where an exception of the call at `at` of `body`, behind which `next` is and which `a` gets the result
    /// of, goes to: the first call around it in a body with more to do. None: to that one.
    pub(super) fn thrown_to<'b>(body: &'b Body<'b, L>, (next, a): (usize, Option<usize>), handlers: &[Handler]) -> Option<&'b Site<'b, L>> {
        let (mut b, mut next, mut a, mut to) = (body, next, a, None);
        while let Some(site) = b.site.as_ref().filter(|_| Self::only_returns(b, next, a, handlers)) {
            (b, next, a, to) = (site.up, site.pc + site.len, Some(site.a), Some(site));
        }
        to
    }

    /// Where the ways of `body` that meet before the instruction at `at`, or as those that return, go on.
    pub(super) fn on_from(body: &Body<'_, L>, at: Option<usize>) -> On {
        let Some(at) = at else { return On::Out };
        let Some(i) = body.q.insn(at) else { return On::Here };
        match i.op() {
            Some(Op::Return) => On::Past(at, (i.b() == 2).then(|| i.a())),
            Some(Op::Move) => On::Past(at, Some(i.b())),
            Some(Op::LoadNil) => On::Past(at, None),
            _ => On::Here,
        }
    }

    /// What `body` was given, where it goes `on`, and what the functions it runs for were given and read
    /// later: the places that instructions do not change.
    pub(super) fn given_places(&mut self, body: &Body<'_, L>, on: On, handlers: &[Handler]) -> Vec<Iv> {
        let (mut all, mut b) = (Vec::new(), body);
        // The frames around one that goes on are made with it.
        let mut runs = match on {
            On::Out => false,
            On::Here => true,
            On::Past(next, a) => !Self::only_returns(body, next, a, handlers),
        };
        loop {
            if runs {
                all.extend(b.recv.iter().chain(&b.args).chain(&b.func));
                all.extend(b.made.iter().flat_map(|&f| &self.stretch.fns[f].upvals));
            }
            let Some(site) = &b.site else { return all };
            if site.fills.is_some() {
                all.extend(b.recv.iter().chain(&site.fills));
            }
            b = site.up;
            runs |= !Self::only_returns(b, site.pc + site.len, Some(site.a), handlers);
            let live = self.live_past(b, (site.pc, site.pc + site.len), analyze::RegSet::from_one(site.a));
            held(&site.env, &live, &mut all);
        }
    }

    /// What the places hold that are read later: the registers `live` of `body`, what it was given if it
    /// goes `on`, the same of the functions it runs for, `more`, and what the unmade things among all those
    /// are made of. Each place gives one, as it names it.
    pub(super) fn places(&mut self, body: &Body<'_, L>, s: &State, live: &analyze::RegSet, on: On, more: &[Iv]) -> Vec<Iv> {
        let mut all = more.to_vec();
        held(&s.env, live, &mut all);
        all.extend(self.given_places(body, on, &s.handlers));
        let mut seen: Vec<Iv> = Vec::new();
        let mut k = 0;
        while let Some(&v) = all.get(k) {
            k += 1;
            let Some(v) = Some(v).filter(|v| v.unmade()).and_then(|v| s.now(v)).filter(|v| v.unmade()) else { continue };
            if seen.iter().any(|x| x.same(v)) {
                continue;
            }
            seen.push(v);
            match v {
                Iv::Rec(r) => all.extend(&self.stretch.records[r].fields),
                Iv::Fn(f) => all.extend(self.stretch.fns[f].upvals.iter().chain(&self.stretch.fns[f].maker)),
                Iv::Cell(c) => {
                    if let Some(Slot::Val(v)) = s.cells.get(c) {
                        all.push(*v);
                    }
                }
                _ => {}
            }
        }
        all
    }

    /// The values that are read later in the registers `live` of `body` or by the functions it runs for,
    /// and `more`. For one that was not made that is what it is of; `None` when one is not known.
    pub(super) fn read_later(&mut self, body: &Body<'_, L>, s: &State, live: analyze::RegSet, on: On, more: &[Iv]) -> Option<Vec<Iv>> {
        let mut found: Vec<Iv> = Vec::new();
        for v in self.places(body, s, &live, on, more) {
            let v = s.now(v)?;
            if matches!(v, Iv::Cell(c) if !matches!(s.cells.get(c), Some(Slot::Val(_)))) {
                return None;
            }
            if !v.unmade() && !found.iter().any(|x| x.same(v)) {
                found.push(v);
            }
        }
        Some(found)
    }

    /// The word of `v` with a reference of its own for the place it is stored in; what was not made is made.
    fn owned(&mut self, s: &mut State, v: Iv, words: PackFns, after: After, bail: Block) -> Option<V> {
        let v = s.now(v)?;
        if let Some(w) = v.word().filter(|&w| after.last && s.give(w)) {
            return Some(w);
        }
        if v.unmade() {
            let mut lent = Lent::default();
            self.lend(s, v, words, bail, &mut lent)?;
            let w = self.exist(s, v, words, &lent, &mut Some(bail))?;
            return s.give(w).then_some(w);
        }
        let w = self.word_of(v, words, bail)?;
        if !matches!(v, Iv::Num(_) | Iv::Nil | Iv::Bool(_)) {
            let (counted, handle) = self.handle_in(words, w, bail)?;
            self.retain(counted, handle);
        }
        Some(w)
    }

    /// The word of `v`. If it was not made it is, with what else of it was not, of the words `lent`: each
    /// then has a reference of the code's own. Until something was made, `way` is where to go when the
    /// ordinary instruction has to run instead.
    pub(super) fn exist(&mut self, s: &mut State, v: Iv, words: PackFns, lent: &Lent, way: &mut Option<Block>) -> Option<V> {
        let mut empty = Vec::new();
        let w = self.exists(s, v, words, lent, way, &mut empty)?;
        while let Some((c, cell)) = empty.pop() {
            let Slot::Val(held) = std::mem::replace(s.cells.get_mut(c)?, Slot::Unknown) else { return None };
            let held = self.exists(s, held, words, lent, way, &mut empty)?;
            self.fill_cell(cell, held, words)?;
        }
        Some(w)
    }

    /// The handle that `place` gives for something new, or that `make` does for one that `place` left, with
    /// nothing done, to the block it was given. With it whether `place` may do that.
    fn placed_or(&mut self, place: impl FnOnce(&mut Self, *const u8, Block) -> Option<V>, make: impl FnOnce(&mut Self) -> V) -> (V, bool) {
        let made = self.fb.create_block();
        let handle = self.fb.append_block_param(made, Type::I64);
        if let Some(host) = self.host.filter(|_| !self.aot) {
            let miss = self.fb.create_block();
            match place(self, std::ptr::from_ref(host).cast(), miss) {
                Some(at) if !self.fb.is_reached(miss) => return (at, false),
                Some(at) => {
                    self.fb.jump(made, &[at]);
                    self.fb.switch_to_block(miss);
                    self.fb.mark_cold();
                }
                None => {
                    self.fb.jump(miss, &[]);
                    self.fb.switch_to_block(miss);
                }
            }
        }
        let called = make(self);
        self.fb.jump(made, &[called]);
        self.fb.switch_to_block(made);
        (handle, true)
    }

    /// The word of the new value with the tag `tag` that [`Tr::placed_or`] gives; `make` gives its word.
    fn placed_word(
        &mut self, tag: u8, words: PackFns, place: impl FnOnce(&mut Self, *const u8, Block) -> Option<V>, make: impl FnOnce(&mut Self) -> V,
    ) -> Option<V> {
        let &bits = words.layout.by_tag.get(tag as usize)?;
        let mask = self.i64c(words.layout.payload_mask as i64);
        let (handle, _) = self.placed_or(place, |tr| {
            let w = make(tr);
            tr.fb.binary(BinaryOp::Band, w, mask)
        });
        let bits = self.i64c(bits as i64);
        let w = self.fb.binary(BinaryOp::Bor, handle, bits);
        self.fb.learn(w, tag.into());
        Some(w)
    }

    /// The word of a new cell that holds the value of `held`, which stays the code's as well.
    fn cell_word(&mut self, held: V, words: PackFns) -> Option<V> {
        let tag = self.spec.cell?.tag;
        let f = self.helper(h_make_cell::<L> as HMakeCell<L> as usize, &[PTR, Type::I64], Some(Type::I64));
        let Some(spec) = L::JIT_MAKE else {
            let w = self.fb.call_fn(f, &[self.lang, held])[0];
            self.fb.learn(w, tag.into());
            return Some(w);
        };
        let place = |tr: &mut Self, view, miss| {
            let (counted, handle) = tr.handle_in(words, held, miss)?;
            let at = (spec.cell)(&mut tr.fb, view, &mut tr.pins, held, miss)?;
            tr.retain(counted, handle);
            Some(at)
        };
        self.placed_word(tag, words, place, |tr| tr.fb.call_fn_with(f, &[tr.lang, held], made_by(spec.writes))[0])
    }

    /// Have the cell `cell`, which [`Tr::cell_word`] gave with nil in it, hold the value of `held`, which stays
    /// the code's as well.
    fn fill_cell(&mut self, cell: V, held: V, words: PackFns) -> Option<()> {
        let spec = self.spec.cell?;
        if L::JIT_MAKE.is_some() && spec.packed.is_some_and(|own| own.layout == words.layout) {
            if let Some((counted, handle)) = self.counted_word(words.layout, held) {
                self.retain(counted, handle);
                let at = self.value_handle(Iv::Word(cell, words))?;
                let at = self.i64_to_ptr(at);
                self.fb.store_with(MemKind::I64, at, held, (spec.offset)(), MemFlags::new(spec.class));
                return Some(());
            }
        }
        let f = self.helper(h_fill_cell::<L> as HFillCell as usize, &[Type::I64, Type::I64], None);
        self.fb.call_fn(f, &[cell, held]);
        Some(())
    }

    /// The word of a new function, of child `child` of the prototype at `of`. `given`: the words of the one
    /// that makes it and of what it captures, which stay the code's as well.
    fn fn_word(&mut self, of: *const u8, child: usize, given: &[V], words: PackFns) -> Option<V> {
        let tag = self.spec.call?.tag;
        let make = |tr: &mut Self, effects: CallEffects| {
            let site = Rc::new(FnSite { of, child, captures: given.len() - 1 });
            let (at, given) = (tr.ptrc(Rc::as_ptr(&site) as i64), tr.leave_given(given, 0));
            tr.pins.push(site);
            let made = tr.helper(h_make_fn::<L> as HMakeFn<L> as usize, &[PTR, PTR, PTR], Some(Type::I64));
            tr.fb.call_fn_with(made, &[tr.lang, at, given], effects)[0]
        };
        let Some(spec) = L::JIT_MAKE else {
            let w = make(self, CallEffects::CLOBBERS_ALL);
            self.fb.learn(w, tag.into());
            return Some(w);
        };
        let place = |tr: &mut Self, view, miss| {
            let (maker, values) = (Iv::Word(given[0], words), &given[1..]);
            tr.guard_epoch(miss);
            let is = tr.iv_tag_is(maker, tag)?;
            tr.guard_or(is, miss);
            let maker = tr.value_handle(maker)?;
            let (mut captured, mut held) = (Vec::with_capacity(values.len()), Vec::with_capacity(values.len()));
            for &w in values {
                let (first, payload, _) = tr.unpack(words.layout, w, miss)?;
                captured.push([first, payload]);
                held.push(tr.handle_in(words, w, miss)?);
            }
            let new = NewFn { of: of as usize, child, maker, captured: &captured };
            let at = (spec.function)(&mut tr.fb, view, &mut tr.pins, new, miss)?;
            for (counted, handle) in held {
                tr.retain(counted, handle);
            }
            Some(at)
        };
        self.placed_word(tag, words, place, |tr| make(tr, made_by(spec.writes)))
    }

    /// [`Tr::exist`], but for the cells `empty`, which are still to get what they hold: that may be made of
    /// them.
    fn exists(&mut self, s: &mut State, v: Iv, words: PackFns, lent: &Lent, way: &mut Option<Block>, empty: &mut Vec<(usize, V)>) -> Option<V> {
        let v = s.now(v)?;
        let w = match v {
            Iv::Rec(r) => {
                // It is made from the inside out, the objects in it with it.
                let mut parts = self.stretch.records[r].fields.clone();
                while let Some(v) = parts.pop() {
                    match s.now(v)? {
                        Iv::Rec(r) => parts.extend(&self.stretch.records[r].fields),
                        v @ (Iv::Cell(_) | Iv::Fn(_)) => drop(self.exists(s, v, words, lent, way, empty)?),
                        _ => {}
                    }
                }
                self.make_kept(s, r, words, lent, way.take())?
            }
            Iv::Cell(c) => {
                let Slot::Val(held) = *s.cells.get(c)? else { return None };
                let held = s.now(held)?;
                let first = if held.unmade() { self.nil_word(Iv::Nil, words)? } else { lent.word(held).or(held.word())? };
                let w = self.cell_word(first, words)?;
                if held.unmade() {
                    empty.push((c, w));
                } else {
                    s.cells[c] = Slot::Unknown;
                }
                s.made.push((v, Some(Iv::Word(w, words))));
                w
            }
            Iv::Fn(f) => {
                let MadeFn { q, child, maker, ref upvals, .. } = self.stretch.fns[f];
                let upvals = upvals.clone();
                let maker = match maker {
                    Some(maker) => self.exists(s, maker, words, lent, way, empty)?,
                    None => lent.makers.iter().find(|m| m.0 == f)?.1,
                };
                let mut given = vec![maker];
                for v in upvals {
                    given.push(self.exists(s, v, words, lent, way, empty)?);
                }
                let w = self.fn_word(q, child, &given, words)?;
                s.made.push((v, Some(Iv::Word(w, words))));
                w
            }
            Iv::List(_) => return None,
            v => return lent.word(v).or(v.word()),
        };
        *way = None;
        s.owed.push((w, words));
        Some(w)
    }

    /// The handle of the list of the `n` words that a walk left.
    pub(super) fn make_list(&mut self, n: V) -> Option<V> {
        let f = self.helper(L::JIT_EACH_LIST?.list as usize, &[PTR, PTR], Some(Type::I64));
        let effects = CallEffects::writes(AliasSet::of(crate::bytecode::jit::translate::RC_CLASS));
        Some(self.fb.call_fn_with(f, &[self.lang, n], effects)[0])
    }

    /// What the unmade `v` is made of.
    fn parts(&self, s: &State, v: Iv) -> Option<Vec<Iv>> {
        Some(match v {
            Iv::Rec(r) => self.stretch.records[r].fields.clone(),
            Iv::Fn(f) => self.stretch.fns[f].upvals.iter().chain(&self.stretch.fns[f].maker).copied().collect(),
            Iv::Cell(c) => match s.cells.get(c)? {
                Slot::Val(v) => vec![*v],
                _ => return None,
            },
            _ => return None,
        })
    }

    /// The word of the object of the unmade record `r`, made of the words `lent`, with a reference of
    /// its own; to `bail`, if any, when the ordinary instruction has to run.
    fn make_kept(&mut self, s: &mut State, r: usize, words: PackFns, lent: &Lent, bail: Option<Block>) -> Option<V> {
        let (w, declines) = self.record_word(s, r, words, lent, bail.is_none())?;
        if let Some(bail) = bail.filter(|_| declines) {
            // The high bits alone are no value: nothing was made.
            let mask = self.i64c(words.layout.payload_mask as i64);
            let handle = self.fb.binary(BinaryOp::Band, w, mask);
            let zero = self.i64c(0);
            let done = self.fb.icmp(IntCC::Ne, handle, zero);
            self.guard_or(done, bail);
        }
        Some(w)
    }

    /// The word of `v`, or those of all that it is made of, into `lent`: every guard of having it exist.
    pub(super) fn lend(&mut self, s: &State, v: Iv, words: PackFns, bail: Block, lent: &mut Lent) -> Option<()> {
        let v = s.now(v)?;
        if lent.word(v).is_some() || lent.of.iter().any(|x| x.same(v)) {
            return Some(());
        }
        if !v.unmade() {
            let w = self.word_of(v, words, bail)?;
            lent.words.push((v, w));
            return Some(());
        }
        lent.of.push(v);
        let parts = self.parts(s, v)?;
        match v {
            Iv::Rec(r) if parts.len() > MAX_FIELDS || self.stretch.records[r].of.resume_only() => return None,
            Iv::Fn(f) if self.stretch.fns[f].maker.is_none() => {
                // The function is below its registers.
                let slots = self.slots();
                let w = self.word_of(Iv::Mem(slots, -VS), words, bail)?;
                lent.makers.push((f, w));
            }
            _ => {}
        }
        for v in parts {
            self.lend(s, v, words, bail, lent)?;
        }
        Some(())
    }

    /// The word of the object of the unmade record `r`, its reference with it, and whether that may be the tag
    /// alone: the ordinary instruction has to run then, which the maker of an `inner` one tells.
    fn record_word(&mut self, s: &mut State, r: usize, words: PackFns, lent: &Lent, inner: bool) -> Option<(V, bool)> {
        let (of, fields) = (self.stretch.records[r].of.clone(), self.stretch.records[r].fields.clone());
        let (mut given, mut moved) = (Vec::with_capacity(fields.len()), 0);
        let bare = |s: &State, v: Iv| matches!(s.now(v), Some(Iv::Num(_) | Iv::Nil | Iv::Bool(_)));
        let counted: Vec<bool> = fields.iter().map(|&v| !bare(s, v)).collect();
        for (k, v) in fields.into_iter().enumerate() {
            given.push(match s.now(v)? {
                Iv::Rec(r) => {
                    moved |= 1 << k;
                    self.record_word(s, r, words, lent, true)?.0
                }
                // One that is no longer unmade is the object of an earlier field.
                now => {
                    let w = lent.word(now).or(now.word())?;
                    if of.always() && lent.last.contains(&w) && s.give(w) {
                        moved |= 1 << k;
                    }
                    w
                }
            });
        }
        let &tag = words.layout.by_tag.get(of.tag() as usize)?;
        let place = |tr: &mut Self, view, miss| {
            if of.always() {
                return if moved == 1 { of.extend(&mut tr.fb, &given, miss) } else { None };
            }
            for (k, &w) in given.iter().enumerate() {
                tr.guard_write(Iv::Word(w, words), &of.takes(view, k), miss)?;
            }
            let mut held = Vec::new();
            for (_, &w) in given.iter().enumerate().filter(|&(k, _)| moved >> k & 1 == 0 && counted[k]) {
                held.push(tr.handle_in(words, w, miss)?);
            }
            let at = of.place(&mut tr.fb, view, &mut tr.pins, &given, miss)?;
            for (counted, payload) in held {
                tr.retain(counted, payload);
            }
            Some(at)
        };
        let (handle, declines) = self.placed_or(place, |tr| {
            let m = Rc::new(Making { of: of.clone(), words, fields: given.iter().map(|_| Cell::new(0)).collect(), moved, inner });
            let to = tr.ptrc(m.fields.as_ptr() as i64);
            for (k, &w) in given.iter().enumerate() {
                tr.fb.store(MemKind::I64, to, w, 8 * k as i32);
            }
            let at = tr.ptrc(Rc::as_ptr(&m) as i64);
            tr.pins.push(m);
            let h = tr.helper(self::make::<L> as *const () as usize, &[PTR, PTR], Some(Type::I64));
            tr.fb.call_fn_with(h, &[tr.lang, at], made_by(of.writes()))[0]
        });
        let tag = self.i64c(tag as i64);
        let w = self.fb.binary(BinaryOp::Bor, handle, tag);
        self.fb.learn(w, self.stretch.records[r].tag().into());
        s.made.push((Iv::Rec(r), Some(Iv::Word(w, words))));
        Some((w, declines && !of.always()))
    }

    /// Whether the word `w` holds a counted handle, and its bits for the handle; to `miss` for a value
    /// whose copy takes more than a count.
    pub(super) fn handle_in(&mut self, words: PackFns, w: V, miss: Block) -> Option<(V, V)> {
        let lay = words.layout;
        let rc = self.spec.rc?.tags;
        if let Some(found) = self.counted_word(lay, w) {
            return Some(found);
        }
        let (_, payload, tag) = self.unpack(lay, w, miss)?;
        let tag = self.fb.convert(ConvOp::Wrap, Type::I32, tag);
        Some((self.in_mask(rc, tag), payload))
    }

    /// `SetIndex a, b, c` of the element behind the last one (`ElemSpec::append`),
    /// to `join`. The builder is then where any other store goes on.
    pub(in crate::bytecode::jit::translate) fn append_elem(&mut self, insn: &Insn, join: Block) {
        let (Some(words), Some(f), Some(host)) = (Self::words(), L::JIT_ELEM.and_then(|e| e.append), self.host) else { return };
        let other = self.fb.create_block();
        let mut given = [self.i64c(words.layout.hole as i64); 3];
        for (to, r) in given.iter_mut().zip([insn.b(), insn.a(), insn.c()]) {
            let word = match self.kind(r) {
                Kind::Boxed => self.word_of(Iv::Reg(r), words, other),
                _ => {
                    let n = self.num_or(r, other);
                    self.word_of(Iv::Num(n), words, other)
                }
            };
            let Some(word) = word else {
                self.fb.jump(other, &[]);
                self.fb.switch_to_block(other);
                return;
            };
            *to = word;
        }
        let miss = self.fb.create_block();
        let put = f.inline.and_then(|emit| emit(&mut self.fb, std::ptr::from_ref(host).cast(), &mut self.pins, given, miss));
        self.fb.jump(if put.is_some() { join } else { miss }, &[]);
        self.fb.switch_to_block(miss);
        self.fb.mark_cold();
        let w = self.call_word(&f, &given, CallEffects::writes(f.effects()));
        let hole = self.i64c(words.layout.hole as i64);
        let done = self.fb.icmp(IntCC::Ne, w, hole);
        self.fb.brif(done, join, &[], other, &[]);
        self.fb.switch_to_block(other);
    }

    /// The call of a native that works on words by the instruction at `at` of `body`, before the one at
    /// `next`; what it gives goes to the register `dst`, if any.
    pub(super) fn word_call(
        &mut self, body: &Body<'_, L>, s: &mut State, (at, next, dst): (usize, usize, Option<usize>), f: WordFn, recv: Option<Iv>, args: &[Iv],
    ) -> Option<Iv> {
        self.word_call_with(body, s, (at, next, dst), f, recv, args, false)
    }

    /// [`Tr::word_call`]; when `listed`, with the elements of the one list in `args`, which is made.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn word_call_with(
        &mut self, body: &Body<'_, L>, s: &mut State, (at, next, dst): (usize, usize, Option<usize>), f: WordFn, recv: Option<Iv>, args: &[Iv],
        listed: bool,
    ) -> Option<Iv> {
        let number = args.first().is_some_and(|&v| matches!(s.now(v), Some(Iv::Num(_))));
        let f = WordFn { releases: f.releases && !(f.spares_numbers && number && !listed), ..f };
        let (changes, own) = (!f.writes.is_empty(), f.gives == WordGives::Own);
        let many = f.many.filter(|_| (listed || args.len() > f.args as usize) && !f.releases && f.makes.is_none() && !self.aot);
        let fits = many.is_some() || (f.least as usize..=f.args as usize).contains(&args.len());
        if !fits || (changes || own || f.releases) && !body.resumes() {
            return None;
        }
        let words = Self::words()?;
        let mut bail = body.bail.get();
        if let (Some(adds), Some(on), false) = (f.many.and_then(|m| m.adds), recv, listed) {
            let on = s.now(on)?;
            if let Some(n) = self.add_unmade(s, adds, on, args, bail)? {
                return Some(n);
            }
        }
        let mut given = vec![self.i64c(words.layout.hole as i64); 3.max(1 + args.len())];
        if let Some(makes) = f.makes.filter(|_| self.stretch.on && !self.aot) {
            let mut fields = Vec::with_capacity(1 + args.len());
            for (v, w) in recv.into_iter().chain(args.iter().copied()).zip(&mut given) {
                *w = self.word_of(s.now(v)?, words, bail)?;
                fields.push(Iv::Word(*w, words));
            }
            (makes.guard)(&mut self.fb, given[..].try_into().ok()?, bail);
            return Some(self.record((makes.of)(), fields));
        }
        if (own || f.releases) && !self.takes() {
            return None;
        }
        if f.releases {
            return self.releasing_call(body, s, (at, next, dst), f, recv, args);
        }
        let (mut texts, mut objects, mut lent) = (Vec::new(), Vec::new(), Lent::default());
        for (k, v) in recv.into_iter().chain(args.iter().copied()).enumerate() {
            match s.now(v)? {
                v @ Iv::Rec(r) if self.unmade_text(v) => {
                    let mut lent = Lent::default();
                    self.lend(s, v, words, bail, &mut lent)?;
                    texts.push((k, r, lent));
                }
                v if v.unmade() => {
                    self.lend(s, v, words, bail, &mut lent)?;
                    objects.push((k, v));
                }
                v => given[k] = self.word_of(v, words, bail)?,
            }
        }
        if !objects.is_empty() && !(body.resumes() && self.takes()) {
            return None;
        }
        let mut way = Some(bail);
        for &(k, v) in &objects {
            given[k] = self.exist(s, v, words, &lent, &mut way)?;
        }
        if !objects.is_empty() || !s.writes.is_empty() {
            bail = self.flush(body, s, at)?;
        }
        // Texts that only the call needs.
        for (k, r, lent) in &texts {
            given[*k] = self.record_word(s, *r, words, lent, false)?.0;
            s.made.pop();
        }
        // A single argument materialized for this call can give the list its initial
        // reference. The point above still owns it if a guard or the helper fails.
        let take = f.many.and_then(|m| m.move_one).filter(|_| {
            !listed && changes && recv.is_some() && args.len() == 1
                && objects.iter().any(|&(k, _)| k == 1)
                && s.owed.iter().any(|o| o.0 == given[1])
                && self.after(body, s, next, args[0]).last
        });
        let inline = take.or(f.inline).filter(|_| !self.aot && texts.is_empty() && many.is_none()).zip(self.host);
        let fast = inline.and_then(|(emit, host)| {
            let miss = self.fb.create_block();
            let w = emit(&mut self.fb, std::ptr::from_ref(host).cast(), &mut self.pins, given[..].try_into().ok()?, miss)?;
            Some((w, miss))
        });
        let moves = fast.is_some() && take.is_some();
        if moves {
            s.give(given[1]);
        }
        let got = fast.map(|(w, miss)| {
            let got = self.fb.create_block();
            let out = self.fb.append_block_param(got, if f.gives == WordGives::Number { Type::F64 } else { Type::I64 });
            let w = self.as_given(f, w);
            self.fb.jump(got, &[w]);
            self.fb.switch_to_block(miss);
            self.fb.mark_cold();
            (got, out)
        });
        if let Some((got, out)) = got.filter(|_| changes && self.stretch.on && self.leaves_here() && !self.stretch.wide()) {
            // What the usual case does not cover moves memory that the loop reads.
            self.fb.jump(bail, &[]);
            self.fb.switch_to_block(got);
            s.reads.clear();
            s.fresh = true;
            return self.word_given(s, f, out);
        }
        let mut w = match many {
            Some(many) => {
                let effects = CallEffects::writes(f.effects());
                if listed {
                    let h = self.helper(L::JIT_SEQUENCE?.given as usize, &[PTR, PTR, Type::I64, Type::I64], Some(Type::I64));
                    let call = self.ptrc(many.call as usize as i64);
                    self.fb.call_fn_with(h, &[self.lang, call, given[0], given[1]], effects)[0]
                } else {
                    let (from, n) = (self.leave_given(&given[1..], 0), self.ptrc(args.len() as i64));
                    let h = self.helper(many.call as usize, &[PTR, Type::I64, PTR, PTR], Some(Type::I64));
                    self.fb.call_fn_with(h, &[self.lang, given[0], from, n], effects)[0]
                }
            }
            None => self.call_word(&f, &given, f.call_effects()),
        };
        let hole = self.i64c(words.layout.hole as i64);
        let mut done = self.fb.icmp(IntCC::Ne, w, hole);
        for &(k, ..) in &texts {
            // What was given is no value that something else keeps.
            let other = self.fb.icmp(IntCC::Ne, w, given[k]);
            done = self.fb.binary(BinaryOp::Band, done, other);
            let on = self.fb.create_block();
            self.release_word(given[k], words, on);
            self.fb.switch_to_block(on);
        }
        self.guard_or(done, bail);
        if moves {
            // The ordinary helper borrowed the word and retained its own copy.
            self.goes(s, given[1], words, false)?;
        }
        w = self.as_given(f, w);
        if let Some((got, out)) = got {
            self.fb.jump(got, &[w]);
            self.fb.switch_to_block(got);
            w = out;
        }
        if changes {
            s.reads.clear();
            s.fresh = true;
        }
        self.word_given(s, f, w)
    }

    /// The word `w` that `f` gave as the ways to its result pass it on.
    fn as_given(&mut self, f: WordFn, w: V) -> V {
        if f.gives == WordGives::Number { self.fb.convert(ConvOp::Bitcast, Type::F64, w) } else { w }
    }

    /// The value of `w` ([`Tr::as_given`]).
    fn word_given(&mut self, s: &mut State, f: WordFn, w: V) -> Option<Iv> {
        let words = Self::words()?;
        Some(match f.gives {
            WordGives::Number => Iv::Num(w),
            WordGives::Truth => Iv::Bool(self.truth_bit(w)),
            WordGives::Kept => Iv::Word(w, words),
            WordGives::Own => {
                s.owed.push((w, words));
                s.fresh = true;
                Iv::Word(w, words)
            }
        })
    }

    /// [`Tr::word_call`] of a native that may release what something kept until then.
    fn releasing_call(
        &mut self, body: &Body<'_, L>, s: &mut State, (at, next, dst): (usize, usize, Option<usize>), f: WordFn, recv: Option<Iv>, args: &[Iv],
    ) -> Option<Iv> {
        let words = Self::words()?;
        let live = self.live_past(body, (at, next), dst.map_or_else(Default::default, analyze::RegSet::from_one));
        let operands: Vec<Iv> = recv.into_iter().chain(args.iter().copied()).collect();
        let mut given = self.ready_for_any(body, s, live, On::Here, &operands, true)?;
        self.point(body, s, at)?;
        let bail = self.bail(body, s);
        body.bail.set(bail);
        let hole = self.i64c(words.layout.hole as i64);
        given.resize(given.len().max(3), hole);
        let w = self.call_word(&f, &given, f.call_effects());
        let done = self.fb.icmp(IntCC::Ne, w, hole);
        self.guard_or(done, bail);
        let w = self.as_given(f, w);
        s.reads.clear();
        s.fresh = true;
        self.word_given(s, f, w)
    }

    /// The value of the call at `at` of `body` of the element walk `op` over `recv` with `args`, whose
    /// callback runs in place.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn walk_in_place(&mut self, body: &Body<'_, L>, s: &mut State, at: usize, op: EachOp, recv: Iv, args: &[Iv], budget: &mut usize) -> Option<Iv> {
        let takes = 2 + args.len();
        let e = match args[0] {
            Iv::Fn(f) => self.enter_made(f, (body.depth + 1, Within::Stretch), takes, budget)?,
            f => self.enter_known(body, at, f, takes, budget)?,
        };
        self.element_walk(body, s, at, op, e, recv, args.get(1).copied(), budget)
    }

    /// Whether no call of the function `f` ran, which the call at `at` of `body` gives.
    pub(super) fn never_ran(&self, body: &Body<'_, L>, at: usize, f: Iv) -> bool {
        match f {
            Iv::Fn(k) => {
                let made = &self.stretch.fns[k];
                made.q == body.q.at().cast() && !body.q.child_ran(made.child)
            }
            f => self.known_call(body, at, f).is_some_and(|known| !known.function().ran()),
        }
    }

    /// [`Tr::element_walk`] with a function that never ran, as the list was always empty: with something in
    /// it the code is left.
    pub(super) fn empty_walk(&mut self, body: &Body<'_, L>, s: &mut State, at: usize, op: EachOp, recv: Iv, first: Option<Iv>) -> Option<Iv> {
        let (es, len) = (L::JIT_ELEM.filter(|e| e.words.layout.word_size == 8)?, L::JIT_EACH?);
        if op.lists() && (!body.itself() || es.tags.count_ones() != 1 || body.whole && !self.takes()) {
            return None;
        }
        let bail = if s.writes.is_empty() { body.bail.get() } else { self.flush(body, s, at)? };
        let first = match first {
            Some(v) => Some(self.value_num(v, bail)?),
            None => None,
        };
        let obj = self.value_addr(recv, es.tags, bail)?;
        let count = len(&mut self.fb, obj, bail);
        let zero = self.fb.f64const(0.0);
        let none = self.fb.fcmp(FloatCC::Eq, count, zero);
        self.guard_or(none, bail);
        Some(match op {
            EachOp::Any => Iv::Bool(self.i32c(0)),
            EachOp::All => Iv::Bool(self.i32c(1)),
            EachOp::Find | EachOp::Visit => Iv::Nil,
            EachOp::FindIndex => Iv::Num(self.fb.f64const(-1.0)),
            EachOp::Fold => Iv::Num(first?),
            EachOp::Filter | EachOp::Map => {
                self.list_room(obj, count, bail)?;
                let none = self.ptrc(0);
                self.listed(body, s, none)?
            }
        })
    }

    /// Where the elements of the list go that a walk over the one at `obj`, of `count` elements, gives.
    fn list_room(&mut self, obj: V, count: V, bail: Block) -> Option<V> {
        let f = self.helper(L::JIT_EACH_LIST?.room as usize, &[PTR, PTR, Type::F64], Some(PTR));
        let room = self.fb.call_fn_with(f, &[self.lang, obj, count], CallEffects::writes(AliasSet::of(ROOM_CLASS)))[0];
        let null = self.ptrc(0);
        let some = self.fb.icmp(IntCC::Ne, room, null);
        self.guard_or(some, bail);
        Some(room)
    }

    /// The list of the `n` elements that a walk left.
    fn listed(&mut self, body: &Body<'_, L>, s: &mut State, n: V) -> Option<Iv> {
        if !body.whole {
            return Some(Iv::List(n));
        }
        let es = L::JIT_ELEM?;
        let handle = self.make_list(n)?;
        let tag = es.tags.trailing_zeros();
        let top = self.i64c(*es.words.layout.by_tag.get(tag as usize)? as i64);
        let w = self.fb.binary(BinaryOp::Bor, handle, top);
        self.fb.learn(w, tag.into());
        s.owed.push((w, es.words));
        s.fresh = true;
        Some(Iv::Word(w, es.words))
    }

    /// The call at `at` of `body` of the element walk `op` over `recv` with `args`, by `stand`, which does
    /// its work.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn call_stand_in(
        &mut self, body: &Body<'_, L>, s: &mut State, (at, i): (usize, Insn), op: EachOp, stand: &StandIn<L>, [callee, recv]: [Iv; 2],
        mut args: Vec<Iv>,
    ) -> Option<Flow> {
        if let Iv::Fn(f) = args[0] {
            if self.stretch.fns[f].f != Some(std::ptr::from_ref(stand.callback()).cast()) {
                return None;
            }
        }
        let site = body.q.jit.native_at(at)?;
        self.guard_stand_in([callee, recv, args[0]], &site, op, stand, body.bail.get())?;
        args.push(recv);
        let function = Iv::Word(self.i64c(stand.word as i64), Self::words()?);
        self.call_words(body, s, super::words::Call { at, i, to: Some(stand.function()), callee: function, sure: true, passes: false, recv: None, args })
    }

    /// The call at `at` of `body` of the element walk `op` over `recv` with the function `e`, which has
    /// no effects. A fold starts with `first` and is one of numbers.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn element_walk(&mut self, body: &Body<'_, L>, s: &mut State, at: usize, op: EachOp, e: Entry<'_, L>, recv: Iv, first: Option<Iv>, budget: &mut usize) -> Option<Iv> {
        let (es, len) = (L::JIT_ELEM.filter(|e| e.words.layout.word_size == 8)?, L::JIT_EACH?);
        if op == EachOp::Visit || op.lists() && (!body.itself() || es.tags.count_ones() != 1 || body.whole && !self.takes()) {
            return None;
        }
        let depth = body.depth + 1;
        let bail = if s.writes.is_empty() { body.bail.get() } else { self.flush(body, s, at)? };
        let first = match first {
            Some(v) => Some(self.value_num(v, bail)?),
            None => None,
        };
        let obj = self.value_addr(recv, es.tags, bail)?;
        let count = len(&mut self.fb, obj, bail);
        let room = if op.lists() { Some(self.list_room(obj, count, bail)?) } else { None };

        let done = self.fb.create_block();
        let ty = match op {
            EachOp::Any | EachOp::All => Type::I32,
            EachOp::Find => Type::I64,
            EachOp::FindIndex | EachOp::Fold => Type::F64,
            EachOp::Filter | EachOp::Map => PTR,
            EachOp::Visit => return None,
        };
        let res = self.fb.append_block_param(done, ty);
        let head = self.fb.create_block();
        self.fb.head_block(head);
        let k = self.fb.append_block_param(head, Type::F64);
        let zero = self.fb.f64const(0.0);
        let left = room.map(|_| self.fb.append_block_param(head, PTR));
        let so_far = first.map(|_| self.fb.append_block_param(head, Type::F64));
        let start = first.unwrap_or_else(|| self.ptrc(0));
        self.fb.jump(head, &[zero, start][..1 + usize::from(room.is_some() || first.is_some())]);
        self.fb.switch_to_block(head);
        let more = self.fb.fcmp(FloatCC::Lt, k, count);
        let each = self.fb.create_block();
        let end = self.fb.create_block();
        self.fb.brif(more, each, &[], end, &[]);
        self.fb.switch_to_block(end);
        let miss = match op {
            EachOp::Any => self.i32c(0),
            EachOp::All => self.i32c(1),
            EachOp::Find => self.nil_word(Iv::Nil, es.words)?,
            EachOp::FindIndex => self.fb.f64const(-1.0),
            EachOp::Filter | EachOp::Map => left?,
            EachOp::Fold => so_far?,
            EachOp::Visit => return None,
        };
        self.fb.jump(done, &[miss]);

        self.fb.switch_to_block(each);
        let obj = self.value_addr(recv, es.tags, bail)?;
        let elem = (es.get)(&mut self.fb, obj, k, bail);
        let inner = Body {
            q: e.q,
            recv: Some(Iv::Nil),
            args: so_far.map(Iv::Num).into_iter().chain([Iv::Word(elem, es.words), Iv::Num(k), recv]).collect(),
            upvals: None,
            only: e.captured,
            made: e.made,
            func: Some(e.func),
            words: e.words,
            bail: Cell::new(bail),
            depth,
            own: None,
            whole: false,
            // The native's frame is between them.
            site: None,
            ways: e.only,
        };
        let mut after = s.clone();
        let v = self.descend(&inner, &mut after, budget)?.one()?;
        let kept = after.cells.iter().zip(&s.cells).all(|(x, y)| match (x, y) {
            (Slot::Val(x), Slot::Val(y)) => x.same(*y),
            (Slot::Unknown, Slot::Unknown) => true,
            _ => false,
        });
        if !kept || after.made.len() != s.made.len() || !after.writes.is_empty() || after.fresh || after.point != s.point {
            return None;
        }
        if let (Some(room), Some(n)) = (room, left) {
            // Each is written where it would go: the next one takes its place when it is left out.
            let (w, more) = if op == EachOp::Map {
                (self.word_of(v, es.words, bail)?, self.ptrc(1))
            } else {
                let t = self.iv_truth(v, bail)?;
                let zero = self.i32c(0);
                let t = self.fb.icmp(IntCC::Ne, t, zero);
                (elem, self.i32_to_ptr(t))
            };
            if op == EachOp::Map {
                let hole = self.i64c(es.words.layout.hole as i64);
                let some = self.fb.icmp(IntCC::Ne, w, hole);
                self.guard_or(some, bail);
            }
            let eight = self.ptrc(8);
            let at = self.fb.binary(BinaryOp::Imul, n, eight);
            let at = self.fb.binary(BinaryOp::Iadd, room, at);
            self.fb.store_with(MemKind::I64, at, w, 0, MemFlags::new(ROOM_CLASS));
            let n = self.fb.binary(BinaryOp::Iadd, n, more);
            let one = self.fb.f64const(1.0);
            let k = self.fb.binary(BinaryOp::Fadd, k, one);
            self.fb.jump(head, &[k, n]);
            self.fb.switch_to_block(done);
            return self.listed(body, s, res);
        }
        if so_far.is_some() {
            let v = self.value_num(v, bail)?;
            let one = self.fb.f64const(1.0);
            let k = self.fb.binary(BinaryOp::Fadd, k, one);
            self.fb.jump(head, &[k, v]);
            self.fb.switch_to_block(done);
            return Some(Iv::Num(res));
        }
        let t = self.iv_truth(v, bail)?;
        let (found, next) = (self.fb.create_block(), self.fb.create_block());
        if op == EachOp::All {
            self.fb.brif(t, next, &[], found, &[]);
        } else {
            self.fb.brif(t, found, &[], next, &[]);
        }
        self.fb.switch_to_block(next);
        let one = self.fb.f64const(1.0);
        let k1 = self.fb.binary(BinaryOp::Fadd, k, one);
        self.fb.jump(head, &[k1]);
        self.fb.switch_to_block(found);
        let hit = match op {
            EachOp::Any => self.i32c(1),
            EachOp::All => self.i32c(0),
            EachOp::Find => elem,
            EachOp::FindIndex => k,
            EachOp::Filter | EachOp::Map | EachOp::Fold | EachOp::Visit => return None,
        };
        self.fb.jump(done, &[hit]);
        self.fb.switch_to_block(done);
        Some(match op {
            EachOp::Any | EachOp::All => Iv::Bool(res),
            EachOp::Find => Iv::Word(res, es.words),
            EachOp::FindIndex | EachOp::Fold => Iv::Num(res),
            EachOp::Filter | EachOp::Map => Iv::List(res),
            EachOp::Visit => return None,
        })
    }
}
