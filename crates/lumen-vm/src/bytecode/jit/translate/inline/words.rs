//! Functions entered on words ([`crate::bytecode::jit::words`]). All of one is evaluated as a callee
//! that runs in place is, its parameters the words it gets, and what does not evaluate has the function
//! have no such code. The call of one is an instruction that evaluates: what is still read behind it, of
//! the function that calls and of those it runs in place, gets a reference of its own before, where only
//! a place keeps it that the callee may write.
use super::stretch::TRIES;
use super::*;
use crate::bytecode::insn::in_tail;
use crate::bytecode::jit::words::{
    declined, h_call_words, h_enter_words, h_leave_words, h_thrown, CallSite, HCallWords, HEnterWords, HLeaveWords, HThrown, Held, Made,
    MOST_ARGS, ON_WORDS,
};
use crate::bytecode::Insn;
use lumen_codegen::Signature;

/// The references a way has of its own around a call, at most.
const MOST_KEPT: usize = 24;
/// The words that the code of a function leaves for the helpers of calls, at most.
const MOST_GIVEN: usize = 32;

/// What the code that is entered on words has for the whole of the function.
#[derive(Default)]
pub(in crate::bytecode::jit::translate) struct OnWords {
    /// The code is entered so: it has no registers on the stack.
    pub(in crate::bytecode::jit::translate) entered: bool,
    /// Words whose values stay without a reference of the code's own: what it was entered with, and
    /// constants.
    pub(super) stay: Vec<V>,
    /// It makes calls that may tell the thread of its own.
    calls: bool,
    /// Where words are left for a helper.
    given: Option<Rc<[Cell<u64>; MOST_GIVEN]>>,
}

impl OnWords {
    pub(in crate::bytecode::jit::translate) fn new(entered: bool) -> OnWords {
        OnWords { entered, ..OnWords::default() }
    }
}

/// A call to make on words.
pub(super) struct Call<'a, L: Lang> {
    pub(super) at: usize,
    pub(super) i: Insn,
    /// The function it was always of so far.
    pub(super) to: Option<&'a Frozen<L>>,
    pub(super) callee: Iv,
    pub(super) recv: Option<Iv>,
    pub(super) args: Vec<Iv>,
}

/// Whether the call at `at` of `q` with `nargs` arguments can be made on words when it is of `r`.
pub(super) fn called_on_words<L: Lang>(q: &Frozen<L>, at: usize, nargs: usize, r: &Frozen<L>) -> bool {
    nargs <= MOST_ARGS && r.on_words && L::JIT_LATE.is_some_and(|late| (late.site)(q.whole(), at)) && fits(r)
}

/// The same for one that is of any of the few functions it was of so far.
pub(super) fn any_on_words<L: Lang>(q: &Frozen<L>, at: usize, nargs: usize) -> bool {
    let site = nargs <= MOST_ARGS && L::JIT_LATE.is_some_and(|late| (late.site)(q.whole(), at));
    site && q.jit.several_at(at).is_some_and(|mut all| all.all(|r| r.on_words && fits(r)))
}

thread_local! {
    /// [`fits`] so far in this compilation, by prototype.
    static FITS: std::cell::RefCell<lumen_common::fasthash::FastMap<usize, bool>> = Default::default();
}

pub(super) fn forget() {
    FITS.with_borrow_mut(|f| f.clear());
}

/// Whether all of `q` evaluates, as far as its instructions and what they did tell.
fn fits<L: Lang>(q: &Frozen<L>) -> bool {
    let key = std::ptr::from_ref(q) as usize;
    if let Some(known) = FITS.with_borrow(|f| f.get(&key).copied()) {
        return known;
    }
    // One that calls itself does if the rest of it does.
    FITS.with_borrow_mut(|f| f.insert(key, true));
    let refusal = body_refusal(q, Within::Points, |at, i, within| {
        let last = at + i.len as usize - 1;
        let called = within == Within::Points && i.op() == Some(Op::Call) && i.b() != 0 && (1..=2).contains(&i.c());
        if called && q.jit.on_words.contains(&(last as u32)) { None } else { op_refusal(q, at, i, 0, within) }
    });
    if let Some(why) = &refusal {
        crate::bytecode::jit::log_with(|| format!("{} is not entered on words: it {why}", q.name));
    }
    FITS.with_borrow_mut(|f| f.insert(key, refusal.is_none()));
    refusal.is_none()
}

impl<'a, L: Lang> Tr<'a, '_, L> {
    /// The code of the function for the words `given`: its own, its receiver's and its parameters'.
    pub(in crate::bytecode::jit::translate) fn body_on_words(&mut self, given: &[V]) -> Result<(), String> {
        let (late, spec) = L::JIT_LATE.zip(L::JIT_FUNCTION).ok_or("no functions on words")?;
        let words = Self::words().filter(|_| self.spec.rc.is_some() && self.spec.int_tag.is_none()).ok_or("no encoding for it")?;
        let p = self.p;
        let reads_receiver = (late.callee)(p.whole()).ok_or("its entry does more")?;
        loops_of(p).ok_or("its loops cross")?;
        if let Some((pc, _)) = p.insns().find(|&(pc, _)| self.stretch.failed(pc) >= TRIES) {
            return Err(format!("the guards at {pc} fail whatever they are"));
        }
        let (function, receiver, params) = (Iv::Word(given[0], words), Iv::Word(given[1], words), &given[2..]);
        let away = self.fb.create_block();
        if self.only.is_some() {
            let at = self.ptrc(p.whole().closures.as_ptr() as i64);
            let made = self.fb.load(MemKind::I32, at, 0);
            let one = self.i32c(1);
            let ok = self.fb.icmp(IntCC::Eq, made, one);
            self.guard_or(ok, away);
        }
        let tagged = (0..self.n()).find_map(|r| match L::jit_entry_reg(p.whole(), r, params.len()) {
            EntryReg::ReceiverTagged(tag) => Some(tag),
            _ => None,
        });
        if let Some(tag) = tagged.filter(|_| reads_receiver) {
            let ok = self.iv_tag_is(receiver, tag).ok_or("its receiver does not tell")?;
            self.guard_or(ok, away);
        }
        let handle = self.value_handle(function).ok_or("a function is no handle")?;
        if p.nupvals > 0 {
            let closure = (spec.closure)(&mut self.fb, handle, None).ok_or("a function has no closure")?;
            self.upvals = self.upvals_of(closure);
        }
        let bound = |i: &Insn| i.op().is_none_or(|op| matches!(op, Op::GetGlobal | Op::SetGlobal | Op::NewClosure));
        if p.insns().any(|(_, i)| bound(&i)) {
            let scope = (spec.scope)(&mut self.fb, handle);
            self.fb.store(MemKind::I64, self.frame, scope, off::SCOPE);
        }
        self.on_words.stay.extend_from_slice(given);
        let body = Body {
            q: p,
            recv: Some(receiver),
            args: params.iter().map(|&w| Iv::Word(w, words)).collect(),
            upvals: (p.nupvals > 0).then_some(self.upvals),
            only: self.only,
            made: None,
            words: Some(self.own_words()),
            bail: Cell::new(away),
            depth: 0,
            own: None,
            whole: true,
            site: None,
            ways: None,
        };
        self.evaluate_whole(&body, |t, b, s| t.give_back(&body, b, s))?;
        if self.fb.is_reached(away) {
            self.fb.switch_to_block(away);
            self.fb.mark_cold();
            let to = self.leave_given(&given[1..]);
            let count = self.i32c(params.len() as i64);
            let f = self.helper(h_enter_words::<L> as HEnterWords<L> as usize, &[PTR, PTR, Type::I32], Some(Type::I64));
            let w = self.fb.call_fn(f, &[self.frame, to, count])[0];
            self.fb.ret(&[w]);
        }
        Ok(())
    }

    /// Return from code entered on words with the value of the way that ends in block `b` with state `s`.
    fn give_back(&mut self, body: &Body<'_, L>, b: Block, mut s: State) -> Option<()> {
        self.fb.switch_to_block(b);
        self.stretch.begin(s.last);
        let words = Self::words()?;
        let bail = self.bail(body, &s);
        let Slot::Val(v) = s.env[0] else { return None };
        let v = s.now(v)?;
        let (w, held) = if let Iv::Rec(r) = v {
            let mut lent = Vec::new();
            self.lend(&s, r, words, bail, &mut lent)?;
            (self.make_kept(&mut s, r, words, &lent, Some(bail))?, None)
        } else {
            let w = self.word_of(v, words, bail)?;
            let bare = matches!(v, Iv::Num(_) | Iv::Bool(_) | Iv::Nil);
            // The caller gets the reference that is there.
            let owed = s.owed.iter().position(|o| o.0 == w).filter(|_| !bare);
            let held = if bare || owed.is_some() { None } else { Some(self.handle_in(words, w, bail)?) };
            if let Some(k) = owed {
                s.owed.remove(k);
            }
            (w, held)
        };
        // No guard past here.
        self.commit(&s.writes)?;
        if let Some((counted, handle)) = held {
            self.retain(counted, handle);
        }
        self.pay(&s);
        if self.on_words.calls {
            let late = self.fb.load(MemKind::I32, self.frame, off::LATE);
            let zero = self.i32c(0);
            let untold = self.fb.icmp(IntCC::Ne, late, zero);
            let (told, on) = (self.fb.create_block(), self.fb.create_block());
            self.fb.brif(untold, on, &[], told, &[]);
            self.fb.switch_to_block(told);
            self.fb.mark_cold();
            let f = self.helper(h_leave_words::<L> as HLeaveWords<L> as usize, &[PTR], None);
            self.fb.call_fn(f, &[self.frame]);
            self.fb.jump(on, &[]);
            self.fb.switch_to_block(on);
        }
        self.fb.ret(&[w]);
        Some(())
    }

    /// Leave `ws` for a helper: where.
    fn leave_given(&mut self, ws: &[V]) -> V {
        debug_assert!(ws.len() <= MOST_GIVEN);
        let given = self.on_words.given.get_or_insert_with(|| Rc::new([const { Cell::new(0) }; MOST_GIVEN])).clone();
        let to = self.ptrc(given.as_ptr() as i64);
        for (k, &w) in ws.iter().enumerate() {
            self.fb.store(MemKind::I64, to, w, 8 * k as i32);
        }
        if !self.pins.iter().any(|p| std::ptr::addr_eq(Rc::as_ptr(p), Rc::as_ptr(&given))) {
            self.pins.push(given);
        }
        to
    }

    /// Whether the value of `w` stays without a reference of the stretch's own, whatever runs.
    pub(super) fn stays(&self, s: &State, w: V) -> bool {
        let captured = |w: u64| self.unit.is_captured(w);
        self.on_words.stay.contains(&w) || s.owed.iter().any(|o| o.0 == w) || self.fb.func.const_bits(w).is_some_and(captured)
    }

    /// Whether what is at `p` is a variable that code outside may assign.
    pub(super) fn is_variable(&self, p: V) -> bool {
        self.fb.func.const_bits(p).is_some_and(|at| self.globals.contains(&(at as i64)))
    }

    /// Where the word of the function `v` is that a call is of.
    fn place_of(&mut self, v: Iv, words: PackFns, places: &mut Vec<V>, bail: Block) -> Option<Held> {
        let w = self.word_of(v, words, bail)?;
        Some(match self.fb.func.const_bits(w) {
            Some(bits) => Held::Known(bits),
            None => {
                places.push(w);
                Held::Place(places.len() - 1)
            }
        })
    }

    /// Make the call `call` of `body` on words.
    pub(super) fn call_words(&mut self, body: &Body<'_, L>, s: &mut State, call: Call<'_, L>) -> Option<Flow> {
        let (late, spec, words) = (L::JIT_LATE?, L::JIT_FUNCTION?, Self::words()?);
        let Call { at, i, to, callee, recv, args } = call;
        if !self.calls(body) {
            return None;
        }
        let (a, next, bail) = (i.a(), at + i.len as usize, body.bail.get());
        let mut operands = vec![callee, recv.unwrap_or(Iv::Nil)];
        operands.extend(&args);
        // A variable is what it is now: the callee may assign it.
        for v in self.read_later(body, s, next, Some(a), &operands)? {
            if let Iv::Mem(p, _) = v {
                if self.is_variable(p) {
                    let w = self.word_of(v, words, bail)?;
                    s.made.push((v, Some(Iv::Word(w, words))));
                }
            }
        }
        let callee = s.now(callee)?;
        let known = self.known_call(body, at, callee).is_some();
        if let Some(to) = to.filter(|_| !known) {
            let is_fn = self.iv_tag_is(callee, self.spec.call?.tag)?;
            self.guard_or(is_fn, bail);
            let handle = self.value_handle(callee)?;
            let closure = (spec.closure)(&mut self.fb, handle, Some(bail))?;
            let held = self.fb.load_with(PTR_MEM, closure, self.lay.cl_proto, super::super::CLOSURE_PROTO);
            let past = self.ptrc(self.lay.rc_value as i64);
            let proto = self.fb.binary(BinaryOp::Iadd, held, past);
            let want = self.ptrc(to.at() as i64);
            let same = self.fb.icmp(IntCC::Eq, proto, want);
            self.guard_or(same, bail);
        }
        self.guard_epoch(bail);
        self.inlined.extend(to.map(std::ptr::from_ref));
        let (mut around, mut places) = (Vec::new(), Vec::new());
        let tail = |q: &Frozen<L>, pc: usize| L::TAIL_NEST != 0 && in_tail(q.code[pc], q.code[pc + 1]);
        let mut b = body;
        while let Some(site) = &b.site {
            let of = s.now(site.callee)?;
            let of = self.place_of(of, words, &mut places, bail)?;
            around.push(Made { of, pc: site.pc as u32, next: (site.pc + site.len) as u32, tail: tail(site.up.q, site.pc) });
            b = site.up;
        }
        around.reverse();
        let (mut given, mut lent, mut recs) = (Vec::with_capacity(operands.len()), Vec::new(), Vec::new());
        for (k, &v) in operands.iter().enumerate() {
            given.push(match s.now(v)? {
                Iv::Rec(r) => {
                    self.lend(s, r, words, bail, &mut lent)?;
                    recs.push((k, r));
                    self.i64c(0)
                }
                v => self.word_of(v, words, bail)?,
            });
        }
        let mut made = Vec::new();
        for (k, r) in recs {
            let known = if let Some(Iv::Word(w, _)) = s.now(Iv::Rec(r)) { Some(w) } else { None };
            given[k] = match known {
                Some(w) => w,
                None => {
                    // Only the first one may decline: nothing was made then.
                    let w = self.make_kept(s, r, words, &lent, made.is_empty().then_some(bail))?;
                    made.push(w);
                    w
                }
            };
        }
        let mut keep: Vec<V> = Vec::new();
        for v in self.read_later(body, s, next, Some(a), &operands)? {
            if let Iv::Word(w, _) = v {
                if !self.stays(s, w) && !made.contains(&w) && !keep.contains(&w) {
                    keep.push(w);
                }
            }
        }
        if s.owed.len() + made.len() + keep.len() >= MOST_KEPT {
            return None;
        }
        let mut counts = Vec::with_capacity(keep.len());
        for &w in &keep {
            counts.push(match self.word_holds_handle(words.layout, w) {
                Some(counted) => {
                    let mask = self.i64c(words.layout.payload_mask as i64);
                    (counted, self.fb.binary(BinaryOp::Band, w, mask))
                }
                None if made.is_empty() => self.handle_in(words, w, bail)?,
                None => return None,
            });
        }
        // No guard past here goes back before the call.
        self.commit(&std::mem::take(&mut s.writes))?;
        for (counted, handle) in counts {
            self.retain(counted, handle);
        }
        s.owed.extend(made.into_iter().chain(keep).map(|w| (w, words)));
        self.point(body, s, at)?;
        let bail = self.bail(body, s);
        body.bail.set(bail);

        let (slow, thrown, back) = (self.fb.create_block(), self.fb.create_block(), self.fb.create_block());
        let from = self.fb.append_block_param(thrown, PTR);
        let result = self.fb.append_block_param(back, Type::I64);
        let hole = self.i64c(words.layout.hole as i64);
        let site = Rc::new(CallSite {
            around,
            call: Made {
                of: self.fb.func.const_bits(given[0]).map_or(Held::Frame, Held::Known),
                pc: at as u32,
                next: next as u32,
                tail: tail(body.q, at),
            },
            given: given.len(),
            places: places.len(),
            on_slots: !self.on_words.entered,
            any: to.is_none(),
        });
        let site_at = Rc::as_ptr(&site) as i64;

        (late.count)(&mut self.fb, self.lang, slow);
        let rec = if self.on_words.entered {
            let size = self.ptrc(self.lay.jf_size as i64);
            self.fb.binary(BinaryOp::Iadd, self.frame, size)
        } else {
            self.fb.load(PTR_MEM, self.th, self.lay.t_jtop)
        };
        let end = self.fb.load(PTR_MEM, self.th, self.lay.t_words_end);
        let free = self.fb.icmp(IntCC::Ult, rec, end);
        self.guard_or(free, slow);
        let (proto, count) = match to {
            Some(to) => (self.ptrc(to.at() as i64), to.nparams as usize),
            None => {
                let callee = Iv::Word(given[0], words);
                let is_fn = self.iv_tag_is(callee, self.spec.call?.tag)?;
                self.guard_or(is_fn, slow);
                let handle = self.value_handle(callee)?;
                let closure = (spec.closure)(&mut self.fb, handle, Some(slow))?;
                let held = self.fb.load_with(PTR_MEM, closure, self.lay.cl_proto, super::super::CLOSURE_PROTO);
                let past = self.ptrc(self.lay.rc_value as i64);
                let proto = self.fb.binary(BinaryOp::Iadd, held, past);
                // It may have fewer parameters: what it does not take it does not look at.
                let count = body.q.jit.several_at(at)?.map(|r| r.nparams as usize).max()?.max(given.len() - 2);
                let takes = self.fb.load(MemKind::I32U8, proto, self.lay.p_nparams);
                let most = self.i32c(count as i64);
                let few = self.fb.icmp(IntCC::Ule, takes, most);
                self.guard_or(few, slow);
                (proto, count)
            }
        };
        let entry = self.fb.load(PTR_MEM, proto, self.lay.p_words);
        let zero = self.ptrc(0);
        let has = self.fb.icmp(IntCC::Ne, entry, zero);
        self.guard_or(has, slow);
        if matches!(site.call.of, Held::Frame) {
            self.fb.store(MemKind::I64, rec, given[0], off::FUNC);
        }
        for (k, &w) in places.iter().enumerate() {
            self.fb.store(MemKind::I64, rec, w, off::PLACES + 8 * k as i32);
        }
        let which = self.i64c(site_at | ON_WORDS as i64);
        self.fb.store(MemKind::I64, rec, which, off::AT);
        let mut params = vec![rec, given[0], given[1]];
        let nil = self.word_of(Iv::Nil, words, bail)?;
        params.extend((0..count).map(|k| given.get(2 + k).copied().unwrap_or(nil)));
        let sig = self.fb.func.import_signature(signature(count));
        let w = self.fb.call_indirect(sig, entry, &params)[0];
        let threw = self.fb.icmp(IntCC::Eq, w, hole);
        self.fb.brif(threw, thrown, &[rec], back, &[w]);

        self.fb.switch_to_block(slow);
        self.fb.mark_cold();
        let all: Vec<V> = given.iter().chain(&places).copied().collect();
        let left = self.leave_given(&all);
        let site_at = self.ptrc(site_at);
        self.pins.push(site);
        let f = self.helper(h_call_words::<L> as HCallWords<L> as usize, &[PTR, PTR, PTR], Some(Type::I64));
        let w = self.fb.call_fn(f, &[self.frame, site_at, left])[0];
        let threw = self.fb.icmp(IntCC::Eq, w, hole);
        let fine = self.fb.create_block();
        self.fb.brif(threw, thrown, &[self.frame], fine, &[]);
        self.fb.switch_to_block(fine);
        let idle = self.idle_way(s);
        for (refused, away) in [(false, idle), (true, bail)].into_iter().take(1 + usize::from(to.is_some())) {
            let no = self.i64c(declined(words.layout.hole, refused) as i64);
            let ok = self.fb.icmp(IntCC::Ne, w, no);
            self.guard_or(ok, away);
        }
        self.fb.jump(back, &[w]);

        self.fb.switch_to_block(thrown);
        self.fb.mark_cold();
        if self.on_words.entered {
            let owed: Vec<V> = s.owed.iter().map(|o| o.0).collect();
            let left = self.leave_given(&owed);
            let count = self.i32c(owed.len() as i64);
            let f = self.helper(h_thrown::<L> as HThrown<L> as usize, &[PTR, PTR, PTR, Type::I32], None);
            self.fb.call_fn(f, &[self.frame, from, left, count]);
            self.fb.ret(&[hole]);
        } else {
            let away = self.thrown_way(s)?;
            self.fb.jump(away, &[from]);
        }

        self.fb.switch_to_block(back);
        self.on_words.calls = true;
        if !self.on_words.entered {
            self.find_slots();
        }
        for k in a + 1..a + i.b() {
            *s.env.get_mut(k)? = Slot::Unknown;
        }
        s.reads.clear();
        s.fresh = true;
        if i.c() == 2 && self.live_at(body, next).contains(a) {
            s.owed.push((result, words));
            Self::set(s, a, Iv::Word(result, words))?;
        } else {
            let on = self.fb.create_block();
            self.release_word(result, words, on);
            self.fb.switch_to_block(on);
            *s.env.get_mut(a)? = Slot::Unknown;
        }
        Some(Flow::Next)
    }

    /// The register stack may have moved: where the function's registers are now.
    fn find_slots(&mut self) {
        let base = self.own_base();
        let size = self.ptrc(VS as i64);
        let at = self.fb.binary(BinaryOp::Imul, base, size);
        let all = self.fb.load(PTR_MEM, self.th, self.lay.t_sptr);
        let slots = self.fb.binary(BinaryOp::Iadd, all, at);
        self.fb.store_with(PTR_MEM, self.frame, slots, off::SLOTS, MemFlags::new(AliasClass::FRAME));
        self.reload();
    }
}

/// Of the code of a function of `count` parameters that is entered on words.
pub(in crate::bytecode::jit::translate) fn signature(count: usize) -> Signature {
    let mut params = vec![PTR];
    params.resize(3 + count, Type::I64);
    Signature::new(params, vec![Type::I64])
}
