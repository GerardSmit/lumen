//! Bytecode → `lumen-codegen` IR for one prototype (see the contract in the module above).

use lumen_codegen::{
    AliasClass, BinaryOp, Block, ConvOp, FloatCC, FuncRef, Function, FunctionBuilder, IntCC, MemFlags,
    MemKind, Signature, Type, UnaryOp, Value as V, Variable,
};

use super::analyze::{self, Analysis, Assume, Kind, RegSet};
use super::helpers::{self, arith_index};
use super::{off, ExtJit, JitSpec, Truth};
use crate::bytecode::insn::Insn;
use crate::bytecode::op::{ArithOp, CmpOp, Op, CMP_NEGATE};
use crate::bytecode::{Lang, Proto};
use crate::exec::native::{PTR, PTR_MEM};
use crate::exec::tier::{exit, EXIT_ENTRY_FAIL, EXIT_RESUME, EXIT_RETURN, EXIT_THROW};
use crate::value::{VmValue, VALUE_LAYOUT};

const VS: i32 = VALUE_LAYOUT.size as i32;
const PAYLOAD: i32 = VALUE_LAYOUT.payload_offset as i32;
const BOOL: i32 = VALUE_LAYOUT.bool_offset as i32;

/// What a compile starts from (see [`Assume`]).
pub(crate) struct Hints<'a, V> {
    pub regs: &'a [V],
    pub header: Option<usize>,
    pub widen_pcs: Vec<u32>,
    pub widen_regs: [u64; 4],
}

/// Everything of a compile but the IR.
pub(crate) struct Rest {
    /// Helper addresses by import id.
    pub externs: Vec<u64>,
    pub osr: Vec<u32>,
    pub guarded: Vec<u32>,
    pub entries: Vec<Vec<(u8, bool)>>,
}

/// Where a boxed value is copied from.
#[derive(Clone, Copy)]
enum Src {
    Reg(usize),
    Const(usize),
    Upval(usize),
    /// At a pointer plus an offset (a cell's value).
    Mem(V, i32),
}

struct Tr<'a, 'f, L: Lang> {
    p: &'a Proto<L>,
    spec: JitSpec,
    an: Analysis,
    widen: Vec<u32>,
    fb: FunctionBuilder<'f>,
    frame: V,
    consts: V,
    upvals: V,
    slots: Variable,
    vars: Vec<Option<Variable>>,
    blocks: Vec<Option<Block>>,
    tail: Option<Block>,
    externs: Vec<u64>,
    funcs: Vec<(usize, FuncRef)>,
    guarded: Vec<u32>,
}

pub(crate) fn build<L: Lang>(p: &Proto<L>, h: &Hints<'_, L::Value>) -> Result<(Function, Rest), String> {
    let spec = L::JIT.ok_or("no JIT spec")?;
    if L::HAS_INT {
        return Err("integer languages are not compiled yet".into());
    }
    let mut widen = h.widen_pcs.clone();
    widen.sort_unstable();
    let assume = Assume {
        regs: h.regs,
        header: h.header,
        widen_pcs: &widen,
        widen_regs: RegSet::from_bits(h.widen_regs),
    };
    let an = analyze::analyze(p, &spec, &assume)?;
    let mut func = Function::new(format!("vm:{}", p.name), Signature::new(vec![PTR], vec![Type::I64]));
    let mut fb = FunctionBuilder::new(&mut func);
    let entry = fb.create_entry_block();
    let frame = fb.block_params(entry)[0];
    let ro = MemFlags::new(AliasClass::FRAME).readonly();
    let consts = fb.load_with(PTR_MEM, frame, off::CONSTS, ro);
    let upvals = fb.load_with(PTR_MEM, frame, off::UPVALS, ro);
    let slots = fb.declare_var(PTR);
    let vars = an
        .kinds
        .iter()
        .map(|k| match k {
            Kind::Num => Some(fb.declare_var(Type::F64)),
            Kind::Bool => Some(fb.declare_var(Type::I32)),
            _ => None,
        })
        .collect();
    let nblocks = an.insns.len();
    let mut tr = Tr {
        p,
        spec,
        an,
        widen,
        fb,
        frame,
        consts,
        upvals,
        slots,
        vars,
        blocks: vec![None; nblocks],
        tail: None,
        externs: Vec::new(),
        funcs: Vec::new(),
        guarded: Vec::new(),
    };
    tr.reload();
    let entries = tr.entries();
    tr.body()?;
    tr.finish_tail();
    let Tr {
        externs,
        mut guarded,
        an,
        fb,
        ..
    } = tr;
    fb.finish();
    guarded.sort_unstable();
    guarded.dedup();
    let osr = an.headers.iter().map(|&h| h as u32).collect();
    Ok((
        func,
        Rest {
            externs,
            osr,
            guarded,
            entries,
        },
    ))
}

impl<L: Lang> Tr<'_, '_, L> {
    // ---- constants, memory --------------------------------------------------------------

    fn i32c(&mut self, v: i64) -> V {
        self.fb.iconst(Type::I32, v)
    }
    fn i64c(&mut self, v: i64) -> V {
        self.fb.iconst(Type::I64, v)
    }
    fn slots(&mut self) -> V {
        self.fb.use_var(self.slots)
    }
    fn reload(&mut self) {
        let s = self.fb.load_with(PTR_MEM, self.frame, off::SLOTS, MemFlags::new(AliasClass::FRAME));
        self.fb.def_var(self.slots, s);
    }
    fn roff(r: usize) -> i32 {
        r as i32 * VS
    }
    fn src_addr(&mut self, s: Src) -> (V, i32) {
        match s {
            Src::Reg(r) => (self.slots(), Self::roff(r)),
            Src::Const(k) => (self.consts, k as i32 * VS),
            Src::Upval(u) => (self.upvals, u as i32 * VS),
            Src::Mem(p, o) => (p, o),
        }
    }
    fn tag_at(&mut self, s: Src) -> V {
        let (b, o) = self.src_addr(s);
        self.fb.load(MemKind::I32U8, b, o)
    }
    fn tag(&mut self, r: usize) -> V {
        self.tag_at(Src::Reg(r))
    }
    fn payload_f64(&mut self, r: usize) -> V {
        let s = self.slots();
        self.fb.load(MemKind::F64, s, Self::roff(r) + PAYLOAD)
    }
    fn store_tag(&mut self, r: usize, tag: u8) {
        let t = self.i32c(tag as i64);
        let s = self.slots();
        self.fb.store(MemKind::I32U8, s, t, Self::roff(r));
    }
    fn raw_num(&mut self, r: usize, v: V) {
        let s = self.slots();
        self.fb.store(MemKind::F64, s, v, Self::roff(r) + PAYLOAD);
        let tag = self.spec.num_tag;
        self.store_tag(r, tag);
    }
    fn raw_bool(&mut self, r: usize, v: V) {
        let s = self.slots();
        self.fb.store(MemKind::I32U8, s, v, Self::roff(r) + BOOL);
        self.store_tag(r, <L::Value as VmValue>::BOOL_TAG);
    }
    fn is_tag(&mut self, tag: V, want: u8) -> V {
        let w = self.i32c(want as i64);
        self.fb.icmp(IntCC::Eq, tag, w)
    }
    /// Whether bit `tag` of `mask` is set.
    fn in_mask(&mut self, mask: u64, tag: V) -> V {
        let t = self.fb.convert(ConvOp::Uext, Type::I64, tag);
        let m = self.i64c(mask as i64);
        let sh = self.fb.binary(BinaryOp::Ushr, m, t);
        let one = self.i64c(1);
        let bit = self.fb.binary(BinaryOp::Band, sh, one);
        let zero = self.i64c(0);
        self.fb.icmp(IntCC::Ne, bit, zero)
    }

    // ---- helpers ------------------------------------------------------------------------

    fn helper(&mut self, addr: usize, params: &[Type], ret: Option<Type>) -> FuncRef {
        if let Some(&(_, f)) = self.funcs.iter().find(|(a, _)| *a == addr) {
            return f;
        }
        let id = self.externs.len() as u32;
        self.externs.push(addr as u64);
        let sig = Signature::new(params.to_vec(), ret.into_iter().collect());
        let f = self.fb.func.import_function(sig, id);
        self.funcs.push((addr, f));
        f
    }
    /// `helper(frame, pc[, x]) -> u32`, reloading the slots after it.
    fn call_pc(&mut self, addr: usize, pc: usize, extra: Option<u32>) -> V {
        let mut params = vec![PTR, Type::I32];
        let pcv = self.i32c(pc as i64);
        let mut args = vec![self.frame, pcv];
        if let Some(x) = extra {
            params.push(Type::I32);
            let xv = self.i32c(x as i64);
            args.push(xv);
        }
        let f = self.helper(addr, &params, Some(Type::I32));
        let r = self.fb.call_fn(f, &args)[0];
        self.reload();
        r
    }

    // ---- exits --------------------------------------------------------------------------

    fn exit_tail(&mut self) -> Block {
        if let Some(b) = self.tail {
            return b;
        }
        let b = self.fb.create_block();
        self.fb.append_block_param(b, Type::I64);
        self.tail = Some(b);
        b
    }
    fn exit_word(&mut self, w: V) {
        let t = self.exit_tail();
        self.fb.jump(t, &[w]);
    }
    fn exit(&mut self, pc: usize, kind: u64) {
        let w = self.i64c(exit(pc, kind) as i64);
        self.exit_word(w);
    }
    /// The shared exit block: write every unboxed register back, return the word.
    fn finish_tail(&mut self) {
        let Some(t) = self.tail else { return };
        self.fb.switch_to_block(t);
        self.fb.mark_cold();
        let w = self.fb.block_params(t)[0];
        for r in 0..self.vars.len() {
            self.sync(r);
        }
        self.fb.ret(&[w]);
    }
    /// Continue only when `ok`; else exit to the interpreter at `pc` (a speculation guard).
    fn deopt_unless(&mut self, ok: V, pc: usize) {
        let cont = self.fb.create_block();
        let bad = self.fb.create_block();
        self.fb.brif(ok, cont, &[], bad, &[]);
        self.fb.switch_to_block(bad);
        self.fb.mark_cold();
        self.exit(pc, EXIT_RESUME);
        self.guarded.push(pc as u32);
        self.fb.switch_to_block(cont);
    }
    /// A helper status: continue on `STATUS_OK`, throw on `STATUS_THROW`, resume otherwise.
    fn status(&mut self, st: V, pc: usize) {
        let zero = self.i32c(0);
        let ok = self.fb.icmp(IntCC::Eq, st, zero);
        let cont = self.fb.create_block();
        let bad = self.fb.create_block();
        self.fb.brif(ok, cont, &[], bad, &[]);
        self.fb.switch_to_block(bad);
        self.fb.mark_cold();
        let one = self.i32c(1);
        let thrown = self.fb.icmp(IntCC::Eq, st, one);
        let tw = self.i64c(exit(pc, EXIT_THROW) as i64);
        let rw = self.i64c(exit(pc, EXIT_RESUME) as i64);
        let w = self.fb.select(thrown, tw, rw);
        self.exit_word(w);
        self.fb.switch_to_block(cont);
    }
    /// Throw when `st == 2` (the condition helpers).
    fn throw_if_two(&mut self, st: V, pc: usize) {
        let two = self.i32c(2);
        let thrown = self.fb.icmp(IntCC::Eq, st, two);
        let cont = self.fb.create_block();
        let bad = self.fb.create_block();
        self.fb.brif(thrown, bad, &[], cont, &[]);
        self.fb.switch_to_block(bad);
        self.fb.mark_cold();
        self.exit(pc, EXIT_THROW);
        self.fb.switch_to_block(cont);
    }

    // ---- registers ----------------------------------------------------------------------

    fn kind(&self, r: usize) -> Kind {
        self.an.kinds[r]
    }
    fn widened(&self, pc: usize) -> bool {
        self.widen.binary_search(&(pc as u32)).is_ok()
    }
    /// Write an unboxed register to its slot (which holds a trivially droppable value).
    fn sync(&mut self, r: usize) {
        let Some(var) = self.vars[r] else { return };
        let v = self.fb.use_var(var);
        if self.kind(r) == Kind::Num {
            self.raw_num(r, v);
        } else {
            self.raw_bool(r, v);
        }
    }
    fn sync_set(&mut self, s: &RegSet) {
        for r in 0..self.vars.len() {
            if s.contains(r) {
                self.sync(r);
            }
        }
    }
    /// A numeric operand: the unboxed value, or a boxed slot guarded to hold a number.
    fn num_in(&mut self, r: usize, pc: usize) -> V {
        match self.vars[r] {
            Some(var) => self.fb.use_var(var),
            None => {
                let t = self.tag(r);
                let ok = self.is_tag(t, self.spec.num_tag);
                self.deopt_unless(ok, pc);
                self.payload_f64(r)
            }
        }
    }
    fn store_num(&mut self, r: usize, v: V) -> Result<(), String> {
        match (self.vars[r], self.kind(r)) {
            (Some(var), Kind::Num) => self.fb.def_var(var, v),
            (None, _) => {
                self.drop_reg(r);
                self.raw_num(r, v);
            }
            _ => return Err(format!("register {r}: a number into a boolean")),
        }
        Ok(())
    }
    fn store_bool(&mut self, r: usize, v: V) -> Result<(), String> {
        match (self.vars[r], self.kind(r)) {
            (Some(var), Kind::Bool) => self.fb.def_var(var, v),
            (None, _) => {
                self.drop_reg(r);
                self.raw_bool(r, v);
            }
            _ => return Err(format!("register {r}: a boolean into a number")),
        }
        Ok(())
    }
    fn boxed(&self, r: usize) -> Result<(), String> {
        match self.vars[r] {
            None => Ok(()),
            Some(_) => Err(format!("register {r}: a boxed value into an unboxed register")),
        }
    }

    /// Add one reference to the handle at `base + o` (an rc tag's payload).
    fn rc_inc(&mut self, base: V, o: i32) {
        let rc = self.spec.rc.expect("rc spec");
        let ptr = self.fb.load(PTR_MEM, base, o + PAYLOAD);
        let (mk, ty) = if rc.wide { (MemKind::I64, Type::I64) } else { (MemKind::I32, Type::I32) };
        let n = self.fb.load(mk, ptr, rc.offset);
        let one = self.fb.iconst(ty, 1);
        let mut n1 = self.fb.binary(BinaryOp::Iadd, n, one);
        if rc.sticky {
            let zero = self.fb.iconst(ty, 0);
            let wrapped = self.fb.icmp(IntCC::Eq, n1, zero);
            n1 = self.fb.select(wrapped, n, n1);
        }
        self.fb.store(mk, ptr, n1, rc.offset);
    }

    /// Release the value a boxed register holds before it is overwritten with raw stores:
    /// nothing for a trivial tag, an inline decrement of a shared handle, else a helper.
    fn drop_reg(&mut self, r: usize) {
        let t = self.tag(r);
        let triv = self.in_mask(self.spec.trivial, t);
        let cont = self.fb.create_block();
        let not_triv = self.fb.create_block();
        let call = self.fb.create_block();
        self.fb.brif(triv, cont, &[], not_triv, &[]);
        self.fb.switch_to_block(not_triv);
        if let Some(rc) = self.spec.rc {
            let is_rc = self.in_mask(rc.tags, t);
            let rcb = self.fb.create_block();
            let dec = self.fb.create_block();
            self.fb.brif(is_rc, rcb, &[], call, &[]);
            self.fb.switch_to_block(rcb);
            let s = self.slots();
            let ptr = self.fb.load(PTR_MEM, s, Self::roff(r) + PAYLOAD);
            let (mk, ty) = if rc.wide { (MemKind::I64, Type::I64) } else { (MemKind::I32, Type::I32) };
            let n = self.fb.load(mk, ptr, rc.offset);
            let one = self.fb.iconst(ty, 1);
            let mut last = self.fb.icmp(IntCC::Ule, n, one);
            if rc.sticky {
                let max = self.fb.iconst(ty, -1);
                let stuck = self.fb.icmp(IntCC::Eq, n, max);
                last = self.fb.binary(BinaryOp::Bor, last, stuck);
            }
            self.fb.brif(last, call, &[], dec, &[]);
            self.fb.switch_to_block(dec);
            let n1 = self.fb.binary(BinaryOp::Isub, n, one);
            self.fb.store(mk, ptr, n1, rc.offset);
            self.fb.jump(cont, &[]);
        } else {
            self.fb.jump(call, &[]);
        }
        self.fb.switch_to_block(call);
        self.fb.mark_cold();
        let f = self.helper(helpers::h_drop::<L> as helpers::HDrop<L> as usize, &[PTR, Type::I32], None);
        let rv = self.i32c(r as i64);
        self.fb.call_fn(f, &[self.frame, rv]);
        self.reload();
        self.fb.jump(cont, &[]);
        self.fb.switch_to_block(cont);
    }

    /// Copy the value at `src` into boxed register `dst` (a clone): inline for trivial values
    /// and shared handles, else `fallback` (a helper running the op at `pc`).
    fn move_boxed(&mut self, dst: usize, src: Src, pc: usize, fallback: Fallback) {
        if let Src::Reg(s) = src {
            if s == dst {
                return;
            }
        }
        let t = self.tag_at(src);
        let triv = self.in_mask(self.spec.trivial, t);
        let copy = self.fb.create_block();
        let other = self.fb.create_block();
        let cont = self.fb.create_block();
        let slow = self.fb.create_block();
        self.fb.brif(triv, copy, &[], other, &[]);
        self.fb.switch_to_block(other);
        if self.spec.rc.is_some() {
            let rc = self.spec.rc.unwrap();
            let is_rc = self.in_mask(rc.tags, t);
            let inc = self.fb.create_block();
            self.fb.brif(is_rc, inc, &[], slow, &[]);
            self.fb.switch_to_block(inc);
            let (b, o) = self.src_addr(src);
            self.rc_inc(b, o);
            self.fb.jump(copy, &[]);
        } else {
            self.fb.jump(slow, &[]);
        }
        self.fb.switch_to_block(copy);
        self.drop_reg(dst);
        let (b, o) = self.src_addr(src);
        let w0 = self.fb.load(MemKind::I64, b, o);
        let w1 = self.fb.load(MemKind::I64, b, o + 8);
        let s = self.slots();
        self.fb.store(MemKind::I64, s, w0, Self::roff(dst));
        self.fb.store(MemKind::I64, s, w1, Self::roff(dst) + 8);
        self.fb.jump(cont, &[]);
        self.fb.switch_to_block(slow);
        self.fb.mark_cold();
        let st = match fallback {
            Fallback::Op => self.call_pc(helpers::h_op::<L> as helpers::H1<L> as usize, pc, None),
            Fallback::Move(d, s) => {
                let f = self.helper(helpers::h_move::<L> as helpers::H2<L> as usize, &[PTR, Type::I32, Type::I32], Some(Type::I32));
                let dv = self.i32c(d as i64);
                let sv = self.i32c(s as i64);
                let r = self.fb.call_fn(f, &[self.frame, dv, sv])[0];
                self.reload();
                r
            }
        };
        let _ = st;
        self.fb.jump(cont, &[]);
        self.fb.switch_to_block(cont);
    }

    /// Run the op at `pc` through `h_op` (its operands synced first).
    fn generic(&mut self, pc: usize, insn: &Insn) -> Result<(), String> {
        let op = insn.op().ok_or("extension op")?;
        if !L::jit_helper(op) {
            self.exit(pc, EXIT_RESUME);
            return Ok(());
        }
        if let Some(d) = dest_of(op, insn) {
            self.boxed(d)?;
            if op == Op::Method {
                self.boxed(d + 1)?;
            }
        }
        let n = self.vars.len();
        let used = uses_of::<L>(self.p, insn, n);
        self.sync_set(&used);
        let st = self.call_pc(helpers::h_op::<L> as helpers::H1<L> as usize, pc, None);
        self.status(st, pc);
        Ok(())
    }

    /// Truthiness of register `r` as I32 0 / 1.
    fn truth(&mut self, r: usize, pc: usize) -> V {
        match (self.vars[r], self.kind(r)) {
            (Some(v), Kind::Bool) => return self.fb.use_var(v),
            (Some(v), _) => {
                let x = self.fb.use_var(v);
                if let Some(t) = self.num_truth(x) {
                    return t;
                }
                self.sync(r);
                let st = self.call_pc(helpers::h_truthy::<L> as helpers::H2<L> as usize, pc, Some(r as u32));
                self.throw_if_two(st, pc);
                return st;
            }
            _ => {}
        }
        let spec = self.spec;
        let mut tmask = 0u64;
        let mut fmask = 0u64;
        for (t, rule) in spec.truth.iter().enumerate().take(64) {
            match rule {
                Truth::True => tmask |= 1 << t,
                Truth::False => fmask |= 1 << t,
                _ => {}
            }
        }
        let bool_tag = <L::Value as VmValue>::BOOL_TAG;
        let join = self.fb.create_block();
        let res = self.fb.append_block_param(join, Type::I32);
        let t = self.tag(r);
        if spec.truth_of(bool_tag) == Truth::Bool {
            let is_b = self.is_tag(t, bool_tag);
            let bb = self.fb.create_block();
            let next = self.fb.create_block();
            self.fb.brif(is_b, bb, &[], next, &[]);
            self.fb.switch_to_block(bb);
            let s = self.slots();
            let byte = self.fb.load(MemKind::I32U8, s, Self::roff(r) + BOOL);
            self.fb.jump(join, &[byte]);
            self.fb.switch_to_block(next);
        }
        for (mask, val) in [(tmask, 1), (fmask, 0)] {
            if mask != 0 {
                let hit = self.in_mask(mask, t);
                let next = self.fb.create_block();
                let v = self.i32c(val);
                self.fb.brif(hit, join, &[v], next, &[]);
                self.fb.switch_to_block(next);
            }
        }
        if matches!(spec.truth_of(spec.num_tag), Truth::Nonzero | Truth::NonzeroNotNan) {
            let is_n = self.is_tag(t, spec.num_tag);
            let nb = self.fb.create_block();
            let next = self.fb.create_block();
            self.fb.brif(is_n, nb, &[], next, &[]);
            self.fb.switch_to_block(nb);
            let x = self.payload_f64(r);
            let v = self.num_truth(x).expect("numeric truth");
            self.fb.jump(join, &[v]);
            self.fb.switch_to_block(next);
        }
        let st = self.call_pc(helpers::h_truthy::<L> as helpers::H2<L> as usize, pc, Some(r as u32));
        self.throw_if_two(st, pc);
        self.fb.jump(join, &[st]);
        self.fb.switch_to_block(join);
        res
    }
    fn num_truth(&mut self, x: V) -> Option<V> {
        Some(match self.spec.truth_of(self.spec.num_tag) {
            Truth::True => self.i32c(1),
            Truth::False => self.i32c(0),
            Truth::Nonzero => {
                let z = self.fb.f64const(0.0);
                self.fb.fcmp(FloatCC::Ne, x, z)
            }
            Truth::NonzeroNotNan => {
                let z = self.fb.f64const(0.0);
                let nz = self.fb.fcmp(FloatCC::Ne, x, z);
                let ord = self.fb.fcmp(FloatCC::Eq, x, x);
                self.fb.binary(BinaryOp::Band, nz, ord)
            }
            _ => return None,
        })
    }

    // ---- blocks -------------------------------------------------------------------------

    fn block_at(&mut self, pc: usize) -> Block {
        let k = self.an.index(pc);
        match self.blocks[k] {
            Some(b) => b,
            None => {
                let b = self.fb.create_block();
                self.blocks[k] = Some(b);
                b
            }
        }
    }
    fn goto(&mut self, pc: usize) {
        let b = self.block_at(pc);
        self.fb.jump(b, &[]);
    }
    fn branch(&mut self, cond: V, then_pc: usize, else_pc: usize) {
        let t = self.block_at(then_pc);
        let e = self.block_at(else_pc);
        self.fb.brif(cond, t, &[], e, &[]);
    }

    /// The entry dispatch on `frame.resume` and one entry block per entry: guard the unboxed
    /// registers live there, release whatever non-trivial value the slots of the others hold.
    fn entries(&mut self) -> Vec<Vec<(u8, bool)>> {
        let pcs: Vec<usize> = std::iter::once(0).chain(self.an.headers.iter().copied()).collect();
        let blocks: Vec<Block> = pcs.iter().map(|_| self.fb.create_block()).collect();
        let resume = self.fb.load(MemKind::I64, self.frame, off::RESUME);
        let idx = self.fb.convert(ConvOp::Wrap, Type::I32, resume);
        let targets: Vec<(Block, Vec<V>)> = blocks.iter().map(|&b| (b, Vec::new())).collect();
        self.fb.br_table(idx, &targets, (blocks[0], &[]));
        let mut info = Vec::new();
        for (e, (&pc, &b)) in pcs.iter().zip(&blocks).enumerate() {
            self.fb.switch_to_block(b);
            let live = self.an.live_in[self.an.index(pc)];
            let mut regs = Vec::new();
            let fail = self.fb.create_block();
            for r in 0..self.vars.len() {
                let Some(var) = self.vars[r] else { continue };
                let num = self.kind(r) == Kind::Num;
                if live.contains(r) {
                    regs.push((r as u8, num));
                    let t = self.tag(r);
                    let want = if num { self.spec.num_tag } else { <L::Value as VmValue>::BOOL_TAG };
                    let ok = self.is_tag(t, want);
                    let cont = self.fb.create_block();
                    self.fb.brif(ok, cont, &[], fail, &[]);
                    self.fb.switch_to_block(cont);
                    let v = if num {
                        self.payload_f64(r)
                    } else {
                        let s = self.slots();
                        self.fb.load(MemKind::I32U8, s, Self::roff(r) + BOOL)
                    };
                    self.fb.def_var(var, v);
                } else {
                    self.drop_reg(r);
                    let z = if num { self.fb.f64const(0.0) } else { self.i32c(0) };
                    self.fb.def_var(var, z);
                }
            }
            self.goto(pc);
            self.fb.switch_to_block(fail);
            self.fb.mark_cold();
            let w = self.i64c(exit(pc, EXIT_ENTRY_FAIL) as i64);
            self.fb.ret(&[w]);
            let _ = e;
            info.push(regs);
        }
        info
    }

    fn body(&mut self) -> Result<(), String> {
        for k in 0..self.an.insns.len() {
            if !self.an.reachable[k] {
                continue;
            }
            let (pc, insn) = self.an.insns[k];
            if self.an.leader[k] {
                let b = self.block_at(pc);
                if !self.fb.is_filled() {
                    self.fb.jump(b, &[]);
                }
                self.fb.switch_to_block(b);
            } else if self.fb.is_filled() {
                continue;
            }
            self.op(pc, &insn)?;
            let next = pc + insn.len as usize;
            if !self.fb.is_filled() && next < self.p.code.len() {
                let nk = self.an.at[next];
                if nk != u32::MAX && self.an.leader[nk as usize] && !self.an.reachable[nk as usize] {
                    // Falls into code native flow never reaches otherwise: leave there.
                    self.exit(next, EXIT_RESUME);
                }
            }
        }
        Ok(())
    }

    fn op(&mut self, pc: usize, insn: &Insn) -> Result<(), String> {
        let Some(op) = insn.op() else {
            return self.ext(pc, insn);
        };
        let (a, b, c) = (insn.a(), insn.b(), insn.c());
        let next = pc + insn.len as usize;
        match op {
            Op::Nop | Op::Capture => {}
            Op::Move => match (self.vars[a], self.vars[b]) {
                (Some(_), Some(vb)) => {
                    let v = self.fb.use_var(vb);
                    match self.kind(a) {
                        Kind::Num => self.store_num(a, v)?,
                        _ => self.store_bool(a, v)?,
                    }
                }
                (None, Some(vb)) => {
                    let v = self.fb.use_var(vb);
                    if self.kind(b) == Kind::Num {
                        self.store_num(a, v)?;
                    } else {
                        self.store_bool(a, v)?;
                    }
                }
                (None, None) => self.move_boxed(a, Src::Reg(b), pc, Fallback::Move(a, b)),
                (Some(_), None) => return Err(format!("move of boxed {b} into unboxed {a}")),
            },
            Op::LoadNil => {
                for r in a..=a + b {
                    self.boxed(r)?;
                    self.drop_reg(r);
                    let nil = self.spec.nil_tag;
                    self.store_tag(r, nil);
                }
            }
            Op::LoadBool => {
                let v = self.i32c((b != 0) as i64);
                self.store_bool(a, v)?;
                if c != 0 {
                    self.goto(insn.target(pc).ok_or("LoadBool target")?);
                }
            }
            Op::LoadInt => {
                let x = L::num(&L::from_int(insn.d() as i64)).ok_or("LoadInt makes no number")?;
                let v = self.fb.f64const(x);
                self.store_num(a, v)?;
            }
            Op::LoadK | Op::LoadKX => {
                let k = if op == Op::LoadK { insn.du() } else { insn.aux as usize };
                match L::num(&self.p.consts[k]) {
                    Some(x) => {
                        let v = self.fb.f64const(x);
                        self.store_num(a, v)?;
                    }
                    None => {
                        self.boxed(a)?;
                        self.move_boxed(a, Src::Const(k), pc, Fallback::Op);
                    }
                }
            }
            Op::GetUpval => {
                self.boxed(a)?;
                self.move_boxed(a, Src::Upval(b), pc, Fallback::Op);
            }
            Op::GetUpvalCell | Op::GetCell if self.spec.cell.is_some() && !(op == Op::GetCell && a == b) => {
                self.boxed(a)?;
                let cell = self.spec.cell.unwrap();
                let src = if op == Op::GetCell { Src::Reg(b) } else { Src::Upval(b) };
                let t = self.tag_at(src);
                let is_cell = self.is_tag(t, cell.tag);
                let fast = self.fb.create_block();
                let slow = self.fb.create_block();
                let join = self.fb.create_block();
                self.fb.brif(is_cell, fast, &[], slow, &[]);
                self.fb.switch_to_block(fast);
                let (base, o) = self.src_addr(src);
                let ptr = self.fb.load(PTR_MEM, base, o + PAYLOAD);
                self.move_boxed(a, Src::Mem(ptr, (cell.offset)()), pc, Fallback::Op);
                self.fb.jump(join, &[]);
                self.fb.switch_to_block(slow);
                self.fb.mark_cold();
                self.generic(pc, insn)?;
                if !self.fb.is_filled() {
                    self.fb.jump(join, &[]);
                }
                self.fb.switch_to_block(join);
            }
            Op::GetUpvalCell | Op::SetUpvalCell | Op::NewCell | Op::GetCell | Op::SetCell | Op::NewClosure
            | Op::GetGlobal | Op::SetGlobal | Op::GetIndex | Op::SetIndex | Op::GetField | Op::SetField
            | Op::Method | Op::Len | Op::Concat | Op::PushHandler | Op::PopHandler => {
                self.generic(pc, insn)?;
                if op == Op::NewClosure && !self.fb.is_filled() {
                    let skip = self.p.protos[insn.du()].nupvals as usize;
                    self.goto(next + skip);
                }
            }
            Op::Add | Op::Sub | Op::Mul | Op::Div | Op::IDiv | Op::Mod | Op::Pow | Op::AddK | Op::SubK
            | Op::MulK | Op::DivK | Op::IDivK | Op::ModK | Op::PowK | Op::Neg => {
                let widened = self.widened(pc);
                if !analyze::arith_numeric(self.p, insn, &self.an.kinds, widened) {
                    return self.generic(pc, insn);
                }
                let x = self.num_in(b, pc);
                if op == Op::Neg {
                    let z = self.fb.unary(UnaryOp::Fneg, x);
                    return self.store_num(a, z);
                }
                let y = if analyze::is_k(op) {
                    let k = L::num(&self.p.consts[c]).ok_or("constant operand")?;
                    self.fb.f64const(k)
                } else {
                    self.num_in(c, pc)
                };
                let aop = ArithOp::of(op).ok_or("arith")?;
                let z = if self.spec.is_ieee(aop) {
                    let bop = match aop {
                        ArithOp::Add => BinaryOp::Fadd,
                        ArithOp::Sub => BinaryOp::Fsub,
                        ArithOp::Mul => BinaryOp::Fmul,
                        ArithOp::Div => BinaryOp::Fdiv,
                        _ => return Err(format!("{aop:?} is not an IEEE operation")),
                    };
                    self.fb.binary(bop, x, y)
                } else {
                    let flags = MemFlags::new(AliasClass::FRAME);
                    self.fb.store_with(MemKind::F64, self.frame, x, off::SCRATCH, flags);
                    self.fb.store_with(MemKind::F64, self.frame, y, off::SCRATCH + 8, flags);
                    let f = self.helper(helpers::h_num::<L> as helpers::H1<L> as usize, &[PTR, Type::I32], Some(Type::I32));
                    let opv = self.i32c(arith_index(aop) as i64);
                    let ok = self.fb.call_fn(f, &[self.frame, opv])[0];
                    self.deopt_unless(ok, pc);
                    self.fb.load_with(MemKind::F64, self.frame, off::SCRATCH, flags)
                };
                self.store_num(a, z)?;
            }
            Op::Not => {
                let t = self.truth(b, pc);
                let one = self.i32c(1);
                let n = self.fb.binary(BinaryOp::Bxor, t, one);
                self.store_bool(a, n)?;
            }
            Op::Eq | Op::Ne | Op::Lt | Op::Le | Op::Gt | Op::Ge => {
                let cc = fcc(CmpOp::of(op).ok_or("cmp")?);
                let widened = self.widened(pc);
                if !widened && analyze::cmp_unboxed(insn, &self.an.kinds) {
                    let x = self.num_in(b, pc);
                    let y = self.num_in(c, pc);
                    let z = self.fb.fcmp(cc, x, y);
                    return self.store_bool(a, z);
                }
                if widened || self.kind(b) == Kind::Bool || self.kind(c) == Kind::Bool {
                    return self.generic(pc, insn);
                }
                self.boxed(a)?;
                let (fast, slow) = self.num_pair_split(b, c);
                let join = self.fb.create_block();
                self.fb.switch_to_block(fast);
                let (x, y) = (self.num_unguarded(b), self.num_unguarded(c));
                let z = self.fb.fcmp(cc, x, y);
                self.store_bool(a, z)?;
                self.fb.jump(join, &[]);
                self.fb.switch_to_block(slow);
                self.generic(pc, insn)?;
                if !self.fb.is_filled() {
                    self.fb.jump(join, &[]);
                }
                self.fb.switch_to_block(join);
            }
            Op::Jump | Op::JumpBack | Op::JumpX => self.goto(insn.target(pc).ok_or("jump target")?),
            Op::JumpIf | Op::JumpIfNot => {
                let t = self.truth(a, pc);
                let target = insn.target(pc).ok_or("jump target")?;
                if op == Op::JumpIf {
                    self.branch(t, target, next);
                } else {
                    self.branch(t, next, target);
                }
            }
            Op::JumpIfEq | Op::JumpIfNe | Op::JumpIfLt | Op::JumpIfLe | Op::JumpIfGt | Op::JumpIfGe => {
                let cc = fcc(CmpOp::of(op).ok_or("cmp")?);
                let y = (insn.aux & 0xff) as usize;
                let negate = insn.aux & CMP_NEGATE != 0;
                let target = insn.target(pc).ok_or("jump target")?;
                let t = if self.kind(a) == Kind::Num && self.kind(y) == Kind::Num {
                    let (xv, yv) = (self.num_in(a, pc), self.num_in(y, pc));
                    self.fb.fcmp(cc, xv, yv)
                } else if self.kind(a) != Kind::Bool && self.kind(y) != Kind::Bool {
                    let (fast, slow) = self.num_pair_split(a, y);
                    let join = self.fb.create_block();
                    let res = self.fb.append_block_param(join, Type::I32);
                    self.fb.switch_to_block(fast);
                    let (xv, yv) = (self.num_unguarded(a), self.num_unguarded(y));
                    let z = self.fb.fcmp(cc, xv, yv);
                    self.fb.jump(join, &[z]);
                    self.fb.switch_to_block(slow);
                    let st = self.cmp_helper(pc, a, y);
                    self.fb.jump(join, &[st]);
                    self.fb.switch_to_block(join);
                    res
                } else {
                    self.cmp_helper(pc, a, y)
                };
                if negate {
                    self.branch(t, next, target);
                } else {
                    self.branch(t, target, next);
                }
            }
            Op::Call => {
                let n = self.vars.len();
                let mut s = RegSet::default();
                let hi = if b == 0 { n } else { a + b };
                for r in a..hi.min(n) {
                    s.insert(r);
                }
                self.sync_set(&s);
                if !L::jit_helper(op) {
                    self.exit(pc, EXIT_RESUME);
                    return Ok(());
                }
                let st = self.call_pc(helpers::h_call::<L> as helpers::H1<L> as usize, pc, None);
                self.status(st, pc);
            }
            Op::Return => self.exit(pc, EXIT_RETURN),
            Op::TailCall | Op::Varargs | Op::Yield => self.exit(pc, EXIT_RESUME),
            Op::ForNPrep => {
                let lim = self.num_in(a, pc);
                let step = self.num_in(a + 1, pc);
                let i = self.num_in(a + 2, pc);
                let go = self.in_range(step, i, lim);
                self.branch(go, next, insn.target(pc).ok_or("for target")?);
            }
            Op::ForNLoop => {
                let lim = self.num_in(a, pc);
                let step = self.num_in(a + 1, pc);
                let i = self.num_in(a + 2, pc);
                let n = self.fb.binary(BinaryOp::Fadd, i, step);
                let go = self.in_range(step, n, lim);
                let cont = self.fb.create_block();
                let out = self.block_at(next);
                self.fb.brif(go, cont, &[], out, &[]);
                self.fb.switch_to_block(cont);
                self.store_num(a + 2, n)?;
                self.goto(insn.target(pc).ok_or("for target")?);
            }
            Op::ForGenPrep => {
                for r in a..a + 3 {
                    self.boxed(r)?;
                }
                let n = self.vars.len();
                let used = uses_of::<L>(self.p, insn, n);
                self.sync_set(&used);
                let st = self.call_pc(helpers::h_op::<L> as helpers::H1<L> as usize, pc, None);
                self.status(st, pc);
                self.goto(insn.target(pc).ok_or("for target")?);
            }
            Op::ForGenCall => {
                let n = self.vars.len();
                let mut s = RegSet::default();
                for r in a..n {
                    s.insert(r);
                }
                self.sync_set(&s);
                let st = self.call_pc(helpers::h_forgen::<L> as helpers::H1<L> as usize, pc, None);
                self.status(st, pc);
            }
            Op::ForGenLoop => {
                self.boxed(a + 2)?;
                self.boxed(a + 3)?;
                let t = self.tag(a + 3);
                let nil = self.i32c(self.spec.nil_tag as i64);
                let more = self.fb.icmp(IntCC::Ne, t, nil);
                let mv = self.fb.create_block();
                let out = self.block_at(next);
                self.fb.brif(more, mv, &[], out, &[]);
                self.fb.switch_to_block(mv);
                self.move_boxed(a + 2, Src::Reg(a + 3), pc, Fallback::Move(a + 2, a + 3));
                self.goto(insn.target(pc).ok_or("for target")?);
            }
        }
        Ok(())
    }

    /// `step > 0 ? i <= lim : i >= lim` as I32.
    fn in_range(&mut self, step: V, i: V, lim: V) -> V {
        let z = self.fb.f64const(0.0);
        let up = self.fb.fcmp(FloatCC::Gt, step, z);
        let le = self.fb.fcmp(FloatCC::Le, i, lim);
        let ge = self.fb.fcmp(FloatCC::Ge, i, lim);
        self.fb.select(up, le, ge)
    }

    /// Split on whether registers `x` and `y` (each a number or boxed) both hold numbers:
    /// `(fast, slow)`; the current block ends.
    fn num_pair_split(&mut self, x: usize, y: usize) -> (Block, Block) {
        let mut ok = None;
        for r in [x, y] {
            if self.vars[r].is_none() {
                let t = self.tag(r);
                let is = self.is_tag(t, self.spec.num_tag);
                ok = Some(match ok {
                    None => is,
                    Some(o) => self.fb.binary(BinaryOp::Band, o, is),
                });
            }
        }
        let fast = self.fb.create_block();
        let slow = self.fb.create_block();
        match ok {
            Some(ok) => self.fb.brif(ok, fast, &[], slow, &[]),
            None => self.fb.jump(fast, &[]),
        }
        (fast, slow)
    }

    /// A register known (on this path) to hold a number.
    fn num_unguarded(&mut self, r: usize) -> V {
        match self.vars[r] {
            Some(v) => self.fb.use_var(v),
            None => self.payload_f64(r),
        }
    }

    fn cmp_helper(&mut self, pc: usize, x: usize, y: usize) -> V {
        self.sync(x);
        self.sync(y);
        let st = self.call_pc(helpers::h_cmp::<L> as helpers::H1<L> as usize, pc, None);
        self.throw_if_two(st, pc);
        st
    }

    fn ext(&mut self, pc: usize, insn: &Insn) -> Result<(), String> {
        match L::jit_ext(insn) {
            ExtJit::Deopt => self.exit(pc, EXIT_RESUME),
            ExtJit::Call { writes, branch } => {
                if let Some((first, count)) = writes {
                    for r in first as usize..first as usize + count as usize {
                        if r < self.vars.len() {
                            self.boxed(r)?;
                        }
                    }
                }
                for r in 0..self.vars.len() {
                    self.sync(r);
                }
                let st = self.call_pc(helpers::h_ext::<L> as helpers::H1<L> as usize, pc, None);
                let one = self.i32c(1);
                let thrown = self.fb.icmp(IntCC::Eq, st, one);
                let cont = self.fb.create_block();
                let bad = self.fb.create_block();
                self.fb.brif(thrown, bad, &[], cont, &[]);
                self.fb.switch_to_block(bad);
                self.fb.mark_cold();
                self.exit(pc, EXIT_THROW);
                self.fb.switch_to_block(cont);
                let next = pc + insn.len as usize;
                if let Some(t) = branch {
                    let three = self.i32c(3);
                    let jump = self.fb.icmp(IntCC::Eq, st, three);
                    self.branch(jump, t, next);
                }
            }
        }
        Ok(())
    }
}

/// How [`Tr::move_boxed`] copies a value it does not handle inline.
#[derive(Clone, Copy)]
enum Fallback {
    /// Run the op at the pc (`LoadK`, `GetUpval`).
    Op,
    /// `R(dst) = R(src)`.
    Move(usize, usize),
}

fn fcc(c: CmpOp) -> FloatCC {
    match c {
        CmpOp::Eq => FloatCC::Eq,
        CmpOp::Ne => FloatCC::Ne,
        CmpOp::Lt => FloatCC::Lt,
        CmpOp::Le => FloatCC::Le,
        CmpOp::Gt => FloatCC::Gt,
        CmpOp::Ge => FloatCC::Ge,
    }
}

/// The register an op that `h_op` runs writes (its first, for `Method`).
fn dest_of(op: Op, insn: &Insn) -> Option<usize> {
    match op {
        Op::SetUpvalCell | Op::SetCell | Op::SetGlobal | Op::SetIndex | Op::SetField | Op::PushHandler
        | Op::PopHandler | Op::ForGenPrep => None,
        _ => Some(insn.a()),
    }
}

/// Registers the op reads.
fn uses_of<L: Lang>(p: &Proto<L>, insn: &Insn, n: usize) -> RegSet {
    analyze::uses(p, insn, n)
}
