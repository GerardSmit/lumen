//! Calls of a stretch that need no function object: natives that work on words, and closures of
//! the stretch that are run in place, called or walked over a list, without being made.
use super::stretch::MadeFn;
use super::*;
use crate::bytecode::insn::{a_of, b_of};
use crate::bytecode::jit::{RecordKind, SlotLayout, WordFn, WordGives};
use crate::bytecode::{Insn, CAPTURE_REG};

/// An object a stretch makes for a place that keeps it.
struct Making {
    of: Rc<dyn RecordKind>,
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

/// The most references that a stretch takes over on one way.
const MOST_OWED: usize = 8;

/// The most fields of an object [`make`] makes.
const MAX_FIELDS: usize = crate::bytecode::jit::MOST_VALUES;

/// The body of a function that was not made or is known, about to run in place.
pub(super) struct Entry<'a, L: Lang> {
    q: &'a Frozen<L>,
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
        let (child, next) = (body.q.child(i.du())?, at + i.len as usize);
        let count = child.nupvals as usize;
        let mut upvals = Vec::with_capacity(count);
        for k in 0..count {
            let w = *body.q.code.get(next + k)?;
            upvals.push(if a_of(w) as u8 == CAPTURE_REG { self.read(body, s, b_of(w))? } else { self.upvalue(body, s, b_of(w))? });
        }
        self.stretch.fns.push(MadeFn { q: body.q.at().cast(), f: std::ptr::from_ref(child).cast(), child: i.du(), level: body.depth, upvals, words: body.words, pc: self.stretch.step });
        Some((Iv::Fn(self.stretch.fns.len() - 1), next + count))
    }

    /// The body of the unmade function `f`, if it runs in place for `nargs` arguments.
    pub(super) fn enter_made(&mut self, f: usize, (depth, within): (usize, Within), nargs: usize, budget: &mut usize) -> Option<Entry<'a, L>> {
        let made = &self.stretch.fns[f];
        // SAFETY: the unit has the functions evaluated.
        let q: &'a Frozen<L> = unsafe { &*made.f.cast() };
        let words = made.words;
        if matches!(L::jit_entry_reg(q.whole(), 0, nargs), EntryReg::Unknown) {
            return None;
        }
        let found = leaf_ways(q, depth, within);
        let ways = found.as_ref().as_ref().ok().filter(|w| w.words <= *budget)?;
        *budget -= ways.words;
        self.inlined.push(q);
        Some(Entry { q, made: Some(f), captured: None, words, only: ways.only.clone() })
    }

    /// The function `f`, which the code's closure keeps, for the native that the instruction at `at` of
    /// `body` calls with it.
    pub(super) fn enter_known<'b>(&mut self, body: &Body<'b, L>, at: usize, f: Iv, nargs: usize, budget: &mut usize) -> Option<Entry<'b, L>> {
        let known = self.known_call(body, at, f)?;
        let (q, depth) = (known.function(), body.depth + 1);
        if depth >= super::MAX_DEPTH || matches!(L::jit_entry_reg(q.whole(), 0, nargs), EntryReg::Unknown) {
            return None;
        }
        let found = leaf_ways(q, depth, Within::Stretch);
        let ways = found.as_ref().as_ref().ok().filter(|w| w.words <= *budget)?;
        let words = self.bind_known(known)?;
        *budget -= ways.words;
        self.guard_epoch(body.bail.get());
        self.inlined.push(q);
        Some(Entry { q, made: None, captured: q.captured(), words: Some(words), only: ways.only.clone() })
    }

    /// The call `site` of the unmade function `f`.
    pub(super) fn made_call(&mut self, s: &mut State, f: usize, recv: Option<Iv>, args: Vec<Iv>, site: Site<'_, L>, budget: &mut usize) -> Option<Iv> {
        let depth = site.up.depth + 1;
        let within = if self.calls(site.up) { Within::Points } else { Within::Stretch };
        let e = self.enter_made(f, (depth, within), args.len(), budget)?;
        let bail = Cell::new(site.up.bail.get());
        let inner = Body { q: e.q, recv, args, upvals: None, only: e.captured, made: e.made, words: e.words, bail, depth, own: None, whole: false, site: Some(site), ways: e.only };
        self.descend(&inner, s, budget)
    }

    /// What `inner` returns, run from `s`, which then has its effects too.
    pub(super) fn descend(&mut self, inner: &Body<'_, L>, s: &mut State, budget: &mut usize) -> Option<Iv> {
        let env = std::mem::replace(&mut s.env, vec![Slot::Entry; inner.q.max_stack as usize]);
        let (v, after) = self.walk(inner, s.clone(), budget)?;
        *s = State { env, ..after };
        Some(v)
    }

    /// Store `v`, of any kind, over the element `index` of the ordinary list `obj` for the
    /// instruction at `at` of `body`, before the one at `next`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn place(&mut self, body: &Body<'_, L>, s: &mut State, (at, next): (usize, usize), obj: Iv, index: V, v: Iv) -> Option<()> {
        let es = L::JIT_ELEM?;
        let (plain, words) = (es.plain?, es.words);
        if !body.resumes() || matches!(v, Iv::Cell(_) | Iv::Fn(_) | Iv::List(_)) {
            return None;
        }
        if !s.writes.is_empty() {
            self.flush(body, s, at)?;
        }
        let bail = body.bail.get();
        let obj = self.value_addr(obj, es.tags, bail)?;
        let to = (plain.at)(&mut self.fb, obj, index, bail);
        let borrows = self.borrows(body, s, next);
        self.replace(s, (to, plain.class), v, words, borrows, bail)?;
        if !borrows {
            s.reads.retain(|r| !matches!(r.obj, Iv::Word(..) | Iv::Mem(..)) && !matches!(r.value, Iv::Word(..) | Iv::Mem(..)));
        }
        s.fresh = true;
        Some(())
    }

    /// Store `v`, of any kind, in the field of `obj` that the site of the instruction `i` at `at`
    /// of `body` found.
    pub(super) fn put_field(&mut self, body: &Body<'_, L>, s: &mut State, at: usize, i: Insn, obj: Iv, v: Iv) -> Option<()> {
        let (fs, slot, q) = (L::JIT_FIELD?, L::JIT_SLOT_FIELD?, body.q);
        let SlotLayout::Word(words) = slot.layout else { return None };
        if !body.resumes() || matches!(v, Iv::Cell(_) | Iv::Fn(_) | Iv::List(_)) {
            return None;
        }
        if !s.writes.is_empty() {
            self.flush(body, s, at)?;
        }
        let bail = body.bail.get();
        let (cells, name) = (q.ic(i.ic()), std::ptr::from_ref(&q.consts[i.k()]).cast());
        let addr = self.value_addr(obj, fs.tags, bail)?;
        let to = (slot.set?)(&mut self.fb, cells, name, addr, bail)?;
        let borrows = self.borrows(body, s, at + i.len as usize);
        self.replace(s, (to, slot.class), v, words, borrows, bail)?;
        let key = self.key_of(q, i.k());
        let lent = |v: Iv| matches!(v, Iv::Word(..) | Iv::Mem(..));
        s.reads.retain(|r| !r.key.may_alias(key) && (borrows || !lent(r.obj) && !lent(r.value)));
        if let Some(value) = s.now(v) {
            s.reads.push(Field { obj, key, value });
        }
        s.fresh = true;
        Some(())
    }

    /// Store `v` over the word at `to`, whose reference is released. With `borrows`, it may be all
    /// that keeps a value the stretch still names: then it must not be the last one.
    fn replace(&mut self, s: &mut State, (to, class): (V, AliasClass), v: Iv, words: PackFns, borrows: bool, bail: Block) -> Option<()> {
        let old = self.fb.load_with(MemKind::I64, to, 0, MemFlags::new(class));
        // When a value goes tells nobody anything where that runs no code of the language.
        let late = self.stretch.on && self.stretch.turning == 0 && self.spec.rc.is_some_and(|rc| rc.quiet);
        if borrows && late && s.owed.len() < MOST_OWED {
            let w = self.owned(s, v, words, bail)?;
            self.fb.store_with(MemKind::I64, to, w, 0, MemFlags::new(class));
            s.owed.push((old, words));
            return Some(());
        }
        let on = self.fb.create_block();
        if matches!(v, Iv::Word(..) | Iv::Reg(_) | Iv::Mem(..)) {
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
        let w = self.owned(s, v, words, bail)?;
        self.fb.store_with(MemKind::I64, to, w, 0, MemFlags::new(class));
        self.release_word(old, words, on);
        self.fb.switch_to_block(on);
        Some(())
    }

    /// Guard that dropping a reference to the value of `old` frees nothing.
    fn guard_kept(&mut self, words: PackFns, old: V, bail: Block) -> Option<()> {
        let rc = self.spec.rc?;
        let (_, payload, tag) = self.unpack(words.layout, old, bail)?;
        let tag = self.fb.convert(ConvOp::Wrap, Type::I32, tag);
        let (some, count, on) = (self.fb.create_block(), self.fb.create_block(), self.fb.create_block());
        let free = self.in_mask(self.spec.trivial, tag);
        self.fb.brif(free, on, &[], some, &[]);
        self.fb.switch_to_block(some);
        let counted = self.in_mask(rc.tags, tag);
        self.fb.brif(counted, count, &[], bail, &[]);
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

    /// Whether a value read at `at` of `body` or later, there or in the functions it runs for, is
    /// one that only the place it was read from keeps.
    fn borrows(&mut self, body: &Body<'_, L>, s: &State, at: usize) -> bool {
        let Some(all) = self.read_later(body, s, at, None, &[]) else { return true };
        all.iter().any(|v| match *v {
            Iv::Word(w, _) => !self.stays(s, w),
            Iv::Mem(p, _) => p != self.upvals,
            _ => false,
        })
    }

    /// The values read at `at` of `body` or later, there or in the functions it runs for, and `more`,
    /// but not `result`, the register that the instruction before writes. For one that was not made that
    /// is what it is of; `None` when one is not known.
    pub(super) fn read_later(&mut self, body: &Body<'_, L>, s: &State, at: usize, result: Option<usize>, more: &[Iv]) -> Option<Vec<Iv>> {
        let mut todo = more.to_vec();
        let (mut b, mut env, mut pc, mut result) = (body, &s.env, at, result);
        loop {
            let mut live = self.live_at(b, pc);
            if let Some(a) = result {
                live.remove(a);
            }
            for (_, slot) in env.iter().enumerate().filter(|&(r, _)| live.contains(r)) {
                if let Slot::Val(v) = slot {
                    todo.push(*v);
                }
            }
            todo.extend(b.recv.iter().chain(&b.args));
            let Some(site) = &b.site else { break };
            todo.push(site.callee);
            (b, env, pc, result) = (site.up, &site.env, site.pc + site.len, Some(site.a));
        }
        let (mut seen, mut all): (Vec<Iv>, Vec<Iv>) = (Vec::new(), Vec::new());
        while let Some(v) = todo.pop() {
            if seen.iter().any(|x| x.same(v)) {
                continue;
            }
            seen.push(v);
            match s.now(v)? {
                Iv::Rec(r) => todo.extend(&self.stretch.records[r].fields),
                Iv::Fn(f) => todo.extend(&self.stretch.fns[f].upvals),
                Iv::Cell(c) => match s.cells.get(c)? {
                    Slot::Val(v) => todo.push(*v),
                    _ => return None,
                },
                v => all.push(v),
            }
        }
        Some(all)
    }

    /// The word of `v` with a reference of its own; the object, if it was not made, is made.
    fn owned(&mut self, s: &mut State, v: Iv, words: PackFns, bail: Block) -> Option<V> {
        let Iv::Rec(r) = v else {
            let w = self.word_of(v, words, bail)?;
            if !matches!(v, Iv::Num(_) | Iv::Nil | Iv::Bool(_)) {
                let rc = self.spec.rc?.tags;
                let (_, payload, tag) = self.unpack(words.layout, w, bail)?;
                let tag = self.fb.convert(ConvOp::Wrap, Type::I32, tag);
                let counted = self.in_mask(rc, tag);
                self.retain(counted, payload);
            }
            return Some(w);
        };
        let mut lent = Vec::new();
        self.lend(s, r, words, bail, &mut lent)?;
        self.make_kept(s, r, words, &lent, Some(bail))
    }

    /// The word of the object of the unmade record `r`, made of the words `lent`, with a reference of
    /// its own; to `bail`, if any, when the ordinary instruction has to run.
    pub(super) fn make_kept(&mut self, s: &mut State, r: usize, words: PackFns, lent: &[(Iv, V)], bail: Option<Block>) -> Option<V> {
        let w = self.record_word(s, r, words, lent, bail.is_none())?;
        if let Some(bail) = bail {
            // The high bits alone are no value: nothing was made.
            let mask = self.i64c(words.layout.payload_mask as i64);
            let handle = self.fb.binary(BinaryOp::Band, w, mask);
            let zero = self.i64c(0);
            let done = self.fb.icmp(IntCC::Ne, handle, zero);
            self.guard_or(done, bail);
        }
        Some(w)
    }

    /// The words of the fields of the unmade record `r` and of the unmade records in it, into
    /// `lent`: every guard of making it.
    pub(super) fn lend(&mut self, s: &State, r: usize, words: PackFns, bail: Block, lent: &mut Vec<(Iv, V)>) -> Option<()> {
        let fields = self.stretch.records[r].fields.clone();
        if fields.len() > MAX_FIELDS {
            return None;
        }
        for v in fields {
            match s.now(v)? {
                Iv::Rec(r) => self.lend(s, r, words, bail, lent)?,
                v if lent.iter().any(|(of, _)| of.same(v)) => {}
                v => {
                    let w = self.word_of(v, words, bail)?;
                    lent.push((v, w));
                }
            }
        }
        Some(())
    }

    /// The word of the object of the unmade record `r`, its reference with it; the tag alone when
    /// the ordinary instruction has to run, which the maker of an `inner` one tells.
    fn record_word(&mut self, s: &mut State, r: usize, words: PackFns, lent: &[(Iv, V)], inner: bool) -> Option<V> {
        let (of, fields) = (self.stretch.records[r].of.clone(), self.stretch.records[r].fields.clone());
        let (mut given, mut moved) = (Vec::with_capacity(fields.len()), 0);
        let bare = |s: &State, v: Iv| matches!(s.now(v), Some(Iv::Num(_) | Iv::Nil | Iv::Bool(_)));
        let counted: Vec<bool> = fields.iter().map(|&v| !bare(s, v)).collect();
        for (k, v) in fields.into_iter().enumerate() {
            given.push(match s.now(v)? {
                Iv::Rec(r) => {
                    moved |= 1 << k;
                    self.record_word(s, r, words, lent, true)?
                }
                now => match lent.iter().find(|(of, _)| of.same(now)) {
                    Some(&(_, w)) => w,
                    // The object of an earlier field.
                    None => match now {
                        Iv::Word(w, _) => w,
                        _ => return None,
                    },
                },
            });
        }
        let &tag = words.layout.by_tag.get(of.tag() as usize)?;
        let writes = of.writes().iter().fold(AliasSet::NONE, |set, &class| set.with(class));
        let made = self.fb.create_block();
        let handle = self.fb.append_block_param(made, Type::I64);
        if let Some(host) = self.host.filter(|_| !self.aot) {
            let miss = self.fb.create_block();
            let mut held = Vec::new();
            for (_, &w) in given.iter().enumerate().filter(|&(k, _)| moved >> k & 1 == 0 && counted[k]) {
                held.push(self.handle_in(words, w, miss)?);
            }
            let placed = of.place(&mut self.fb, std::ptr::from_ref(host).cast(), &mut self.pins, &given, miss);
            if let Some(at) = placed {
                for (counted, payload) in held {
                    self.retain(counted, payload);
                }
                self.fb.jump(made, &[at]);
            } else {
                self.fb.jump(miss, &[]);
            }
            self.fb.switch_to_block(miss);
            if placed.is_some() {
                self.fb.mark_cold();
            }
        }
        let m = Rc::new(Making { of, words, fields: given.iter().map(|_| Cell::new(0)).collect(), moved, inner });
        let to = self.ptrc(m.fields.as_ptr() as i64);
        for (k, &w) in given.iter().enumerate() {
            self.fb.store(MemKind::I64, to, w, 8 * k as i32);
        }
        let at = self.ptrc(Rc::as_ptr(&m) as i64);
        self.pins.push(m);
        let h = self.helper(self::make::<L> as *const () as usize, &[PTR, PTR], Some(Type::I64));
        let called = self.fb.call_fn_with(h, &[self.lang, at], CallEffects::writes(writes))[0];
        self.fb.jump(made, &[called]);
        self.fb.switch_to_block(made);
        let tag = self.i64c(tag as i64);
        let w = self.fb.binary(BinaryOp::Bor, handle, tag);
        s.made.push((Iv::Rec(r), Some(Iv::Word(w, words))));
        Some(w)
    }

    /// Whether the word `w` holds a counted handle, and its bits for the handle; to `miss` for a value
    /// whose copy takes more than a count.
    pub(super) fn handle_in(&mut self, words: PackFns, w: V, miss: Block) -> Option<(V, V)> {
        let lay = words.layout;
        let rc = self.spec.rc?.tags;
        if let Some(counted) = self.word_holds_handle(lay, w) {
            let mask = self.i64c(lay.payload_mask as i64);
            return Some((counted, self.fb.binary(BinaryOp::Band, w, mask)));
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
        let h = self.helper(f.call as usize, &[PTR, Type::I64, Type::I64, Type::I64], Some(Type::I64));
        let effects = CallEffects::writes(f.effects());
        let w = self.fb.call_fn_with(h, &[self.lang, given[0], given[1], given[2]], effects)[0];
        let hole = self.i64c(words.layout.hole as i64);
        let done = self.fb.icmp(IntCC::Ne, w, hole);
        self.fb.brif(done, join, &[], other, &[]);
        self.fb.switch_to_block(other);
    }

    /// The call at `at` of `body` of a native that works on words.
    pub(super) fn word_call(&mut self, body: &Body<'_, L>, s: &mut State, at: usize, f: WordFn, recv: Option<Iv>, args: &[Iv]) -> Option<Iv> {
        let changes = !f.writes.is_empty();
        if !(f.least as usize..=f.args as usize).contains(&args.len()) || f.gives == WordGives::Own || f.releases || (changes && !body.resumes()) {
            return None;
        }
        let words = Self::words()?;
        let mut bail = body.bail.get();
        let mut given = [self.i64c(words.layout.hole as i64); 3];
        let mut texts = Vec::new();
        for (k, v) in recv.into_iter().chain(args.iter().copied()).enumerate() {
            match s.now(v)? {
                Iv::Rec(r) if self.unmade_text(v) => {
                    let mut lent = Vec::new();
                    self.lend(s, r, words, bail, &mut lent)?;
                    texts.push((k, r, lent));
                }
                v => given[k] = self.word_of(v, words, bail)?,
            }
        }
        if !s.writes.is_empty() {
            bail = self.flush(body, s, at)?;
        }
        // Texts that only the call needs.
        for (k, r, lent) in &texts {
            given[*k] = self.record_word(s, *r, words, lent, false)?;
            s.made.pop();
        }
        let inline = f.inline.filter(|_| !self.aot && texts.is_empty()).zip(self.host);
        let fast = inline.and_then(|(emit, host)| {
            let miss = self.fb.create_block();
            let w = emit(&mut self.fb, std::ptr::from_ref(host).cast(), &mut self.pins, given, miss)?;
            Some((w, miss))
        });
        let number = f.gives == WordGives::Number;
        let as_given = |t: &mut Self, w: V| if number { t.fb.convert(ConvOp::Bitcast, Type::F64, w) } else { w };
        let result = |w: V| if number { Iv::Num(w) } else { Iv::Word(w, words) };
        let got = fast.map(|(w, miss)| {
            let got = self.fb.create_block();
            let out = self.fb.append_block_param(got, if number { Type::F64 } else { Type::I64 });
            let w = as_given(self, w);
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
            return Some(result(out));
        }
        let h = self.helper(f.call as usize, &[PTR, Type::I64, Type::I64, Type::I64], Some(Type::I64));
        let mut w = self.fb.call_fn_with(h, &[self.lang, given[0], given[1], given[2]], f.call_effects())[0];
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
        w = as_given(self, w);
        if let Some((got, out)) = got {
            self.fb.jump(got, &[w]);
            self.fb.switch_to_block(got);
            w = out;
        }
        if changes {
            s.reads.clear();
            s.fresh = true;
        }
        Some(result(w))
    }

    /// The call at `at` of `body` of the element walk `op` over `recv` with the function `e`, which has
    /// no effects. A fold starts with `first` and is one of numbers.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn element_walk(&mut self, body: &Body<'_, L>, s: &mut State, at: usize, op: EachOp, e: Entry<'_, L>, recv: Iv, first: Option<Iv>, budget: &mut usize) -> Option<Iv> {
        let (es, len) = (L::JIT_ELEM.filter(|e| e.words.layout.word_size == 8)?, L::JIT_EACH?);
        if op.lists() && (body.own.is_none() || es.tags.count_ones() != 1) {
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
        let room = if op.lists() {
            let f = self.helper(L::JIT_EACH_LIST?.room as usize, &[PTR, PTR, Type::F64], Some(PTR));
            let room = self.fb.call_fn_with(f, &[self.lang, obj, count], CallEffects::writes(AliasSet::of(ROOM_CLASS)))[0];
            let null = self.ptrc(0);
            let some = self.fb.icmp(IntCC::Ne, room, null);
            self.guard_or(some, bail);
            Some(room)
        } else {
            None
        };

        let done = self.fb.create_block();
        let ty = match op {
            EachOp::Any | EachOp::All => Type::I32,
            EachOp::Find => Type::I64,
            EachOp::FindIndex | EachOp::Fold => Type::F64,
            EachOp::Filter | EachOp::Map => PTR,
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
        let v = self.descend(&inner, &mut after, budget)?;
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
            return Some(Iv::List(res));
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
            EachOp::Filter | EachOp::Map | EachOp::Fold => return None,
        };
        self.fb.jump(done, &[hit]);
        self.fb.switch_to_block(done);
        Some(match op {
            EachOp::Any | EachOp::All => Iv::Bool(res),
            EachOp::Find => Iv::Word(res, es.words),
            EachOp::FindIndex | EachOp::Fold => Iv::Num(res),
            EachOp::Filter | EachOp::Map => Iv::List(res),
        })
    }
}
