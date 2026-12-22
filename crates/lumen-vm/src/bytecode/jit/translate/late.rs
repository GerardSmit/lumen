//! Calls from native code that only native code knows of ([`Lang::JIT_LATE`]). The callee's native
//! frame says all there is to say of the call. The thread's frame and what the language keeps of a
//! call are made from it when code asks for them that is not native, with those of the calls around
//! it ([`helpers::tell`]). Most calls return before anything did.

use lumen_codegen::ir::{BinaryOp, IntCC, MemFlags, MemKind, Signature, Type};
use lumen_codegen::{AliasClass, Block, Value as V};

use super::{Tr, CLOSURE_CLASS, PAYLOAD, PTR, PTR_MEM, SITE_WORDS, VS};
use crate::bytecode::jit::{helpers, off, Bound, EntryReg};
use crate::bytecode::Lang;

/// What a frame's native record says of it never changes while it runs.
fn own() -> MemFlags {
    MemFlags::new(AliasClass::FRAME).readonly().notrap()
}

/// The call that [`Tr::late_call`] makes: the closure, the way of the site that holds it and its
/// prototype.
pub(super) struct Callee {
    pub(super) closure: V,
    pub(super) way: V,
    pub(super) proto: V,
}

impl<L: Lang> Tr<'_, '_, L> {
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
        self.fb.load_with(PTR_MEM, self.frame, off::BASE, own())
    }

    /// The call at `pc` of the function in `R(a)` with the `n` arguments after it for `c - 1`
    /// results, when one prototype was seen there that can be entered so. It continues at `join`, or
    /// at `slow` with nothing done.
    pub(super) fn late_call(&mut self, (pc, a, n, c): (usize, usize, usize, usize), to: &Callee, slow: Block, join: Block) -> bool {
        let Some(late) = L::JIT_LATE.filter(|_| !self.aot && self.outer.is_none() && a > 0 && (1..=2).contains(&c)) else {
            return false;
        };
        let Some(q) = self.p.jit.callee_at(pc) else { return false };
        if q.vararg || q.bind || q.locked {
            return false;
        }
        let Some(reads_receiver) = (late.callee)(q.whole()).filter(|_| (late.site)(self.p.whole(), pc)) else { return false };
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
                EntryReg::Arg(_) => return false,
            }
        }
        let lay = &self.lay;
        let (p_dentry, p_dconsts, cl_upvals, c_words) = (lay.p_dentry, lay.p_dconsts, lay.cl_upvals, lay.c_words);
        let (t_jtop, t_jend, t_slen, jfs) = (lay.t_jtop, lay.t_jend, lay.t_slen, lay.jf_size);
        let th = self.th;
        self.inlined.push(q);
        let proto = self.ptrc(q.at() as i64);
        let same = self.fb.icmp(IntCC::Eq, to.proto, proto);
        self.guard_or(same, slow);
        let zero = self.ptrc(0);
        let bound = self.fb.icmp(IntCC::Ne, to.way, zero);
        self.guard_or(bound, slow);
        let entry = self.fb.load(PTR_MEM, proto, p_dentry);
        let has = self.fb.icmp(IntCC::Ne, entry, zero);
        self.guard_or(has, slow);
        let jf = self.fb.load(PTR_MEM, th, t_jtop);
        let end = self.fb.load(PTR_MEM, th, t_jend);
        let free = self.fb.icmp(IntCC::Ne, jf, end);
        self.guard_or(free, slow);
        let own_base = self.own_base();
        let past = self.ptrc((a + 1 + q.max_stack as usize) as i64);
        let extent = self.fb.binary(BinaryOp::Iadd, own_base, past);
        let len = self.fb.load(PTR_MEM, th, t_slen);
        let fits = self.fb.icmp(IntCC::Ule, extent, len);
        self.guard_or(fits, slow);
        let tails = (L::TAIL_NEST != 0).then(|| {
            let tails = self.fb.load_with(MemKind::I32, self.frame, off::TAILS, own());
            self.count_tail(pc, tails, slow)
        });
        // Something is due, which is no reason to compile this again.
        let full = self.fb.create_block();
        if let Some((_, Some(tag))) = receiver {
            let s = self.slots();
            let t = self.fb.load(MemKind::I32U8, s, Self::roff(a - 1));
            let ok = self.is_tag(t, tag);
            self.guard_or(ok, full);
        }
        (late.count)(&mut self.fb, self.lang, full);

        let nil = self.i64c(self.spec.nil_tag as i64);
        for r in nils {
            let at = a + 1 + r;
            if at < self.n() {
                self.drop_reg(at);
            }
            let s = self.slots();
            self.fb.store(MemKind::I64, s, nil, Self::roff(at));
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
        let first = self.ptrc(a as i64 + 1);
        let base = self.fb.binary(BinaryOp::Iadd, own_base, first);
        let consts = self.fb.load(PTR_MEM, proto, p_dconsts);
        let upvals = self.fb.load_with(PTR_MEM, to.closure, cl_upvals, MemFlags::new(CLOSURE_CLASS).readonly().stable());
        let scope = self.fb.load_with(MemKind::I64, to.way, c_words, SITE_WORDS);
        self.fb.store(PTR_MEM, jf, slots, self.lay.jf_slots);
        self.fb.store(PTR_MEM, jf, consts, self.lay.jf_consts);
        self.fb.store(PTR_MEM, jf, self.interp, self.lay.jf_interp);
        let none = self.i64c(0);
        self.fb.store(MemKind::I64, jf, none, self.lay.jf_resume);
        self.fb.store(PTR_MEM, jf, proto, self.lay.jf_chunk);
        self.fb.store(PTR_MEM, jf, upvals, off::UPVALS);
        let one = self.i64c(1);
        self.fb.store(MemKind::I64, jf, one, off::RAISED);
        self.fb.store(PTR_MEM, jf, base, off::BASE);
        self.fb.store(PTR_MEM, jf, to.closure, off::CLOSURE);
        self.fb.store(MemKind::I64, jf, scope, off::SCOPE);
        let (at, wanted) = (self.i32c(pc as i64 + 1), self.i32c(c as i64));
        self.fb.store(MemKind::I32, jf, at, off::AT);
        self.fb.store(MemKind::I32, jf, wanted, off::LATE);
        if let Some(tails) = tails {
            self.fb.store(MemKind::I32, jf, tails, off::TAILS);
        }
        let size = self.ptrc(jfs as i64);
        let next = self.fb.binary(BinaryOp::Iadd, jf, size);
        self.fb.store(PTR_MEM, th, next, t_jtop);
        let sig = self.fb.func.import_signature(Signature::new(vec![PTR], vec![Type::I64]));
        let word = self.fb.call_indirect(sig, entry, &[jf])[0];
        self.returned(pc, (word, jf), a, join);

        self.fb.switch_to_block(full);
        self.fb.mark_cold();
        let st = self.call_pc(helpers::h_call::<L> as helpers::H1<L> as usize, pc, None);
        self.status(st, pc);
        self.fb.jump(join, &[]);
        true
    }
}
