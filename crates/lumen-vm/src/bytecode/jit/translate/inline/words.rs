//! Functions entered on words ([`crate::bytecode::jit::words`]). All of one is evaluated as a callee
//! that runs in place is, its parameters the words it gets, and what does not evaluate has the function
//! have no such code. The call of one is an instruction that evaluates: what is still read behind it, of
//! the function that calls and of those it runs in place, gets a reference of its own before, where only
//! a place keeps it that the callee may write.
use super::made::{Lent, On};
use super::*;
use crate::bytecode::insn::in_tail;
use crate::bytecode::jit::words::{
    declined, h_call_goes_on, h_call_words, h_enter_words, h_leave_words, CallSite, HCallGoesOn, HCallWords, HEnterWords, HLeaveWords, Held, Made,
    MOST_ARGS, MOST_PLACES, ON_WORDS,
};
use crate::bytecode::jit::NativeSite;
use crate::bytecode::Insn;
use lumen_codegen::Signature;
use lumen_common::native::raw::Raw;

/// The words that the code of a function leaves for its helpers in one place, at most.
const MOST_GIVEN: usize = 32;
/// Code words of the longest function entered on words.
const MOST_WORDS: usize = 3000;

/// What the code that is entered on words has for the whole of the function.
#[derive(Default)]
pub(in crate::bytecode::jit::translate) struct OnWords {
    /// The code is entered so: it has no registers on the stack.
    pub(in crate::bytecode::jit::translate) entered: bool,
    /// Background compilation can fall back to the interpreter.
    pub(super) background_version: u32,
    /// Words whose values stay without a reference of the code's own: what it was entered with, and
    /// constants.
    pub(super) stay: Vec<V>,
    /// It runs what may tell the thread of its own call.
    pub(super) calls: bool,
    /// Where words are left for a helper.
    given: Option<Rc<[Cell<u64>; MOST_GIVEN]>>,
}

impl OnWords {
    pub(in crate::bytecode::jit::translate) fn new(entered: bool, version: u32) -> OnWords {
        let background_version = if entered { version } else { 0 };
        OnWords { entered, background_version, ..OnWords::default() }
    }

    /// After two versions of an entry, give an infrequent branch more
    /// observations before leaving one of its paths to a guard. Otherwise
    /// an unseen outcome can force another rebuild of the entire caller.
    pub(super) fn guard_branch(&self, counts: impl FnOnce() -> Option<(u32, u32)>) -> bool {
        self.background_version <= 2 || counts().is_none_or(|(a, b)| a.max(b) >= 64)
    }
}

#[test]
fn branch_guards_need_more_history_after_repeated_rebuilds() {
    for version in [0, 1, 2, 3, 10] {
        let words = OnWords::new(true, version);
        assert!(words.guard_branch(|| Some((0, 64))));
        assert!(words.guard_branch(|| Some((64, 0))));
        assert_eq!(words.guard_branch(|| Some((0, 24))), version <= 2);
        assert_eq!(words.guard_branch(|| Some((63, 0))), version <= 2);
        assert!(OnWords::new(false, version).guard_branch(|| None));
    }
}

/// A call to make on words.
pub(super) struct Call<'a, L: Lang> {
    pub(super) at: usize,
    pub(super) i: Insn,
    /// The function it was always of so far.
    pub(super) to: Option<&'a Frozen<L>>,
    pub(super) callee: Iv,
    /// The callee is of it for sure.
    pub(super) sure: bool,
    /// The callee passes the call on.
    pub(super) passes: bool,
    pub(super) recv: Option<Iv>,
    pub(super) args: Vec<Iv>,
}

/// Whether the call at `at` of `q` with `nargs` arguments can be made on words when it is of `r`.
pub(super) fn called_on_words<L: Lang>(q: &Frozen<L>, at: usize, nargs: usize, r: &Frozen<L>) -> bool {
    nargs <= MOST_ARGS && r.on_words >> nargs & 1 != 0 && L::JIT_LATE.is_some_and(|late| (late.site)(q.whole(), at)) && fits(r)
}

/// The same for one that is of any of the few functions it was of so far.
pub(super) fn any_on_words<L: Lang>(q: &Frozen<L>, at: usize, nargs: usize) -> bool {
    let site = nargs <= MOST_ARGS && L::JIT_LATE.is_some_and(|late| (late.site)(q.whole(), at));
    site && q.jit.several_at(at).is_some_and(|mut all| all.all(|r| r.on_words >> nargs & 1 != 0 && !r.lists && fits(r)))
}

thread_local! {
    /// [`fits`] so far in this compilation, by prototype.
    static FITS: std::cell::RefCell<lumen_common::fasthash::FastMap<usize, bool>> = Default::default();
}

pub(super) fn forget() {
    FITS.with_borrow_mut(|f| f.clear());
}

/// Whether all of `q` evaluates or runs one instruction at a time, as far as those and what they did
/// tell.
fn fits<L: Lang>(q: &Frozen<L>) -> bool {
    let key = std::ptr::from_ref(q) as usize;
    if let Some(known) = FITS.with_borrow(|f| f.get(&key).copied()) {
        return known;
    }
    // One that calls itself does if the rest of it does.
    FITS.with_borrow_mut(|f| f.insert(key, true));
    let refusal = if q.code.len() > MOST_WORDS {
        Some(Why::Long(q.code.len()))
    } else {
        body_refusal(q, 0, Within::Steps)
    };
    if let Some(why) = &refusal {
        crate::bytecode::jit::log_with(|| format!("{} is not entered on words: it {why}", q.name));
    }
    FITS.with_borrow_mut(|f| f.insert(key, refusal.is_none()));
    refusal.is_none()
}

/// Parameters that a callee which is not known may have beyond those it is given.
const SPARE: usize = 2;

impl<'a, L: Lang> Tr<'a, '_, L> {
    /// The code of the function for the words `given`: its own, its receiver's and its parameters'.
    pub(in crate::bytecode::jit::translate) fn body_on_words(&mut self, given: &[V]) -> Result<(), String> {
        let (late, spec) = L::JIT_LATE.zip(L::JIT_FUNCTION).ok_or("no functions on words")?;
        let words = Self::words().filter(|_| self.spec.rc.is_some() && self.spec.int_tag.is_none()).ok_or("no encoding for it")?;
        let p = self.p;
        let reads_receiver = (late.callee)(p.whole()).ok_or("its entry does more")?;
        loops_of(p).ok_or("its loops cross")?;
        let (function, receiver, params) = (Iv::Word(given[0], words), Iv::Word(given[1], words), &given[2..]);
        let away = self.fb.create_block();
        // That it is entered so may end.
        self.guard_epoch(away);
        self.guard_only(away);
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
        if self.unit.own.is_none() && p.insns().any(|(_, i)| bound(&i)) {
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
            func: Some(function),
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
            let to = self.leave_given(&given[1..], 0);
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
        self.begin_at(body, s.last);
        let words = Self::words()?;
        let bail = self.bail(body, &s);
        let Slot::Val(v) = s.env[0] else { return None };
        let v = s.now(v)?;
        let mut lent = Lent::default();
        self.lend(&s, v, words, bail, &mut lent)?;
        let w = self.exist(&mut s, v, words, &lent, &mut Some(bail))?;
        // The caller gets the reference that is there.
        let bare = matches!(v, Iv::Num(_) | Iv::Bool(_) | Iv::Nil) || self.is_plain(&words.layout, w);
        let held = if bare || s.give(w) { None } else { Some(self.handle_in(words, w, bail)?) };
        // No guard past here.
        self.commit(&s.writes)?;
        if let Some((counted, handle)) = held {
            self.retain(counted, handle);
        }
        self.give_up(&s.owed);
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

    /// Leave `ws` for a helper, which may leave `more` words in their place: where.
    pub(super) fn leave_given(&mut self, ws: &[V], more: usize) -> V {
        let to = if ws.len().max(more) > MOST_GIVEN {
            let own: Rc<Box<[Cell<u64>]>> = Rc::new(vec![Cell::new(0); ws.len().max(more)].into());
            let to = self.ptrc(own.as_ptr() as i64);
            self.pins.push(own);
            to
        } else {
            if self.on_words.given.is_none() {
                let given = Rc::new([const { Cell::new(0) }; MOST_GIVEN]);
                self.pins.push(given.clone());
                self.on_words.given = Some(given);
            }
            let at = self.on_words.given.as_ref().map_or(0, |given| given.as_ptr() as i64);
            self.ptrc(at)
        };
        for (k, &w) in ws.iter().enumerate() {
            self.fb.store_with(MemKind::I64, to, w, 8 * k as i32, MemFlags::new(super::made::ROOM_CLASS));
        }
        to
    }

    /// Whether the value of `w` stays without a reference of the stretch's own, whatever runs.
    pub(super) fn stays(&self, s: &State, w: V) -> bool {
        let known = |w: u64| self.unit.value(w).is_some();
        Self::words().is_some_and(|words| self.is_plain(&words.layout, w))
            || self.on_words.stay.contains(&w) || s.owed.iter().any(|o| o.0 == w) || self.fb.func.const_bits(w).is_some_and(known)
    }

    /// Whether what is at `p` is a variable that code outside may assign.
    pub(super) fn is_variable(&self, p: V) -> bool {
        self.fb.func.const_bits(p).is_some_and(|at| self.globals.contains(&(at as i64)))
    }

    /// Make the call `call` of `body` on words.
    pub(super) fn call_words(&mut self, body: &Body<'_, L>, s: &mut State, call: Call<'_, L>) -> Option<Flow> {
        let (late, spec, words) = (L::JIT_LATE?, L::JIT_FUNCTION?, Self::words()?);
        let Call { at, i, to, callee, sure, passes, recv, args } = call;
        if !self.may_call(body) || !self.takes() {
            return None;
        }
        // One of a native or that a native passes on, or that does more than call, the helper makes. A
        // function that does the work of a native is called as any other.
        let native = to.is_none() && (body.q.jit.native_at(at).is_some() || body.q.jit.math_at(at).is_some());
        let direct = !passes && !native && (late.site)(body.q.whole(), at);
        let (a, next, bail) = (i.a(), at + i.len as usize, body.bail.get());
        let mut operands = vec![callee, recv.unwrap_or(Iv::Nil)];
        operands.extend(&args);
        let count = operands.len();
        let mut b = body;
        while let Some(site) = &b.site {
            operands.push(site.callee);
            b = site.up;
        }
        let mut gone = analyze::RegSet::default();
        gone.range(a, a + i.b());
        let live = self.live_past(body, (at, next), gone);
        let past = (next, (i.c() == 2).then_some(a));
        let on = On::Past(past.0, past.1);
        self.leave_places(body, s, live, on, &operands)?;
        let callee = s.now(callee)?;
        let known = sure || self.known_call(body, at, callee).is_some();
        if let Some(to) = to.filter(|_| !known && !matches!(callee, Iv::Fn(_))) {
            let is_fn = self.iv_tag_is(callee, self.spec.call?.tag)?;
            self.guard_or(is_fn, bail);
            let handle = self.value_handle(callee)?;
            let closure = (spec.closure)(&mut self.fb, handle, Some(bail))?;
            self.guard_proto(closure, to, bail);
        }
        self.guard_epoch(bail);
        self.inlined.extend(to.map(std::ptr::from_ref));
        let mut given = self.ready_for_any(body, s, live, on, &operands, true)?;
        let (mut around, mut places) = (Vec::new(), Vec::new());
        let tail = |q: &Frozen<L>, pc: usize| L::TAIL_NEST != 0 && in_tail(q.code[pc], q.code[pc + 1]);
        let (mut b, mut callees) = (body, given.split_off(count).into_iter());
        while let (Some(site), Some(w)) = (&b.site, callees.next()) {
            let of = match self.fb.func.const_bits(w) {
                Some(bits) => Held::Known(bits),
                None => {
                    places.push(w);
                    Held::Place(places.len() - 1)
                }
            };
            around.push(Made { of, pc: site.pc as u32, next: (site.pc + site.len) as u32, tail: tail(site.up.q, site.pc) });
            b = site.up;
        }
        if places.len() > MOST_PLACES {
            return None;
        }
        around.reverse();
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
            noted: body.q.jit.noted(),
            more: Cell::new(false),
        });
        let site_at = Rc::as_ptr(&site) as i64;
        let own = site.around.iter().filter(|m| m.tail).count();
        let waits = (own + usize::from(site.call.tail)) as i64;

        if direct {
            let (due, counted) = (self.fb.create_block(), self.fb.create_block());
            if self.metered {
                let (go, no) = (self.fb.create_block(), self.i32c(0));
                let out = self.count_tick(0, no);
                self.fb.brif(out, due, &[], go, &[]);
                self.fb.switch_to_block(go);
            }
            (late.count)(&mut self.fb, self.lang, due);
            self.fb.jump(counted, &[]);
            self.fb.switch_to_block(due);
            self.fb.mark_cold();
            let f = self.helper(h_call_goes_on::<L> as HCallGoesOn<L> as usize, &[PTR], Some(Type::I32));
            let on = self.fb.call_fn(f, &[self.frame])[0];
            self.fb.brif(on, counted, &[], slow, &[]);
            self.fb.switch_to_block(counted);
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
                Some(to) => (self.ptrc(to.at() as i64), if to.lists { given.len() - 2 } else { to.nparams as usize }),
                None => {
                    let callee = Iv::Word(given[0], words);
                    let is_fn = self.iv_tag_is(callee, self.spec.call?.tag)?;
                    self.guard_or(is_fn, slow);
                    let handle = self.value_handle(callee)?;
                    let closure = (spec.closure)(&mut self.fb, handle, Some(slow))?;
                    let held = self.fb.load_with(PTR_MEM, closure, self.lay.cl_proto, super::super::CLOSURE_PROTO);
                    let past = self.ptrc(self.lay.rc_value as i64);
                    let proto = self.fb.binary(BinaryOp::Iadd, held, past);
                    // It may have fewer parameters: what it does not take it does not look at. Those of a call with
                    // more callees than are told apart may have some more than it is given.
                    let seen = body.q.jit.several_at(at).into_iter().flatten().chain(body.q.jit.callee_at(at));
                    let given_most = given.len() - 2;
                    let count = match seen.map(|r| r.nparams as usize).max() {
                        Some(most) => most.max(given_most),
                        None => (given_most + SPARE).min(MOST_ARGS.max(given_most)),
                    };
                    let takes = self.fb.load(MemKind::I32U8, proto, self.lay.p_nparams);
                    let most = self.i32c(count as i64);
                    let few = self.fb.icmp(IntCC::Ule, takes, most);
                    self.guard_or(few, slow);
                    (proto, count)
                }
            };
            let zero = self.ptrc(0);
            let entry = if to.is_some_and(|to| to.lists) {
                let all = self.fb.load(PTR_MEM, proto, self.lay.p_listed);
                let some = self.fb.icmp(IntCC::Ne, all, zero);
                self.guard_or(some, slow);
                self.fb.load(PTR_MEM, all, self.lay.listed_size * count as i32 + self.lay.listed_entry)
            } else {
                self.fb.load(PTR_MEM, proto, self.lay.p_words)
            };
            let has = self.fb.icmp(IntCC::Ne, entry, zero);
            self.guard_or(has, slow);
            if site.call.tail {
                self.room_to_wait(own, slow);
            }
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
            self.wait(waits);
            let w = self.fb.call_indirect(sig, entry, &params)[0];
            self.wait(-waits);
            let threw = self.fb.icmp(IntCC::Eq, w, hole);
            self.fb.brif(threw, thrown, &[rec], back, &[w]);
        } else {
            let raw = body.q.jit.native_at(at).filter(|_| native && !passes);
            match raw.and_then(|site| self.raw_on_words(site, &given, words, slow)) {
                Some(w) => self.fb.jump(back, &[w]),
                None => self.fb.jump(slow, &[]),
            }
        }

        self.fb.switch_to_block(slow);
        if direct {
            self.fb.mark_cold();
            if self.metered {
                // What makes the call counts it too.
                self.add_ticks(1);
            }
        }
        let all: Vec<V> = given.iter().chain(&places).copied().collect();
        let left = self.leave_given(&all, 0);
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
        match Self::thrown_to(body, past, &s.handlers) {
            None => self.leave_thrown(s, from)?,
            Some(site) => {
                let mut there = State { env: site.env.clone(), ..s.clone() };
                self.point_past(site.up, &mut there, site.pc, Some(site))?;
                self.leave_thrown(&there, from)?;
            }
        }

        self.fb.switch_to_block(back);
        self.on_words.calls = true;
        if !self.on_words.entered {
            self.find_slots();
        }
        // An instruction that is no call makes it behind the registers.
        let beyond = s.env.len();
        s.env[(a + 1).min(beyond)..(a + i.b()).min(beyond)].fill(Slot::Unknown);
        s.reads.clear();
        s.fresh = true;
        if i.c() == 2 && self.live_at(body, next).contains(a) {
            s.owed.push((result, words));
            Self::set(s, a, Iv::Word(result, words))?;
        } else {
            let on = self.fb.create_block();
            self.release_word(result, words, on);
            self.fb.switch_to_block(on);
            if let Some(slot) = s.env.get_mut(a) {
                *slot = Slot::Unknown;
            }
        }
        Some(Flow::Next)
    }

    /// The word of the value that the native of `site` gives for the words `given`: its own, its
    /// receiver's and its arguments'. Goes to `slow` where that takes the ordinary call; None where it
    /// always does.
    pub(super) fn raw_on_words(&mut self, site: NativeSite, given: &[V], words: PackFns, slow: Block) -> Option<V> {
        let NativeUse::Raw(entry) = site.what else { return None };
        let args = given.get(2..)?;
        let fits = entry.takes(args.len()) && self.floats_only();
        // A failure has a value only in the ordinary call, and so has an integer that no float holds.
        if self.aot || !fits || entry.fails || site.by.is_some() || matches!(entry.ret, Raw::I64 | Raw::U64) {
            return None;
        }
        if entry.ret == Raw::Void && L::UNIT_TAG != self.spec.nil_tag || L::RAW_FLAG.is_some() {
            return None;
        }
        let same = self.iv_is(Iv::Word(given[0], words), site.word.0, site.word.1)?;
        self.guard_or(same, slow);
        self.pin(site.pin);
        let mut taken = Vec::with_capacity(args.len());
        for (k, &w) in args.iter().enumerate() {
            let raw = entry.arg(k);
            let v = Iv::Word(w, words);
            taken.push(if raw == Raw::Bool {
                let ok = self.iv_tag_is(v, <L::Value as VmValue>::BOOL_TAG)?;
                self.guard_or(ok, slow);
                let one = self.i64c(1);
                self.fb.binary(BinaryOp::Band, w, one)
            } else {
                let x = self.value_num(v, slow)?;
                self.float_word(x, raw, slow)
            });
        }
        let offset = self.ptrc(self.lay.t_raw as i64);
        let area = self.fb.binary(BinaryOp::Iadd, self.th, offset);
        for (k, word) in taken.into_iter().enumerate() {
            self.fb.store(MemKind::I64, area, word, 8 * k as i32);
        }
        let f = self.helper(entry.call as usize, &[PTR, PTR], Some(Type::I32));
        let count = self.ptrc(args.len() as i64);
        self.fb.call_fn(f, &[area, count]);
        let v = match entry.ret {
            Raw::Void => Iv::Nil,
            Raw::F64 => Iv::Num(self.fb.load(MemKind::F64, area, 0)),
            ret => {
                let word = self.fb.load(MemKind::I64, area, 0);
                if ret == Raw::Bool {
                    Iv::Bool(self.fb.convert(ConvOp::Wrap, Type::I32, word))
                } else {
                    Iv::Num(self.fb.convert(ConvOp::FromSint, Type::F64, word))
                }
            }
        };
        self.word_of(v, words, slow)
    }

    /// The register stack may have moved, if the thread was told of the function's call: where its
    /// registers are now.
    fn find_slots(&mut self) {
        let late = self.fb.load(MemKind::I32, self.frame, off::LATE);
        let zero = self.i32c(0);
        let told = self.fb.icmp(IntCC::Eq, late, zero);
        let (find, on) = (self.fb.create_block(), self.fb.create_block());
        self.fb.brif(told, find, &[], on, &[]);
        self.fb.switch_to_block(find);
        let base = self.fb.load_with(PTR_MEM, self.frame, off::BASE, MemFlags::new(AliasClass::FRAME).notrap());
        let size = self.ptrc(VS as i64);
        let at = self.fb.binary(BinaryOp::Imul, base, size);
        let all = self.fb.load(PTR_MEM, self.th, self.lay.t_sptr);
        let slots = self.fb.binary(BinaryOp::Iadd, all, at);
        self.fb.store_with(PTR_MEM, self.frame, slots, off::SLOTS, MemFlags::new(AliasClass::FRAME));
        self.reload();
        self.fb.jump(on, &[]);
        self.fb.switch_to_block(on);
    }
}

/// Of the code of a function of `count` parameters that is entered on words.
pub(in crate::bytecode::jit::translate) fn signature(count: usize) -> Signature {
    let mut params = vec![PTR];
    params.resize(3 + count, Type::I64);
    Signature::own(params, vec![Type::I64])
}
