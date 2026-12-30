//! Calls from native code that only native code knows of ([`Lang::JIT_LATE`]). The callee's native
//! frame says all there is to say of the call. The thread's frame and what the language keeps of a
//! call are made from it when code asks for them that is not native, with those of the calls around
//! it ([`helpers::tell`]). Most calls return before anything did.

use lumen_codegen::ir::{BinaryOp, IntCC, MemKind, Signature, Type};
use lumen_codegen::{Block, FunctionBuilder, Value as V};

use super::inline::Iv;
use super::{Tr, CLOSURE_PROTO, PAYLOAD, PTR, PTR_MEM, VS};
use crate::bytecode::jit::analyze::{RegSet, Window};
use crate::bytecode::jit::frozen::{Frozen, StandIn};
use crate::bytecode::jit::{helpers, off, Bound, EntryReg, NativeSite, NativeUse};
use crate::bytecode::{Lang, Proto};

/// The registers of `p` that every call hands over with nothing to release in them.
pub(super) fn window<L: Lang>(p: &Proto<L>, aot: bool) -> Option<Window> {
    if L::JIT_LATE.is_none() || aot || p.vararg || p.bind {
        return None;
    }
    let mut w = Window { nil: RegSet::default(), scratch: RegSet::default() };
    let params = p.nparams as usize;
    let of = |r| L::jit_entry_reg(p, r, params);
    if params > 0 && of(0) == EntryReg::Unknown || (0..p.max_stack.into()).any(|r| matches!(of(r), EntryReg::List { .. })) {
        return None;
    }
    for r in params..p.max_stack as usize {
        match of(r) {
            EntryReg::Nil => w.nil.insert(r),
            EntryReg::Unknown => w.scratch.insert(r),
            _ => {}
        }
    }
    Some(w)
}

/// A call that [`Tr::late_call`] makes.
pub(super) struct Late<'a, L: Lang> {
    q: &'a Frozen<L>,
    count: for<'f> fn(&mut FunctionBuilder<'f>, V, Block),
    /// The registers of the callee that get nil, and the one that gets the receiver, with the tag that
    /// it has to have.
    nils: Vec<usize>,
    receiver: Option<(usize, Option<u8>)>,
    /// The register that gets this constant, tag and payload word.
    given: Option<(usize, (u8, u64))>,
    /// It is made instead of the one of the native in the register of the callee.
    stand: Option<&'a StandIn<L>>,
}

impl<'a, L: Lang> Tr<'a, '_, L> {
    /// Tell the thread and the language of the running frame, before code that goes by what they
    /// keep of it.
    pub(super) fn told(&mut self) {
        if L::JIT_LATE.is_none() || self.told {
            return;
        }
        let late = self.fb.load(MemKind::I32, self.frame, off::LATE);
        let zero = self.i32c(0);
        let known = self.fb.icmp(IntCC::Eq, late, zero);
        let (tell, on) = (self.fb.create_block(), self.fb.create_block());
        self.fb.brif(known, on, &[], tell, &[]);
        self.fb.switch_to_block(tell);
        self.fb.mark_cold();
        self.tell(self.frame);
        self.fb.jump(on, &[]);
        self.fb.switch_to_block(on);
    }

    /// The call of `h_tell` for the frame at `frame`.
    pub(super) fn tell(&mut self, frame: V) {
        let f = self.helper(helpers::h_tell::<L> as helpers::HTell<L> as usize, &[PTR], None);
        self.fb.call_fn(f, &[frame]);
    }

    /// The words the running function is bound to, of which its frame keeps the first.
    pub(super) fn own_words(&mut self) -> Bound {
        if let Some(own) = &self.unit.own {
            return Bound::Known(std::rc::Rc::as_ptr(own));
        }
        let o = self.ptrc(off::SCOPE as i64);
        Bound::At(self.fb.binary(BinaryOp::Iadd, self.frame, o))
    }

    /// The index of the running frame's register 0.
    pub(super) fn own_base(&mut self) -> V {
        let (first, slots) = (self.fb.load(PTR_MEM, self.th, self.lay.t_sptr), self.slots());
        let bytes = self.fb.binary(BinaryOp::Isub, slots, first);
        let shift = self.ptrc(VS.trailing_zeros().into());
        self.fb.binary(BinaryOp::Ushr, bytes, shift)
    }

    /// The closure of the function `handle` and the first word it is bound to, when it is one of `q`,
    /// whose calls make nothing but lists of their arguments; else to `miss`. Functions of one prototype
    /// are all the same to it, also those made anew for each call.
    pub(super) fn function_of(&mut self, handle: V, q: &Frozen<L>, miss: Block) -> Option<(V, V)> {
        let spec = L::JIT_FUNCTION?;
        L::JIT_LATE.filter(|late| !self.aot && (late.plain)(q.whole()))?;
        self.guard_epoch(miss);
        let closure = (spec.closure)(&mut self.fb, handle, Some(miss))?;
        self.guard_proto(closure, q, miss);
        let scope = (spec.scope)(&mut self.fb, handle);
        Some((closure, scope))
    }

    /// To `miss` unless `closure` is one of `q`.
    pub(super) fn guard_proto(&mut self, closure: V, q: &Frozen<L>, miss: Block) {
        let held = self.fb.load_with(PTR_MEM, closure, self.lay.cl_proto, CLOSURE_PROTO);
        let past = self.ptrc(self.lay.rc_value as i64);
        let proto = self.fb.binary(BinaryOp::Iadd, held, past);
        let want = self.ptrc(q.at() as i64);
        let same = self.fb.icmp(IntCC::Eq, proto, want);
        self.guard_or(same, miss);
    }

    /// The call at `pc` of the function in `R(a)` with `n` arguments for `c - 1` results, when one
    /// prototype was seen there that can be entered so.
    pub(super) fn late(&self, at: (usize, usize, usize, usize)) -> Option<Late<'a, L>> {
        self.late_of(self.p.jit.callee_at(at.0)?, at)
    }

    /// The same for a call that is of `q`.
    fn late_of(&self, q: &'a Frozen<L>, (pc, a, n, c): (usize, usize, usize, usize)) -> Option<Late<'a, L>> {
        let late = L::JIT_LATE.filter(|_| !self.aot && L::JIT_FUNCTION.is_some() && self.outer.is_none() && a > 0 && (1..=2).contains(&c))?;
        if q.vararg || q.bind || q.locked {
            return None;
        }
        let reads_receiver = (late.callee)(q.whole()).filter(|_| (late.site)(self.p.whole(), pc))?;
        let mut nils = Vec::new();
        let mut receiver = None;
        for r in 0..q.max_stack as usize {
            match L::jit_entry_reg(q.whole(), r, n) {
                EntryReg::Arg(k) if k == r => {}
                EntryReg::Receiver if reads_receiver => receiver = Some((r, None)),
                EntryReg::ReceiverTagged(tag) if reads_receiver => receiver = Some((r, Some(tag))),
                EntryReg::Nil | EntryReg::Receiver | EntryReg::ReceiverTagged(_) => nils.push(r),
                EntryReg::Unknown if r < n => nils.push(r),
                EntryReg::Unknown => break,
                EntryReg::Arg(_) | EntryReg::List { .. } => return None,
            }
        }
        Some(Late { q, count: late.count, nils, receiver, given: None, stand: None })
    }

    /// The call at `pc` of the native in `R(a)` with the `n` arguments after it, when one function did
    /// its work so far: a call of that with the receiver or the native behind the arguments.
    pub(super) fn stand_in_call(&mut self, (pc, a, n, c): (usize, usize, usize, usize)) -> bool {
        let p = self.p;
        let (Some(site), Some(stand)) = (p.jit.native_at(pc), p.jit.stand_in_at(pc)) else { return false };
        let (args, f) = match site.what {
            NativeUse::Each(op) => (op.args(), a + 1),
            NativeUse::Body(call) => (call.args.into(), a + 1 + usize::from(call.callback)),
            _ => return false,
        };
        if n != args || [a - 1, a, f].iter().any(|&r| self.var(r).is_some()) {
            return false;
        }
        let Some(late) = self.late_of(stand.function(), (pc, a, n + 1, c)) else { return false };
        let late = match site.what {
            NativeUse::Each(_) => Late { receiver: Some((n, None)), stand: Some(stand), ..late },
            _ => Late { receiver: None, given: Some((n, site.word)), stand: Some(stand), ..late },
        };
        let (slow, join) = (self.fb.create_block(), self.fb.create_block());
        if self.guard_stand_in([Iv::Reg(a), Iv::Reg(a - 1), Iv::Reg(f)], &site, stand, slow).is_some() {
            self.late_call((pc, a, n, c), late, slow, join);
        } else if !self.fb.is_filled() {
            self.fb.jump(slow, &[]);
        }
        self.slow_call(pc, slow, join);
        true
    }

    /// To `miss` unless `stand` does the work of the call that `site` is for: of `callee` with the
    /// receiver `recv` and the callback `f`.
    pub(super) fn guard_stand_in(&mut self, [callee, recv, f]: [Iv; 3], site: &NativeSite, stand: &StandIn<L>, miss: Block) -> Option<()> {
        let spec = L::JIT_FUNCTION?;
        self.pin(site.pin.clone());
        self.pin(stand.pin.clone());
        let same = self.iv_is(callee, site.word.0, site.word.1)?;
        self.guard_or(same, miss);
        self.guard_epoch(miss);
        if !matches!(f, Iv::Fn(_)) {
            let is_fn = self.iv_tag_is(f, self.spec.call?.tag)?;
            self.guard_or(is_fn, miss);
            let handle = self.value_handle(f)?;
            let closure = (spec.closure)(&mut self.fb, handle, Some(miss))?;
            self.guard_proto(closure, stand.callback(), miss);
        }
        let NativeUse::Each(op) = site.what else { return Some(()) };
        let (len, tags) = (L::JIT_EACH?, L::JIT_ELEM?.tags);
        let list = self.value_addr(recv, tags, miss)?;
        len(&mut self.fb, list, miss);
        if op.lists() {
            let room = self.helper(L::JIT_EACH_LIST?.room as usize, &[PTR, PTR, Type::F64], Some(PTR));
            let none = self.fb.f64const(0.0);
            let room = self.fb.call_fn(room, &[self.lang, list, none])[0];
            let null = self.ptrc(0);
            let makes = self.fb.icmp(IntCC::Ne, room, null);
            self.guard_or(makes, miss);
        }
        Some(())
    }

    /// Store a function, by its tag and payload word, to the slot of register `r`, which holds nothing to release.
    fn store_function(&mut self, r: usize, (tag, word): (u8, u64)) {
        let function = self.ptrc(word as i64);
        self.rc_inc_ptr(function);
        self.store_tag(r, tag);
        let (s, word) = (self.slots(), self.i64c(word as i64));
        self.fb.store(MemKind::I64, s, word, Self::roff(r) + PAYLOAD);
    }

    /// Make the call `late` at `pc` of the function in `R(a)` with the `n` arguments after it for
    /// `c - 1` results. It continues at `join`, or at `slow` with nothing done.
    pub(super) fn late_call(&mut self, (pc, a, n, c): (usize, usize, usize, usize), late: Late<'a, L>, slow: Block, join: Block) {
        let Late { q, count, nils, receiver, given, stand } = late;
        let (closure, scope) = match stand {
            Some(stand) => (self.ptrc(stand.closure as i64), self.i64c(stand.scope as i64)),
            None => {
                let handle = self.value_handle(Iv::Reg(a)).expect("a register has its handle");
                self.function_of(handle, q, slow).expect("a function that is called so")
            }
        };
        let lay = &self.lay;
        let p_dentry = lay.p_dentry;
        let (t_jtop, t_jend, t_send, jfs) = (lay.t_jtop, lay.t_jend, lay.t_send, lay.jf_size);
        let th = self.th;
        self.inlined.push(q);
        let proto = self.ptrc(q.at() as i64);
        let zero = self.ptrc(0);
        let entry = self.fb.load(PTR_MEM, proto, p_dentry);
        let has = self.fb.icmp(IntCC::Ne, entry, zero);
        self.guard_or(has, slow);
        let jf = self.fb.load(PTR_MEM, th, t_jtop);
        let end = self.fb.load(PTR_MEM, th, t_jend);
        let free = self.fb.icmp(IntCC::Ne, jf, end);
        self.guard_or(free, slow);
        let (own, past) = (self.slots(), self.ptrc((a + 1 + q.max_stack as usize) as i64 * VS as i64));
        let extent = self.fb.binary(BinaryOp::Iadd, own, past);
        let end = self.fb.load(PTR_MEM, th, t_send);
        let fits = self.fb.icmp(IntCC::Ule, extent, end);
        self.guard_or(fits, slow);
        let waits = u32::from(self.may_wait(pc, slow));
        // Something is due, which is no reason to compile this again.
        let full = self.fb.create_block();
        if let Some((_, Some(tag))) = receiver {
            let s = self.slots();
            let t = self.fb.load(MemKind::I32U8, s, Self::roff(a - 1));
            let ok = self.is_tag(t, tag);
            self.guard_or(ok, full);
        }
        count(&mut self.fb, self.lang, full);
        if let Some(stand) = stand {
            self.drop_reg(a);
            self.store_function(a, stand.value);
            self.facts.forget(a);
        }

        // The callee's registers that nothing sets hold nothing to release.
        let set = |at: usize| nils.contains(&(at - a - 1)) || receiver.is_some_and(|(r, _)| r == at - a - 1) || given.is_some_and(|(r, _)| r == at - a - 1);
        let left: Vec<usize> = (a + 1 + n..self.n())
            .filter(|&at| !set(at) && self.an.dirty[self.cur].contains(at) && !self.known_trivial(at) && !self.clean.contains(at))
            .collect();
        if !left.is_empty() {
            self.release_counted(&left);
        }
        let nil = self.i64c(self.spec.nil_tag as i64);
        for r in nils {
            let at = a + 1 + r;
            if at < self.n() {
                self.drop_reg(at);
            }
            let s = self.slots();
            self.fb.store(MemKind::I64, s, nil, Self::roff(at));
        }
        if let Some((r, value)) = given {
            let at = a + 1 + r;
            if at < self.n() {
                self.drop_reg(at);
            }
            self.store_function(at, value);
        }
        match receiver {
            Some((r, _)) => {
                let at = a + 1 + r;
                if at < self.n() {
                    self.drop_reg(at);
                }
                let s = self.slots();
                let w0 = self.fb.load(MemKind::I64, s, Self::roff(a - 1));
                let w1 = self.fb.load(MemKind::I64, s, Self::roff(a - 1) + PAYLOAD);
                self.fb.store(MemKind::I64, s, w0, Self::roff(at));
                self.fb.store(MemKind::I64, s, w1, Self::roff(at) + PAYLOAD);
            }
            None => self.drop_slot(a as i32 - 1),
        }
        let s = self.slots();
        self.fb.store(MemKind::I64, s, nil, Self::roff(a - 1));

        let win = self.ptrc((a as i64 + 1) * VS as i64);
        let slots = self.fb.binary(BinaryOp::Iadd, s, win);
        self.fb.store(PTR_MEM, jf, slots, self.lay.jf_slots);
        self.fb.store(PTR_MEM, jf, closure, off::CLOSURE);
        let one = self.i64c(1);
        self.fb.store(MemKind::I64, jf, one, off::RAISED);
        self.fb.store(MemKind::I64, jf, scope, off::SCOPE);
        let (at, wanted) = (self.i32c(pc as i64 + 1), self.i32c(c as i64));
        self.fb.store(MemKind::I32, jf, at, off::AT);
        self.fb.store(MemKind::I32, jf, wanted, off::LATE);
        let size = self.ptrc(jfs as i64);
        let next = self.fb.binary(BinaryOp::Iadd, jf, size);
        self.fb.store(PTR_MEM, th, next, t_jtop);
        let sig = self.fb.func.import_signature(Signature::own(vec![PTR], vec![Type::I64]));
        self.wait(waits as i64);
        let word = self.fb.call_indirect(sig, entry, &[jf])[0];
        self.wait(-(waits as i64));
        self.returned(pc, (word, jf), a, join);

        self.fb.switch_to_block(full);
        self.fb.mark_cold();
        let st = self.call_pc(helpers::h_call::<L> as helpers::H1<L> as usize, pc, None);
        self.status(st, pc);
        self.fb.jump(join, &[]);
    }
}
