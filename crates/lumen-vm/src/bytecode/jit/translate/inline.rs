//! Callees run in place of their call (`Lang::CALL_FEEDBACK`): when the interpreter saw a call
//! site enter one prototype whose body is a short straight line of reads, arithmetic and at
//! most one number store, native code evaluates that body on the caller's registers without
//! a frame. Nothing is written before the body's last guard, so any guard that fails (another
//! callee, a cache miss, a non-number operand) branches to the real call, which starts over.
use std::rc::Rc;

use lumen_codegen::{BinaryOp, Block, ConvOp, FloatCC, IntCC, MemKind, Type, Value as V};

use super::{fcc, Fallback, Src, Tr, PAYLOAD};
use crate::bytecode::jit::analyze::Kind;
use crate::bytecode::jit::{off, EntryReg, ExtJit, PackFns};
use crate::bytecode::op::{CmpOp, Op, CMP_NEGATE};
use crate::bytecode::{Lang, Proto};
use crate::value::VmValue;

/// Code words of the longest body run in place.
const MAX_WORDS: usize = 96;
/// Forward conditional jumps of one body.
const MAX_BRANCHES: usize = 3;

/// What a callee register holds while its body is evaluated.
#[derive(Clone, Copy)]
enum Iv {
    /// The value of a caller register (in its slot: the call synced its window).
    Reg(usize),
    Nil,
    Num(V),
    Bool(V),
    /// A borrowed word read from an object.
    Word(V, PackFns),
}

impl<L: Lang> Tr<'_, '_, L> {
    /// The prototype to run in place of the call at `pc`, if its body qualifies.
    pub(super) fn inline_target(&self, pc: usize, c: usize) -> Option<Rc<Proto<L>>> {
        if self.aot || !L::CALL_FEEDBACK || c != 2 || L::JIT_FRAME.and_then(|f| f.inline).is_none() {
            return None;
        }
        let q = self.p.jit.callee_at::<L>(pc)?;
        let refused = leaf_refusal(&q);
        if crate::bytecode::jit::log_enabled() {
            eprintln!("[vm-jit] {}@{pc}: callee {} {}", self.p.name, q.name, refused.as_deref().unwrap_or("runs in place"));
        }
        refused.is_none().then_some(q)
    }

    /// Evaluate `q` for the call in `R(a)` with `nargs` arguments and store its result in
    /// `R(a)`, then jump to `join`; every guard branches to `bail`, and so does the block
    /// built so far when the body turns out not to qualify.
    pub(super) fn inline_leaf(&mut self, pc: usize, q: &Proto<L>, a: usize, nargs: usize, bail: Block, join: Block) {
        let env = vec![None; q.max_stack as usize];
        self.inline_path(pc, q, a, nargs, bail, join, env, 0, &mut { MAX_BRANCHES });
    }

    /// One path of the body from `at` to its `Return` (a forward conditional jump evaluates
    /// both of its paths separately, so no values merge).
    #[allow(clippy::too_many_arguments)]
    fn inline_path(
        &mut self,
        pc: usize,
        q: &Proto<L>,
        a: usize,
        nargs: usize,
        bail: Block,
        join: Block,
        env: Vec<Option<Iv>>,
        at: usize,
        branches: &mut usize,
    ) {
        if self.inline_body(pc, q, a, nargs, bail, join, env, at, branches).is_none() && !self.fb.is_filled() {
            self.fb.jump(bail, &[]);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn inline_body(
        &mut self,
        pc: usize,
        q: &Proto<L>,
        a: usize,
        nargs: usize,
        bail: Block,
        join: Block,
        mut env: Vec<Option<Iv>>,
        mut at: usize,
        branches: &mut usize,
    ) -> Option<()> {
        // Once the body stored, nothing may branch to the real call.
        let mut stored = false;
        loop {
            let i = q.insn(at)?;
            let (ia, ib, ic) = (i.a(), i.b(), i.c());
            let Some(op) = i.op() else {
                if stored {
                    return None;
                }
                match L::jit_ext(&i) {
                    ExtJit::LeafRead { writes, read, .. } => {
                        let qp = q as *const Proto<L> as *const u8;
                        let w = (read.get)(&mut self.fb, self.lang, qp, at, bail)?;
                        if let Some((first, count)) = writes {
                            for r in first as usize..first as usize + count as usize {
                                *env.get_mut(r)? = Some(Iv::Nil);
                            }
                        }
                        *env.get_mut(read.reg as usize)? = Some(Iv::Word(w, read.words));
                    }
                    ExtJit::Equal { dst, x, y, negate, identity, .. } => {
                        let x = self.entry_value(q, &mut env, x as usize, a, nargs, stored, bail)?;
                        let y = self.entry_value(q, &mut env, y as usize, a, nargs, stored, bail)?;
                        let e = self.value_equal(x, y, identity, bail)?;
                        let v = if negate {
                            let one = self.i32c(1);
                            self.fb.binary(BinaryOp::Bxor, e, one)
                        } else {
                            e
                        };
                        *env.get_mut(dst as usize)? = Some(Iv::Bool(v));
                    }
                    _ => return None,
                }
                at += i.len as usize;
                continue;
            };
            match op {
                Op::Nop => {}
                Op::Jump | Op::JumpX => {
                    at = i.target(at).filter(|&t| t > at)?;
                    continue;
                }
                Op::JumpIf | Op::JumpIfNot | Op::JumpIfEq | Op::JumpIfNe | Op::JumpIfLt | Op::JumpIfLe | Op::JumpIfGt
                | Op::JumpIfGe
                    if !stored && *branches > 0 =>
                {
                    *branches -= 1;
                    let target = i.target(at).filter(|&t| t > at)?;
                    let (cond, negate) = if matches!(op, Op::JumpIf | Op::JumpIfNot) {
                        match self.entry_value(q, &mut env, ia, a, nargs, stored, bail)? {
                            Iv::Bool(v) => (v, op == Op::JumpIfNot),
                            _ => return None,
                        }
                    } else {
                        let x = self.entry_value(q, &mut env, ia, a, nargs, stored, bail)?;
                        let x = self.value_num(x, bail)?;
                        let y = self.entry_value(q, &mut env, (i.aux & 0xff) as usize, a, nargs, stored, bail)?;
                        let y = self.value_num(y, bail)?;
                        (self.fb.fcmp(fcc(CmpOp::of(op)?), x, y), i.aux & CMP_NEGATE != 0)
                    };
                    let (yes, no) = (self.fb.create_block(), self.fb.create_block());
                    self.fb.brif(cond, yes, &[], no, &[]);
                    let (taken, fall) = if negate { (no, yes) } else { (yes, no) };
                    self.fb.switch_to_block(taken);
                    self.inline_path(pc, q, a, nargs, bail, join, env.clone(), target, branches);
                    self.fb.switch_to_block(fall);
                }
                Op::Not => match self.entry_value(q, &mut env, ib, a, nargs, stored, bail)? {
                    Iv::Bool(v) => {
                        let one = self.i32c(1);
                        let n = self.fb.binary(BinaryOp::Bxor, v, one);
                        *env.get_mut(ia)? = Some(Iv::Bool(n));
                    }
                    _ => return None,
                },
                Op::Move => {
                    let v = self.entry_value(q, &mut env, ib, a, nargs, stored, bail)?;
                    *env.get_mut(ia)? = Some(v);
                }
                Op::LoadNil => {
                    for r in ia..=ia + ib {
                        *env.get_mut(r)? = Some(Iv::Nil);
                    }
                }
                Op::LoadBool if ic == 0 => {
                    let v = self.i32c((ib != 0) as i64);
                    *env.get_mut(ia)? = Some(Iv::Bool(v));
                }
                Op::LoadK => {
                    let k = L::num(q.consts.get(i.du())?)?;
                    let v = self.fb.f64const(k);
                    *env.get_mut(ia)? = Some(Iv::Num(v));
                }
                Op::GetField if !stored => {
                    let fs = L::JIT_FIELD.filter(|f| f.words.layout.word_size == 8)?;
                    let obj = self.entry_value(q, &mut env, ib, a, nargs, stored, bail)?;
                    let obj = self.value_addr(obj, bail)?;
                    let qp = q as *const Proto<L> as *const u8;
                    let v = match fs.num.filter(|n| (n.key)(qp, i.k())) {
                        Some(n) => Iv::Num((n.get)(&mut self.fb, obj, bail)),
                        None => {
                            let cells = q.ic(i.ic()) as *const std::cell::Cell<L::Ic>;
                            Iv::Word((fs.get)(&mut self.fb, cells, obj, bail)?, fs.words)
                        }
                    };
                    *env.get_mut(ia)? = Some(v);
                }
                Op::GetIndex if !stored => {
                    let es = L::JIT_ELEM.filter(|e| e.words.layout.word_size == 8)?;
                    let obj = self.entry_value(q, &mut env, ib, a, nargs, stored, bail)?;
                    let idx = self.entry_value(q, &mut env, ic, a, nargs, stored, bail)?;
                    let idx = self.value_num(idx, bail)?;
                    let obj = self.value_addr(obj, bail)?;
                    let w = (es.get)(&mut self.fb, obj, idx, bail);
                    *env.get_mut(ia)? = Some(Iv::Word(w, es.words));
                }
                op @ (Op::Add | Op::Sub | Op::Mul | Op::Div | Op::AddK | Op::SubK | Op::MulK | Op::DivK) if !stored => {
                    let x = self.entry_value(q, &mut env, ib, a, nargs, stored, bail)?;
                    let x = self.value_num(x, bail)?;
                    let y = if matches!(op, Op::AddK | Op::SubK | Op::MulK | Op::DivK) {
                        let k = L::num(q.consts.get(ic)?)?;
                        self.fb.f64const(k)
                    } else {
                        let y = self.entry_value(q, &mut env, ic, a, nargs, stored, bail)?;
                        self.value_num(y, bail)?
                    };
                    let bop = match op {
                        Op::Add | Op::AddK => BinaryOp::Fadd,
                        Op::Sub | Op::SubK => BinaryOp::Fsub,
                        Op::Mul | Op::MulK => BinaryOp::Fmul,
                        _ => BinaryOp::Fdiv,
                    };
                    let v = self.fb.binary(bop, x, y);
                    *env.get_mut(ia)? = Some(Iv::Num(v));
                }
                Op::Neg if !stored => {
                    let x = self.entry_value(q, &mut env, ib, a, nargs, stored, bail)?;
                    let x = self.value_num(x, bail)?;
                    // `-0.0 - x` is the negation of every number, zeros and NaN included.
                    let zero = self.fb.f64const(-0.0);
                    let v = self.fb.binary(BinaryOp::Fsub, zero, x);
                    *env.get_mut(ia)? = Some(Iv::Num(v));
                }
                op @ (Op::Lt | Op::Le | Op::Gt | Op::Ge) if !stored => {
                    let x = self.entry_value(q, &mut env, ib, a, nargs, stored, bail)?;
                    let x = self.value_num(x, bail)?;
                    let y = self.entry_value(q, &mut env, ic, a, nargs, stored, bail)?;
                    let y = self.value_num(y, bail)?;
                    let v = self.fb.fcmp(fcc(CmpOp::of(op)?), x, y);
                    *env.get_mut(ia)? = Some(Iv::Bool(v));
                }
                Op::SetField if !stored => {
                    let set = L::JIT_FIELD.filter(|f| f.words.layout.word_size == 8)?.set?;
                    // The store is the body's last guard: what follows must be a `Return` of
                    // nothing or of a value already at hand.
                    let ret = q.insn(at + i.len as usize)?;
                    let at_hand = match ret.b() {
                        1 => true,
                        2 => matches!(env.get(ret.a())?, Some(Iv::Nil | Iv::Num(_) | Iv::Bool(_) | Iv::Reg(_))),
                        _ => false,
                    };
                    if ret.op() != Some(Op::Return) || !at_hand {
                        return None;
                    }
                    let v = self.entry_value(q, &mut env, ia, a, nargs, stored, bail)?;
                    let n = self.value_num(v, bail)?;
                    let obj = self.entry_value(q, &mut env, ib, a, nargs, stored, bail)?;
                    let obj = self.value_addr(obj, bail)?;
                    let cells = q.ic(i.ic()) as *const std::cell::Cell<L::Ic>;
                    if !(set.num)(&mut self.fb, cells, obj, n, bail) {
                        return None;
                    }
                    stored = true;
                }
                Op::Return => {
                    let v = match ib {
                        1 => Iv::Nil,
                        2 => self.entry_value(q, &mut env, ia, a, nargs, stored, bail)?,
                        _ => return None,
                    };
                    return self.inline_result(pc, v, a, stored, bail, join);
                }
                _ => return None,
            }
            at += i.len as usize;
        }
    }

    /// The value of callee register `r`, from the body or from the call (`Lang::jit_entry_reg`).
    #[allow(clippy::too_many_arguments)]
    fn entry_value(&mut self, q: &Proto<L>, env: &mut [Option<Iv>], r: usize, a: usize, nargs: usize, stored: bool, bail: Block) -> Option<Iv> {
        if let Some(v) = *env.get(r)? {
            return Some(v);
        }
        let v = match L::jit_entry_reg(q, r, nargs) {
            EntryReg::Arg(k) if k < nargs => Iv::Reg(a + 1 + k),
            EntryReg::Receiver if L::CALL_RECEIVER && a > 0 => Iv::Reg(a - 1),
            EntryReg::ReceiverTagged(tag) if L::CALL_RECEIVER && a > 0 && !stored => {
                let t = self.tag(a - 1);
                let ok = self.is_tag(t, tag);
                self.guard_or(ok, bail);
                Iv::Reg(a - 1)
            }
            EntryReg::Nil => Iv::Nil,
            _ => return None,
        };
        env[r] = Some(v);
        Some(v)
    }

    fn value_num(&mut self, v: Iv, bail: Block) -> Option<V> {
        match v {
            Iv::Num(x) => Some(x),
            Iv::Reg(r) => match (self.var(r), self.kind(r)) {
                (Some(var), Kind::Num) => Some(self.fb.use_var(var)),
                _ => {
                    let t = self.tag(r);
                    let ok = self.is_tag(t, self.spec.num_tag);
                    self.guard_or(ok, bail);
                    Some(self.payload_f64(r))
                }
            },
            Iv::Word(w, words) => {
                let ok = self.word_is_num(words.layout, w);
                self.guard_or(ok, bail);
                Some(self.fb.convert(ConvOp::Bitcast, Type::F64, w))
            }
            Iv::Nil | Iv::Bool(_) => None,
        }
    }

    /// Whether `x` equals `y` under an `ExtJit::Equal` (an `I32` truth value): two numbers, or
    /// two words that are the same bits or differ within one tag of `identity`; any other pair
    /// goes to `bail`.
    fn value_equal(&mut self, x: Iv, y: Iv, identity: u64, bail: Block) -> Option<V> {
        let (Iv::Word(wx, words), Iv::Word(wy, _)) = (x, y) else {
            if !matches!(x, Iv::Num(_)) && !matches!(y, Iv::Num(_)) {
                return None;
            }
            let (a, b) = (self.value_num(x, bail)?, self.value_num(y, bail)?);
            return Some(self.fb.fcmp(FloatCC::Eq, a, b));
        };
        let lay = words.layout;
        let done = self.fb.create_block();
        let e = self.fb.append_block_param(done, Type::I32);
        let (nx, ny) = (self.word_is_num(lay, wx), self.word_is_num(lay, wy));
        let any = self.fb.binary(BinaryOp::Bor, nx, ny);
        let nums = self.fb.create_block();
        let others = self.fb.create_block();
        self.fb.brif(any, nums, &[], others, &[]);
        self.fb.switch_to_block(nums);
        let both = self.fb.binary(BinaryOp::Band, nx, ny);
        self.guard_or(both, bail);
        let (a, b) = (self.fb.convert(ConvOp::Bitcast, Type::F64, wx), self.fb.convert(ConvOp::Bitcast, Type::F64, wy));
        let r = self.fb.fcmp(FloatCC::Eq, a, b);
        self.fb.jump(done, &[r]);
        self.fb.switch_to_block(others);
        let same = self.fb.icmp(IntCC::Eq, wx, wy);
        let differ = self.fb.create_block();
        let one = self.i32c(1);
        self.fb.brif(same, done, &[one], differ, &[]);
        self.fb.switch_to_block(differ);
        let npm = self.i64c(!lay.payload_mask as i64);
        let (hx, hy) = (self.fb.binary(BinaryOp::Band, wx, npm), self.fb.binary(BinaryOp::Band, wy, npm));
        let one_tag = self.fb.icmp(IntCC::Eq, hx, hy);
        self.guard_or(one_tag, bail);
        let zero = self.i32c(0);
        for (t, &bw) in lay.by_tag.iter().enumerate().take(64) {
            let unique = lay.by_tag.iter().filter(|&&w| w == bw).count() == 1;
            if identity >> t & 1 == 0 || t as u8 == lay.num_tag || !unique || bw == lay.hole {
                continue;
            }
            let c = self.i64c(bw as i64);
            let is = self.fb.icmp(IntCC::Eq, hx, c);
            let next = self.fb.create_block();
            self.fb.brif(is, done, &[zero], next, &[]);
            self.fb.switch_to_block(next);
        }
        self.fb.jump(bail, &[]);
        self.fb.switch_to_block(done);
        Some(e)
    }

    /// The address of a value holding `v` (for the language's access emitters): a register's
    /// slot, or the frame's scratch value given the handle a word names (not retained).
    fn value_addr(&mut self, v: Iv, bail: Block) -> Option<V> {
        match v {
            Iv::Reg(r) => Some(self.slot_addr(r)),
            Iv::Word(w, words) => {
                let lay = words.layout;
                let handles = self.inline_handles_of(lay);
                if handles == 0 {
                    return None;
                }
                let npm = self.i64c(!lay.payload_mask as i64);
                let hi = self.fb.binary(BinaryOp::Band, w, npm);
                let pm = self.i64c(lay.payload_mask as i64);
                let pay = self.fb.binary(BinaryOp::Band, w, pm);
                let have = self.fb.create_block();
                for (t, &bw) in lay.by_tag.iter().enumerate().take(64) {
                    if handles >> t & 1 == 0 {
                        continue;
                    }
                    let c = self.i64c(bw as i64);
                    let eq = self.fb.icmp(IntCC::Eq, hi, c);
                    let hit = self.fb.create_block();
                    let next = self.fb.create_block();
                    self.fb.brif(eq, hit, &[], next, &[]);
                    self.fb.switch_to_block(hit);
                    let tag = self.i32c(t as i64);
                    self.fb.store(MemKind::I32U8, self.frame, tag, off::SCRATCH);
                    self.fb.store(MemKind::I64, self.frame, pay, off::SCRATCH + PAYLOAD);
                    self.fb.jump(have, &[]);
                    self.fb.switch_to_block(next);
                }
                self.fb.jump(bail, &[]);
                self.fb.switch_to_block(have);
                Some(self.scratch_addr())
            }
            _ => None,
        }
    }

    fn inline_result(&mut self, pc: usize, v: Iv, a: usize, stored: bool, bail: Block, join: Block) -> Option<()> {
        match v {
            Iv::Nil => {
                self.drop_reg(a);
                self.store_tag(a, self.spec.nil_tag);
            }
            Iv::Num(x) => {
                self.drop_reg(a);
                self.raw_num(a, x);
            }
            Iv::Bool(b) => {
                self.drop_reg(a);
                let s = self.slots();
                self.fb.store(MemKind::I32U8, s, b, Self::roff(a) + Self::BOOL);
                self.store_tag(a, <L::Value as VmValue>::BOOL_TAG);
            }
            Iv::Reg(r) => self.move_boxed(a, Src::Reg(r), pc, Fallback::Move(a, r)),
            Iv::Word(w, words) => {
                if stored {
                    return None;
                }
                let numb = self.fb.create_block();
                let other = self.fb.create_block();
                let isn = self.word_is_num(words.layout, w);
                self.fb.brif(isn, numb, &[], other, &[]);
                self.fb.switch_to_block(numb);
                self.drop_reg(a);
                let s = self.slots();
                self.fb.store(MemKind::I64, s, w, Self::roff(a) + PAYLOAD);
                self.store_tag(a, self.spec.num_tag);
                self.fb.jump(join, &[]);
                self.fb.switch_to_block(other);
                let hole = self.i64c(words.layout.hole as i64);
                let ok = self.fb.icmp(IntCC::Ne, w, hole);
                self.guard_or(ok, bail);
                self.store_word(words, a, w, join);
                return Some(());
            }
        }
        self.fb.jump(join, &[]);
        Some(())
    }
}

/// Why `q` is not a body [`Tr::inline_leaf`] may evaluate (short, straight-line, ending in a
/// `Return`, made of the ops it knows); `None` when it is.
fn leaf_refusal<L: Lang>(q: &Proto<L>) -> Option<String> {
    if q.vararg || q.bind || q.code.len() > MAX_WORDS {
        return Some(format!("is not a short fixed-arity body ({} words)", q.code.len()));
    }
    let (mut at, mut returns) = (0, false);
    while let Some(i) = q.insn(at) {
        match i.op() {
            Some(Op::Return) => returns = true,
            Some(
                Op::Nop | Op::Move | Op::LoadNil | Op::LoadBool | Op::LoadK | Op::GetField | Op::GetIndex | Op::SetField
                | Op::Add | Op::Sub | Op::Mul | Op::Div | Op::AddK | Op::SubK | Op::MulK | Op::DivK | Op::Lt | Op::Le
                | Op::Gt | Op::Ge | Op::Not | Op::Neg | Op::Jump | Op::JumpX | Op::JumpIf | Op::JumpIfNot | Op::JumpIfEq | Op::JumpIfNe
                | Op::JumpIfLt | Op::JumpIfLe | Op::JumpIfGt | Op::JumpIfGe,
            ) => {}
            Some(op) => return Some(format!("has {op:?} at {at}")),
            None if matches!(L::jit_ext(&i), ExtJit::LeafRead { .. } | ExtJit::Equal { .. }) => {}
            None => return Some(format!("has extension op {} at {at}", i.opcode())),
        }
        at += i.len as usize;
    }
    (!returns).then(|| "does not return".into())
}