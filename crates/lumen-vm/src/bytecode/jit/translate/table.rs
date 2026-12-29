//! Inline table access (`Lang::JIT_TABLE`, see [`TableSpec`]): `GetIndex` / `SetIndex` with a
//! key inside the array part and `Len`. Every guard (tag, key, bounds, borrow state, the spec's
//! zero fields) branches to the op's helper, which runs the interpreter's semantics; nothing is
//! written before the last guard passed.

use crate::bytecode::jit::frozen::{Frozen, Text};
use crate::bytecode::jit::profile::Samples;
use crate::bytecode::jit::words::{h_release_taken, own_words, HReleaseTaken};
use lumen_codegen::ir::{ArgWrite, InstData};
use lumen_codegen::{AliasClass, AliasSet, BinaryOp, Block, CallEffects, ConvOp, FloatCC, IntCC, MemFlags, MemKind, Type, Value as V};

use super::{Fallback, Src, Sym, Tr, PAYLOAD, RC_CLASS, VS};
use crate::bytecode::insn::Insn;
use crate::bytecode::jit::analyze::{self, Kind};
use crate::bytecode::jit::{MayWrite, ViewKinds};
use crate::bytecode::jit::{
    emit, off, ArraySpec, FieldNumFn, FieldSpec, GlobalAt, PackFns, SlotAccess, SlotLayout, SlotSpec, TableSpec,
    Width, Zero,
};
use crate::bytecode::op::Op;
use crate::bytecode::Lang;
use crate::exec::native::{HANDLE_AS_I64, PTR, PTR_MEM, U32_AS_PTR};
use crate::heap::BORROW_MUT;
use crate::table::packed_vec::{PACKED_FLAT, PACKED_LEN, PACKED_PLAIN, PACKED_PTR};
use crate::value::{PackLayoutInfo, VmValue};

impl PackLayoutInfo {
    /// Classify a NaN-boxed word using this layout's first reserved tag.
    pub fn emit_is_number(&self, fb: &mut lumen_codegen::FunctionBuilder<'_>, word: V) -> V {
        // Without its sign, a word is below the first tag above the NaN of numbers.
        let unsigned = fb.binary(BinaryOp::Iadd, word, word);
        let tags = fb.iconst(Type::I64, self.numbers_below() as i64);
        fb.icmp(IntCC::Ult, unsigned, tags)
    }

    /// What `word` holds below its tag, which it has. A word made in sight is taken apart again.
    pub fn emit_payload(&self, fb: &mut lumen_codegen::FunctionBuilder<'_>, word: V) -> V {
        if let Some(&InstData::Binary { op: BinaryOp::Bor, args: [payload, tag] }) = fb.func.def_of(word) {
            let made = |bits: u64| bits != 0 && bits & self.payload_mask == 0 && self.by_tag.contains(&bits);
            if fb.func.const_bits(tag).is_some_and(made) {
                return payload;
            }
        }
        let mask = fb.iconst(Type::I64, self.payload_mask as i64);
        fb.binary(BinaryOp::Band, word, mask)
    }

    /// The packed word of an F64. Preserve signed zero and use the layout's
    /// canonical NaN. Integer conversions already produce ordered numbers.
    pub fn emit_number(&self, fb: &mut lumen_codegen::FunctionBuilder<'_>, n: V) -> V {
        let bits = fb.convert(ConvOp::Bitcast, Type::I64, n);
        if fb.func.is_int_to_float(n) {
            return bits;
        }
        let ordered = fb.fcmp(FloatCC::Eq, n, n);
        let nan = fb.iconst(Type::I64, self.canon_nan as i64);
        fb.select(ordered, bits, nan)
    }
}

fn array_spec<L: Lang>() -> Option<(TableSpec, ArraySpec)> {
    let t = L::JIT_TABLE?;
    let a = t.array?;
    (a.words.layout.word_size == 8).then_some((t, a))
}

impl<L: Lang> Tr<'_, '_, L> {
    /// Whether register `r` can hold an array key on the inline path.
    fn key_kind_ok(&self, r: usize) -> bool {
        match self.kind(r) {
            Kind::Num | Kind::Boxed => true,
            Kind::Int => self.spec.int_tag.is_some() || self.spec.num_ints,
            _ => false,
        }
    }

    /// `GetIndex` / `SetIndex` read an unboxed integer key as one.
    pub(super) fn index_takes_int(&self) -> bool {
        array_spec::<L>().is_some()
    }

    pub(super) fn get_index_inlines(&self, insn: &Insn) -> bool {
        array_spec::<L>().is_some() && self.kind(insn.b()) == Kind::Boxed && self.key_kind_ok(insn.c())
    }

    pub(super) fn set_index_inlines(&self, insn: &Insn) -> bool {
        array_spec::<L>().is_some()
            && self.kind(insn.b()) == Kind::Boxed
            && self.key_kind_ok(insn.c())
            && matches!(self.kind(insn.a()), Kind::Num | Kind::Bool | Kind::Boxed)
    }

    pub(super) fn len_inlines(&self, insn: &Insn) -> bool {
        L::JIT_TABLE.is_some_and(|t| t.len.is_some()) && self.kind(insn.b()) == Kind::Boxed
    }

    /// The handle of the table in register `r` (else to `slow`).
    fn table_handle(&mut self, ts: &TableSpec, r: usize, slow: Block) -> V {
        let t = self.tag(r);
        let ok = self.is_tag(t, ts.tag);
        self.guard_or(ok, slow);
        let s = self.slots();
        self.fb.load(PTR_MEM, s, Self::roff(r) + PAYLOAD)
    }

    fn borrow_ok(&mut self, ts: &TableSpec, h: V, write: bool, slow: Block) {
        let Some(at) = ts.borrow else { return };
        let b = self.fb.load(MemKind::I32U16, h, at());
        let ok = if write {
            let z = self.i32c(0);
            self.fb.icmp(IntCC::Eq, b, z)
        } else {
            let m = self.i32c(BORROW_MUT as i64);
            self.fb.icmp(IntCC::Ult, b, m)
        };
        self.guard_or(ok, slow);
    }

    fn zeros_ok(&mut self, h: V, zs: &[Zero], slow: Block) {
        for z in zs {
            let (mk, ty) = match z.width {
                Width::U8 => (MemKind::I32U8, Type::I32),
                Width::U32 => (MemKind::I32, Type::I32),
                Width::U64 => (MemKind::I64, Type::I64),
            };
            let v = self.fb.load(mk, h, (z.offset)());
            let zero = self.fb.iconst(ty, 0);
            let ok = self.fb.icmp(IntCC::Eq, v, zero);
            self.guard_or(ok, slow);
        }
    }

    /// The array element index (I64) key register `r` names: an integer, or a number with an
    /// integral value, minus the array's base key (else to `slow`).
    fn array_index(&mut self, r: usize, base: i64, slow: Block) -> V {
        let b = self.i64c(base);
        match (self.var(r), self.kind(r)) {
            (Some(var), Kind::Int) => {
                let i = self.fb.use_var(var);
                self.fb.binary(BinaryOp::Isub, i, b)
            }
            (Some(var), _) => {
                let n = self.fb.use_var(var);
                self.num_index(n, b, slow)
            }
            (None, _) => {
                let join = self.fb.create_block();
                let res = self.fb.append_block_param(join, Type::I64);
                let t = self.tag(r);
                if let Some(it) = self.spec.int_tag {
                    let is_i = self.is_tag(t, it);
                    let ib = self.fb.create_block();
                    let next = self.fb.create_block();
                    self.fb.brif(is_i, ib, &[], next, &[]);
                    self.fb.switch_to_block(ib);
                    let i = self.payload_i64(r);
                    let k = self.fb.binary(BinaryOp::Isub, i, b);
                    self.fb.jump(join, &[k]);
                    self.fb.switch_to_block(next);
                }
                let is_n = self.is_tag(t, self.spec.num_tag);
                self.guard_or(is_n, slow);
                let n = self.payload_f64(r);
                let k = self.num_index(n, b, slow);
                self.fb.jump(join, &[k]);
                self.fb.switch_to_block(join);
                res
            }
        }
    }

    fn num_index(&mut self, n: V, base: V, slow: Block) -> V {
        let i = self.fb.index_from_f64(n, Type::I64, slow);
        self.fb.binary(BinaryOp::Isub, i, base)
    }

    /// The address of element `idx` of the array part of table `h` (else, out of bounds, to
    /// `slow`).
    fn element(&mut self, a: &ArraySpec, h: V, idx: V, slow: Block) -> V {
        let vec = (a.vec)();
        let len = self.fb.load_with(MemKind::I64U32, h, vec + PACKED_LEN as i32, MemFlags::default().length());
        emit::element_address(&mut self.fb, idx, len, 8, slow, |fb| fb.load(PTR_MEM, h, vec + PACKED_PTR as i32))
    }

    /// Whether word `w` holds a number (its bits above the payload are no tag).
    pub(super) fn word_is_num(&mut self, lay: PackLayoutInfo, w: V) -> V {
        if let Some(is) = self.among(&lay, w, 1 << lay.num_tag) {
            return is;
        }
        let is = lay.emit_is_number(&mut self.fb, w);
        self.tells(is, w, lay.num_tag, false);
        is
    }

    /// The word of the number `v` (NaN canonicalized).
    fn num_word(&mut self, a: &ArraySpec, v: V) -> V {
        self.num_word_of(a.words.layout, v)
    }

    pub(super) fn scratch_addr(&mut self) -> V {
        let o = self.fb.iconst(PTR, off::SCRATCH as i64);
        self.fb.binary(BinaryOp::Iadd, self.frame, o)
    }

    pub(super) fn slot_addr(&mut self, r: usize) -> V {
        let s = self.slots();
        let o = self.fb.iconst(PTR, Self::roff(r) as i64);
        self.fb.binary(BinaryOp::Iadd, s, o)
    }

    /// `GetIndex a, b, c` with the element read inline: a number or the hole converted here,
    /// anything else through the encoding's `unpack`.
    pub(super) fn get_index_inline(&mut self, pc: usize, insn: &Insn) -> Result<(), String> {
        let (ts, arr) = array_spec::<L>().ok_or("no array spec")?;
        let (a, b, c) = (insn.a(), insn.b(), insn.c());
        self.boxed(a)?;
        let slow = self.fb.create_block();
        let join = self.fb.create_block();
        let h = self.table_handle(&ts, b, slow);
        let idx = self.array_index(c, arr.base, slow);
        self.borrow_ok(&ts, h, false, slow);
        let addr = self.element(&arr, h, idx, slow);
        let w = self.fb.load(MemKind::I64, addr, 0);

        let commit = self.commit_block();
        let numb = self.fb.create_block();
        let other = self.fb.create_block();
        let isn = self.word_is_num(arr.words.layout, w);
        self.fb.brif(isn, numb, &[], other, &[]);
        self.fb.switch_to_block(numb);
        self.num_word_to(a, w, join, commit)?;

        self.fb.switch_to_block(other);
        if self.typed.is_some_and(|(t, _)| t == a) {
            self.fb.mark_cold();
        }
        let hole = self.i64c(arr.words.layout.hole as i64);
        let is_hole = self.fb.icmp(IntCC::Eq, w, hole);
        let holeb = self.fb.create_block();
        let unb = self.fb.create_block();
        self.fb.brif(is_hole, holeb, &[], unb, &[]);
        self.fb.switch_to_block(holeb);
        self.zeros_ok(h, ts.miss_ok, slow);
        let (w0, w1) = (self.i64c(self.spec.nil_tag as i64), self.i64c(0));
        self.fb.jump(commit, &[w0, w1]);

        self.fb.switch_to_block(unb);
        self.store_word_with(arr.words, a, w, join, commit);
        self.leave_commit(commit, a, join);

        self.fb.switch_to_block(slow);
        self.fb.mark_cold();
        self.generic(pc, insn)?;
        if !self.fb.is_filled() {
            self.fb.jump(join, &[]);
        }
        self.fb.switch_to_block(join);
        Ok(())
    }

    /// The word of a clone of the boxed value in register `r`: numbers, the empty value,
    /// booleans and counted handles inline, the rest through the encoding's `pack`.
    fn pack_boxed(&mut self, arr: &ArraySpec, r: usize) -> V {
        let lay = arr.words.layout;
        let join = self.fb.create_block();
        let res = self.fb.append_block_param(join, Type::I64);
        let t = self.tag(r);

        let next = self.fb.create_block();
        let nb = self.fb.create_block();
        let is_n = self.is_tag(t, self.spec.num_tag);
        self.fb.brif(is_n, nb, &[], next, &[]);
        self.fb.switch_to_block(nb);
        let x = self.payload_f64(r);
        let w = self.num_word(arr, x);
        self.fb.jump(join, &[w]);
        self.fb.switch_to_block(next);

        let nil = self.spec.nil_tag;
        if let Some(&nw) = lay.by_tag.get(nil as usize) {
            let next = self.fb.create_block();
            let is_nil = self.is_tag(t, nil);
            let w = self.i64c(nw as i64);
            self.fb.brif(is_nil, join, &[w], next, &[]);
            self.fb.switch_to_block(next);
        }
        let bt = <L::Value as VmValue>::BOOL_TAG;
        if let Some(&bw) = lay.by_tag.get(bt as usize) {
            let next = self.fb.create_block();
            let bb = self.fb.create_block();
            let is_b = self.is_tag(t, bt);
            self.fb.brif(is_b, bb, &[], next, &[]);
            self.fb.switch_to_block(bb);
            let s = self.slots();
            let byte = self.fb.load(MemKind::I64U8, s, Self::roff(r) + Self::BOOL);
            let tagw = self.i64c(bw as i64);
            let w = self.fb.binary(BinaryOp::Bor, tagw, byte);
            self.fb.jump(join, &[w]);
            self.fb.switch_to_block(next);
        }
        let handles = self.inline_handles(arr);
        if handles != 0 {
            let next = self.fb.create_block();
            let hb = self.fb.create_block();
            let is_h = self.in_mask(handles, t);
            self.fb.brif(is_h, hb, &[], next, &[]);
            self.fb.switch_to_block(hb);
            let w = self.handle_word(lay, r, t);

            let s = self.slots();
            self.rc_inc(s, Self::roff(r));
            self.fb.jump(join, &[w]);
            self.fb.switch_to_block(next);
        }
        let sa = self.slot_addr(r);
        let f = self.helper(arr.words.pack as usize, &[PTR], Some(Type::I64));
        let w = self.fb.call_fn_with(f, &[sa], CallEffects::writes(AliasSet::of(RC_CLASS)))[0];
        self.fb.jump(join, &[w]);
        self.fb.switch_to_block(join);
        res
    }

    /// Value tags (bit `t`) of counted handles whose word is their `by_tag` word with the
    /// handle's pointer as payload.
    fn inline_handles(&self, arr: &ArraySpec) -> u64 {
        self.inline_handles_of(arr.words.layout)
    }

    pub(super) fn inline_handles_of(&self, lay: PackLayoutInfo) -> u64 {
        let Some(rc) = self.spec.rc else { return 0 };
        let by = lay.by_tag;
        let mut m = 0;
        for (t, &w) in by.iter().enumerate().take(64) {
            let unique = by.iter().filter(|&&x| x == w).count() == 1;
            if rc.tags >> t & 1 != 0 && w != 0 && unique && w != lay.hole {
                m |= 1 << t;
            }
        }
        m
    }

    /// A block taking the two words of a value (tag word, payload word), for [`Tr::leave_commit`].
    pub(super) fn commit_block(&mut self) -> Block {
        let cb = self.fb.create_block();
        self.fb.append_block_param(cb, Type::I64);
        self.fb.append_block_param(cb, Type::I64);
        cb
    }

    /// The code of `cb`, once all branches to it are there: it releases what boxed register `a`
    /// held, stores the value in it and continues at `join`. The one place a write with several
    /// inline arms releases the old value.
    pub(super) fn leave_commit(&mut self, cb: Block, a: usize, join: Block) {
        if !self.fb.is_reached(cb) {
            return;
        }
        let (w0, w1) = (self.fb.block_params(cb)[0], self.fb.block_params(cb)[1]);
        self.fb.switch_to_block(cb);
        self.drop_reg(a);
        let s = self.slots();
        self.fb.store(MemKind::I64, s, w1, Self::roff(a) + PAYLOAD);
        self.fb.store(MemKind::I64, s, w0, Self::roff(a));
        self.fb.jump(join, &[]);
    }

    /// The (tag word, payload word) of a boolean `b` (I64 0 / 1) in a register.
    pub(super) fn bool_words(&mut self, b: V) -> (V, V) {
        let bt = self.i64c(<L::Value as VmValue>::BOOL_TAG as i64);
        let at = Self::BOOL as i64;
        if at < PAYLOAD as i64 {
            let sh = self.i64c(at * 8);
            let hi = self.fb.binary(BinaryOp::Ishl, b, sh);
            let w0 = self.fb.binary(BinaryOp::Bor, bt, hi);
            (w0, self.i64c(0))
        } else {
            let sh = self.i64c((at - PAYLOAD as i64) * 8);
            let w1 = self.fb.binary(BinaryOp::Ishl, b, sh);
            (bt, w1)
        }
    }

    /// Store a clone of the borrowed word `w` (not the hole) in boxed register `a`, releasing
    /// what `a` held: payload-free trivial values, booleans and counted handles inline (the
    /// count taken before `a` is released, which may own the word's container), anything else
    /// through the encoding's `unpack`. Continues at `join`; the inline arms end in `commit`, a
    /// [`Tr::commit_block`].
    pub(super) fn store_word_with(&mut self, words: PackFns, a: usize, w: V, join: Block, commit: Block) {
        let lay = words.layout;
        let hole = self.fb.create_block();
        if let Some((w0, w1, _)) = self.unpack(lay, w, hole) {
            if !self.own_word && self.borrow_def != Some(a) {
                if let Some((counted, handle)) = self.counted_word(lay, w) {
                    self.retain(counted, handle);
                }
            }
            self.fb.jump(commit, &[w0, w1]);
            self.fb.switch_to_block(hole);
        } else {
            self.fb.jump(hole, &[]);
            self.fb.switch_to_block(hole);
            self.store_word_by_tag(lay, a, w, commit);
        }
        self.store_word_rest(words, a, w, join);
    }

    fn store_word_by_tag(&mut self, lay: PackLayoutInfo, a: usize, w: V, commit: Block) {
        let handles = self.inline_handles_of(lay);
        let bt = <L::Value as VmValue>::BOOL_TAG;
        let npm = self.i64c(!lay.payload_mask as i64);
        let hi = self.fb.binary(BinaryOp::Band, w, npm);
        let pm = self.i64c(lay.payload_mask as i64);
        let pay = self.fb.binary(BinaryOp::Band, w, pm);
        // Of what is no number, most are of the tag whose words are above all others, if there is one.
        let top = lay.top().map(|(shift, bits)| bits << shift);
        let mut tags: Vec<(usize, u64)> = lay.by_tag.iter().copied().enumerate().take(64).collect();
        tags.sort_by_key(|&(_, bw)| Some(bw) != top);
        for (t, bw) in tags {
            let unique = lay.by_tag.iter().filter(|&&x| x == bw).count() == 1;
            if t as u8 == lay.num_tag || bw == lay.hole || !unique {
                continue;
            }
            let (triv, handle) = (self.spec.trivial >> t & 1 != 0, handles >> t & 1 != 0);
            if !triv && !handle {
                continue;
            }
            let c = self.i64c(bw as i64);
            let eq = if triv && t as u8 != bt {
                self.fb.icmp(IntCC::Eq, w, c)
            } else {
                self.fb.icmp(IntCC::Eq, hi, c)
            };
            let hit = self.fb.create_block();
            let next = self.fb.create_block();
            self.fb.brif(eq, hit, &[], next, &[]);
            self.fb.switch_to_block(hit);
            if t as u8 == bt {
                let one = self.i64c(1);
                let b = self.fb.binary(BinaryOp::Band, pay, one);
                let (w0, w1) = self.bool_words(b);
                self.fb.jump(commit, &[w0, w1]);
            } else {
                if handle && !self.own_word && self.borrow_def != Some(a) {
                    let ptr = if PTR == Type::I64 { pay } else { self.fb.convert(ConvOp::Wrap, PTR, pay) };
                    self.rc_inc_ptr(ptr);
                }
                let tv = self.i64c(t as i64);
                self.fb.jump(commit, &[tv, pay]);
            }
            self.fb.switch_to_block(next);
        }
    }

    fn store_word_rest(&mut self, words: PackFns, a: usize, w: V, join: Block) {
        self.fb.mark_cold();
        if self.borrow_def == Some(a) {
            // The encoding's `unpack` makes a counted value: run the instruction itself.
            let pc = self.an.insns[self.cur].0;
            self.exit(pc, crate::exec::tier::EXIT_RESUME);
            return;
        }
        let sc = self.scratch_addr();
        let f = self.helper(words.unpack as usize, &[Type::I64, PTR], None);
        let out = ArgWrite { arg: 1, class: AliasClass::FRAME, offset: 0, bytes: VS as u32 };
        self.fb.call_fn_with(f, &[w, sc], CallEffects::writes_at(AliasSet::of(RC_CLASS), out));
        self.drop_reg(a);
        let w0 = self.fb.load(MemKind::I64, self.frame, off::SCRATCH);
        let w1 = self.fb.load(MemKind::I64, self.frame, off::SCRATCH + 8);
        let s = self.slots();
        self.fb.store(MemKind::I64, s, w0, Self::roff(a));
        self.fb.store(MemKind::I64, s, w1, Self::roff(a) + 8);
        self.fb.jump(join, &[]);
    }

    /// `SetIndex a, b, c` with the element written inline (the old word released after).
    pub(super) fn set_index_inline(&mut self, pc: usize, insn: &Insn) -> Result<(), String> {
        let (ts, arr) = array_spec::<L>().ok_or("no array spec")?;
        let (a, b, c) = (insn.a(), insn.b(), insn.c());
        let lay = arr.words.layout;
        let slow = self.fb.create_block();
        let join = self.fb.create_block();
        let h = self.table_handle(&ts, b, slow);
        let idx = self.array_index(c, arr.base, slow);
        self.borrow_ok(&ts, h, true, slow);
        self.zeros_ok(h, ts.write_ok, slow);
        self.zeros_ok(h, ts.fresh_ok, slow);
        let addr = self.element(&arr, h, idx, slow);

        let kind = self.kind(a);
        let w = match (self.var(a), kind) {
            (Some(var), Kind::Num) => {
                let v = self.fb.use_var(var);
                self.num_word(&arr, v)
            }
            (Some(var), Kind::Bool) => {
                let v = self.fb.use_var(var);
                let v = self.fb.convert(ConvOp::Uext, Type::I64, v);
                let bw = lay.by_tag.get(<L::Value as VmValue>::BOOL_TAG as usize).copied().ok_or("bool word")?;
                let tagw = self.i64c(bw as i64);
                self.fb.binary(BinaryOp::Bor, tagw, v)
            }
            (None, _) => self.pack_boxed(&arr, a),
            _ => return Err(format!("register {a}: no inline array store")),
        };
        let old = self.fb.load(MemKind::I64, addr, 0);
        self.fb.store(MemKind::I64, addr, w, 0);
        if kind == Kind::Boxed {
            let vec = (arr.vec)();
            let z = self.i32c(0);
            self.fb.store(MemKind::I32U8, h, z, vec + PACKED_PLAIN as i32);
            self.fb.store(MemKind::I32U8, h, z, vec + PACKED_FLAT as i32);
        }

        let rel = self.fb.create_block();
        let not_num = self.fb.create_block();
        let isn = self.word_is_num(arr.words.layout, old);
        self.fb.brif(isn, join, &[], not_num, &[]);
        self.fb.switch_to_block(not_num);
        let hole = self.i64c(lay.hole as i64);
        let is_hole = self.fb.icmp(IntCC::Eq, old, hole);
        let not_hole = self.fb.create_block();
        self.fb.brif(is_hole, join, &[], not_hole, &[]);
        self.fb.switch_to_block(not_hole);
        if let Some(&bw) = lay.by_tag.get(<L::Value as VmValue>::BOOL_TAG as usize) {
            let m = self.i64c(!(lay.payload_mask as i64));
            let tagbits = self.fb.binary(BinaryOp::Band, old, m);
            let bwv = self.i64c(bw as i64);
            let is_b = self.fb.icmp(IntCC::Eq, tagbits, bwv);
            self.fb.brif(is_b, join, &[], rel, &[]);
        } else {
            self.fb.jump(rel, &[]);
        }
        self.fb.switch_to_block(rel);
        let f = self.helper(arr.words.release as usize, &[Type::I64], None);
        let effects = self.drops();
        self.fb.call_fn_with(f, &[old], effects);
        self.fb.jump(join, &[]);

        self.fb.switch_to_block(slow);
        self.fb.mark_cold();
        self.generic(pc, insn)?;
        if !self.fb.is_filled() {
            self.fb.jump(join, &[]);
        }
        self.fb.switch_to_block(join);
        Ok(())
    }

    /// `Len a, b` of a table through the spec's `len`.
    pub(super) fn len_inline(&mut self, pc: usize, insn: &Insn) -> Result<(), String> {
        let ts = L::JIT_TABLE.ok_or("no table spec")?;
        let ls = ts.len.ok_or("no len spec")?;
        let (a, b) = (insn.a(), insn.b());
        self.boxed(a)?;
        let slow = self.fb.create_block();
        let join = self.fb.create_block();
        let h = self.table_handle(&ts, b, slow);
        self.borrow_ok(&ts, h, false, slow);
        self.zeros_ok(h, ls.ok, slow);
        let f = self.helper(ls.len as usize, &[PTR], Some(Type::I64));
        let n = self.fb.call_fn(f, &[h])[0];
        let z = self.i64c(0);
        let ok = self.fb.icmp(IntCC::Sge, n, z);
        self.guard_or(ok, slow);
        self.drop_reg(a);
        if self.spec.int_tag.is_some() {
            self.raw_int(a, n);
        } else {
            let x = self.fb.convert(ConvOp::FromSint, Type::F64, n);
            self.raw_num(a, x);
        }
        self.fb.jump(join, &[]);

        self.fb.switch_to_block(slow);
        self.fb.mark_cold();
        self.generic(pc, insn)?;
        if !self.fb.is_filled() {
            self.fb.jump(join, &[]);
        }
        self.fb.switch_to_block(join);
        Ok(())
    }

    /// The field spec and the site's cache cell address when `GetField` / `SetField` `insn`
    /// can run inline.
    fn field_site(&self, insn: &Insn) -> Option<(TableSpec, FieldSpec)> {
        if self.kind(insn.b()) != Kind::Boxed {
            return None;
        }
        self.keyed_site(insn)
    }

    /// The description of a table that instruction `insn` reads or writes through its cache, when its
    /// key is a constant with a counted handle.
    fn keyed_site(&self, insn: &Insn) -> Option<(TableSpec, FieldSpec)> {
        let ts = L::JIT_TABLE?;
        let fs = ts.field?;
        let rc = self.spec.rc?;
        if std::mem::size_of::<L::Ic>() != 4 {
            return None;
        }
        let k = &self.p.consts[insn.k()];
        // SAFETY: the layout contract: the tag byte first.
        let tag = unsafe { *(k as *const L::Value as *const u8) };
        if rc.tags >> tag & 1 == 0 {
            return None;
        }
        Some((ts, fs))
    }

    pub(super) fn get_field_inlines(&self, insn: &Insn) -> bool {
        self.field_site(insn).is_some()
    }

    pub(super) fn set_field_inlines(&self, insn: &Insn) -> bool {
        self.field_site(insn).is_some() && matches!(self.kind(insn.a()), Kind::Num | Kind::Bool | Kind::Boxed)
    }

    /// The address of the entry of table `h` the site's cache names, when it holds the
    /// constant key `k` (else to `slow`).
    fn field_entry(&mut self, fs: &FieldSpec, insn: &Insn, h: V, slow: Block) -> V {
        let k = insn.k();
        let icp = self.sym(Sym::Ic(insn.ic() as u32), self.p.site(insn.ic()) as i64);
        let hint = self.fb.load(U32_AS_PTR, icp, 0);
        let one = self.ptrc(1);

        let idx = self.fb.binary(BinaryOp::Isub, hint, one);
        let cnt = self.fb.load(PTR_MEM, h, (fs.count)());
        let entries = (fs.entries)();
        let ent = emit::element_address(&mut self.fb, idx, cnt, fs.entry_size as i64, slow, |fb| fb.load(PTR_MEM, h, entries));
        let kv = &self.p.consts[k];
        // SAFETY: the layout contract: the tag byte first, the handle word at the payload offset.
        let (ktag, kword) = unsafe {
            let p = kv as *const L::Value as *const u8;
            (*p, *(p.add(PAYLOAD as usize) as *const usize) as u64)
        };
        let t = self.fb.load(MemKind::I32U8, ent, fs.key);
        let tok = self.is_tag(t, ktag);
        self.guard_or(tok, slow);
        let w = self.fb.load(HANDLE_AS_I64, ent, fs.key + PAYLOAD);
        let kw = if self.aot {
            self.fb.load(HANDLE_AS_I64, self.consts, k as i32 * VS + PAYLOAD)
        } else {
            self.i64c(kword as i64)
        };

        let wok = self.fb.icmp(IntCC::Eq, w, kw);
        self.guard_or(wok, slow);
        ent
    }

    /// `GetField a, b, k` through the site's cache.
    pub(super) fn get_field_inline(&mut self, pc: usize, insn: &Insn) -> Result<(), String> {
        let (ts, fs) = self.field_site(insn).ok_or("no field spec")?;
        self.boxed(insn.a())?;
        let slow = self.fb.create_block();
        let h = self.table_handle(&ts, insn.b(), slow);
        self.entry_get(pc, insn, (ts, fs), h, slow)
    }

    pub(super) fn table_global_inlines(&self, insn: &Insn) -> bool {
        L::JIT_GLOBAL_TABLE.is_some() && self.outer.is_none() && self.keyed_site(insn).is_some()
    }

    /// `GetGlobal a, k` from the table of the running closure ([`Lang::JIT_GLOBAL_TABLE`]) through the
    /// site's cache.
    pub(super) fn table_global_get(&mut self, pc: usize, insn: &Insn) -> Result<(), String> {
        let specs = self.keyed_site(insn).ok_or("no field spec")?;
        self.boxed(insn.a())?;
        let slow = self.fb.create_block();
        let h = self.global_table(slow)?;
        self.entry_get(pc, insn, specs, h, slow)
    }

    /// The table of the running closure ([`Lang::JIT_GLOBAL_TABLE`]).
    fn global_table(&mut self, slow: Block) -> Result<V, String> {
        let at = L::JIT_GLOBAL_TABLE.ok_or("no global table")?;
        let frame = self.own_frame();
        let closure = self.fb.load(PTR_MEM, frame, self.lay.f_closure);
        let h = self.fb.load(PTR_MEM, closure, at());
        let null = self.ptrc(0);
        let some = self.fb.icmp(IntCC::Ne, h, null);
        self.guard_or(some, slow);
        Ok(h)
    }

    /// Whether `SetGlobal` writes through the site's cache ([`Tr::table_global_set`]).
    pub(super) fn table_global_set_inlines(&self, insn: &Insn) -> bool {
        !self.aot && self.table_global_inlines(insn) && matches!(self.kind(insn.a()), Kind::Num | Kind::Bool | Kind::Boxed)
    }

    /// `SetGlobal a, k` as [`Tr::table_global_get`].
    pub(super) fn table_global_set(&mut self, pc: usize, insn: &Insn) -> Result<(), String> {
        let specs = self.keyed_site(insn).ok_or("no field spec")?;
        let slow = self.fb.create_block();
        let h = self.global_table(slow)?;
        self.entry_set(pc, insn, specs, h, slow)
    }

    /// `R(a)` = the value that table `h` has for the constant key of `insn`; from `slow` the
    /// instruction runs in full.
    fn entry_get(&mut self, pc: usize, insn: &Insn, (ts, fs): (TableSpec, FieldSpec), h: V, slow: Block) -> Result<(), String> {
        let rc = self.spec.rc.ok_or("no rc spec")?;
        let a = insn.a();
        let join = self.fb.create_block();
        self.borrow_ok(&ts, h, false, slow);
        let ent = self.field_entry(&fs, insn, h, slow);
        let vt = self.fb.load(MemKind::I32U8, ent, fs.val);

        let copy = self.fb.create_block();
        let nilb = self.fb.create_block();
        let some = self.fb.create_block();
        let is_nil = self.is_tag(vt, self.spec.nil_tag);
        self.fb.brif(is_nil, nilb, &[], some, &[]);
        // A nil entry copies like any trivial value once the table is known to miss for it.
        self.fb.switch_to_block(nilb);
        self.zeros_ok(h, ts.miss_ok, slow);
        self.fb.jump(copy, &[]);

        self.fb.switch_to_block(some);
        let other = self.fb.create_block();
        let triv = self.in_mask(self.spec.trivial, vt);
        self.fb.brif(triv, copy, &[], other, &[]);
        self.fb.switch_to_block(other);
        let is_rc = self.in_mask(rc.tags, vt);
        self.guard_or(is_rc, slow);
        self.rc_inc(ent, fs.val);
        self.fb.jump(copy, &[]);
        self.fb.switch_to_block(copy);
        let w0 = self.fb.load(MemKind::I64, ent, fs.val);
        let w1 = self.fb.load(MemKind::I64, ent, fs.val + 8);
        self.drop_reg(a);
        let s = self.slots();
        self.fb.store(MemKind::I64, s, w0, Self::roff(a));
        self.fb.store(MemKind::I64, s, w1, Self::roff(a) + 8);
        self.fb.jump(join, &[]);

        self.fb.switch_to_block(slow);
        self.fb.mark_cold();
        self.generic(pc, insn)?;
        if !self.fb.is_filled() {
            self.fb.jump(join, &[]);
        }
        self.fb.switch_to_block(join);
        Ok(())
    }

    /// `SetField a, b, k` through the site's cache (the old value released after the store).
    pub(super) fn set_field_inline(&mut self, pc: usize, insn: &Insn) -> Result<(), String> {
        let specs = self.field_site(insn).ok_or("no field spec")?;
        let slow = self.fb.create_block();
        let h = self.table_handle(&specs.0, insn.b(), slow);
        self.entry_set(pc, insn, specs, h, slow)
    }

    /// `R(a)` stored over the value that table `h` has for the constant key of `insn`; from `slow` the
    /// instruction runs in full.
    fn entry_set(&mut self, pc: usize, insn: &Insn, (ts, fs): (TableSpec, FieldSpec), h: V, slow: Block) -> Result<(), String> {
        let rc = self.spec.rc.ok_or("no rc spec")?;
        let a = insn.a();
        let join = self.fb.create_block();
        self.borrow_ok(&ts, h, true, slow);
        self.zeros_ok(h, ts.write_ok, slow);
        let ent = self.field_entry(&fs, insn, h, slow);
        let o0 = self.fb.load(MemKind::I64, ent, fs.val);
        let o1 = self.fb.load(MemKind::I64, ent, fs.val + 8);
        let m = self.i64c(0xff);
        let ot = self.fb.binary(BinaryOp::Band, o0, m);
        let ot = self.fb.convert(ConvOp::Wrap, Type::I32, ot);
        if !ts.fresh_ok.is_empty() {
            let (fresh, store) = (self.fb.create_block(), self.fb.create_block());
            let empty = self.is_tag(ot, self.spec.nil_tag);
            self.fb.brif(empty, fresh, &[], store, &[]);
            self.fb.switch_to_block(fresh);
            self.zeros_ok(h, ts.fresh_ok, slow);
            self.fb.jump(store, &[]);
            self.fb.switch_to_block(store);
        }
        match (self.var(a), self.kind(a)) {
            (Some(var), Kind::Num) => {
                let v = self.fb.use_var(var);
                self.fb.store(MemKind::F64, ent, v, fs.val + PAYLOAD);
                let t = self.i32c(self.spec.num_tag as i64);
                self.fb.store(MemKind::I32U8, ent, t, fs.val);
            }
            (Some(var), Kind::Bool) => {
                let v = self.fb.use_var(var);
                self.fb.store(MemKind::I32U8, ent, v, fs.val + Self::BOOL);
                let t = self.i32c(<L::Value as VmValue>::BOOL_TAG as i64);
                self.fb.store(MemKind::I32U8, ent, t, fs.val);
            }
            (None, _) => {
                let t = self.tag(a);
                let copy = self.fb.create_block();
                let other = self.fb.create_block();
                let triv = self.in_mask(self.spec.trivial, t);
                self.fb.brif(triv, copy, &[], other, &[]);
                self.fb.switch_to_block(other);
                let is_rc = self.in_mask(rc.tags, t);
                self.guard_or(is_rc, slow);
                let s = self.slots();
                self.rc_inc(s, Self::roff(a));
                self.fb.jump(copy, &[]);
                self.fb.switch_to_block(copy);
                let s = self.slots();
                let w0 = self.fb.load(MemKind::I64, s, Self::roff(a));
                let w1 = self.fb.load(MemKind::I64, s, Self::roff(a) + 8);
                self.fb.store(MemKind::I64, ent, w0, fs.val);
                self.fb.store(MemKind::I64, ent, w1, fs.val + 8);
            }
            _ => return Err(format!("register {a}: no inline field store")),
        }
        for z in fs.write_clear {
            let (mk, ty) = match z.width {
                Width::U8 => (MemKind::I32U8, Type::I32),
                Width::U32 => (MemKind::I32, Type::I32),
                Width::U64 => (MemKind::I64, Type::I64),
            };
            let zero = self.fb.iconst(ty, 0);
            self.fb.store(mk, h, zero, (z.offset)());
        }

        // Release the old value: nothing for a trivial tag, a decrement unless it was the last
        // (or a sticky) reference, else drop it in Rust.
        let not_triv = self.fb.create_block();
        let call = self.fb.create_block();
        let triv = self.in_mask(self.spec.trivial, ot);
        self.fb.brif(triv, join, &[], not_triv, &[]);
        self.fb.switch_to_block(not_triv);
        let rcb = self.fb.create_block();
        let is_rc = self.in_mask(rc.tags, ot);
        self.fb.brif(is_rc, rcb, &[], call, &[]);
        self.fb.switch_to_block(rcb);
        let (mk, ty) = if rc.wide { (MemKind::I64, Type::I64) } else { (MemKind::I32, Type::I32) };
        let optr = self.i64_to_ptr(o1);
        let n = self.fb.load(mk, optr, rc.offset);
        let one = self.fb.iconst(ty, 1);
        let mut last = self.fb.icmp(IntCC::Ule, n, one);
        if rc.sticky {
            let max = self.fb.iconst(ty, -1);
            let stuck = self.fb.icmp(IntCC::Eq, n, max);
            last = self.fb.binary(BinaryOp::Bor, last, stuck);
        }
        let dec = self.fb.create_block();
        self.fb.brif(last, call, &[], dec, &[]);
        self.fb.switch_to_block(dec);
        let n1 = self.fb.binary(BinaryOp::Isub, n, one);
        self.fb.store(mk, optr, n1, rc.offset);
        self.fb.jump(join, &[]);
        self.fb.switch_to_block(call);
        self.drop_words(o0, o1);
        self.fb.jump(join, &[]);

        self.fb.switch_to_block(slow);
        self.fb.mark_cold();
        self.generic(pc, insn)?;
        if !self.fb.is_filled() {
            self.fb.jump(join, &[]);
        }
        self.fb.switch_to_block(join);
        Ok(())
    }

    // ---- reads typed as numbers (see `analyze::num_reader`) --------------------------------

    /// A `GetIndex` / `GetField` whose result web is `Num`: the read runs as usual into its
    /// slot, then a number is taken into the register's variable; anything else exits after
    /// the read (the value stays boxed in the slot) and counts toward widening the read.
    pub(super) fn typed_read(&mut self, pc: usize, insn: &Insn, next: usize) -> Result<(), String> {
        if self.num_field_inlines(insn) {
            return self.num_field_get(pc, insn, next);
        }
        let a = insn.a();
        let done = self.fb.create_block();
        self.typed = Some((a, done));
        let r = match insn.op() {
            Some(Op::GetIndex) if self.get_index_inlines(insn) => self.get_index_inline(pc, insn),
            Some(Op::GetIndex) if self.get_index_elem_inlines(insn) => self.get_index_elem(pc, insn),
            Some(Op::GetField) if self.get_field_inlines(insn) => self.get_field_inline(pc, insn),
            Some(Op::GetField) if self.ic_field_inlines(insn) => self.ic_field_get(pc, insn),
            _ if self.record_inlines(pc, insn) => self.record_access(pc, insn),
            Some(Op::GetField) if self.slot_field_inlines(insn) => self.slot_field_get(pc, insn),
            _ => self.generic(pc, insn),
        };
        self.typed = None;
        r?;
        if !self.fb.is_filled() {
            self.typed_tail(pc, a, next)?;
            self.fb.jump(done, &[]);
        }
        self.fb.switch_to_block(done);
        Ok(())
    }

    /// The number word `w` read for `R(a)`: into its variable when the read is typed (then to
    /// the typed read's end), else stored boxed; continues at `join`.
    pub(super) fn num_word_to(&mut self, a: usize, w: V, join: Block, commit: Block) -> Result<(), String> {
        if let Some((r, done)) = self.typed {
            if r == a {
                let x = self.fb.convert(ConvOp::Bitcast, Type::F64, w);
                self.def_unboxed(a, Kind::Num, x)?;
                self.fb.jump(done, &[]);
                return Ok(());
            }
        }
        let _ = join;
        let t = self.i64c(self.spec.num_tag as i64);
        self.fb.jump(commit, &[t, w]);
        Ok(())
    }

    /// After a typed read wrote `R(a)` boxed: take a number into the variable, else exit after
    /// the read.
    pub(super) fn typed_tail(&mut self, pc: usize, a: usize, next: usize) -> Result<(), String> {
        let t = self.tag(a);
        let isn = self.is_tag(t, self.spec.num_tag);
        let ok = self.fb.create_block();
        let bad = self.fb.create_block();
        self.fb.brif(isn, ok, &[], bad, &[]);
        self.fb.switch_to_block(bad);
        self.fb.mark_cold();
        let mut sig = self.an.sig_after(self.cur, next);
        sig.retain(|&(r, _)| r as usize != a);
        let tail = self.exit_tail(sig);
        let w = self.i64c(crate::exec::tier::exit(next, crate::exec::tier::EXIT_RESUME) as i64);
        self.fb.jump(tail, &[w]);
        let insn = self.p.insn(pc).ok_or("typed read: no instruction")?;
        let reader = analyze::num_reader(self.p, pc, &insn, self.p.max_stack as usize).unwrap_or(pc);
        self.read_guards.push((next as u32, pc as u32, reader as u32));
        self.fb.switch_to_block(ok);
        let x = self.payload_f64(a);
        let var = self.var_of(a, Kind::Num).ok_or("typed read: no Num variable")?;
        self.fb.def_var(var, x);
        Ok(())
    }

    pub(super) fn num_field_inlines(&self, insn: &Insn) -> bool {
        let of_it = |f: crate::bytecode::jit::IcFieldSpec<L::Ic>| {
            f.num.is_some_and(|n| (n.key)(self.p.at().cast(), insn.k())) && (self.aot || (f.kinds)(self.p.ic(insn.ic())) == 0)
        };
        insn.op() == Some(Op::GetField) && self.kind(insn.b()) == Kind::Boxed && L::JIT_FIELD.is_some_and(of_it)
    }

    /// How the field that `insn` at `pc` reads is computed as a number, if it is.
    fn field_number(&self, pc: usize, insn: &Insn) -> Option<FieldNumFn> {
        let seen = (!self.aot).then(|| self.p.jit.receivers(pc + insn.len as usize - 1));
        L::JIT_FIELD?.number(self.p.at().cast(), insn.k(), seen).map(|(get, _)| get)
    }

    /// `GetField` of a key the language computes as a number (`FieldNum`).
    pub(super) fn num_field_get(&mut self, pc: usize, insn: &Insn, next: usize) -> Result<(), String> {
        let number = self.field_number(pc, insn).ok_or("no field number")?;
        let a = insn.a();
        let typed = self.def_kind(a) == Kind::Num;
        if !typed {
            self.boxed(a)?;
        }
        let slow = self.fb.create_block();
        let join = self.fb.create_block();
        let obj = self.slot_addr(insn.b());
        let x = number(&mut self.fb, obj, slow);
        if typed {
            self.def_unboxed(a, Kind::Num, x)?;
        } else {
            self.drop_reg(a);
            self.raw_num(a, x);
        }
        self.fb.jump(join, &[]);
        self.fb.switch_to_block(slow);
        self.fb.mark_cold();
        if typed {
            self.typed = Some((a, join));
            let r = self.generic(pc, insn);
            self.typed = None;
            r?;
            if !self.fb.is_filled() {
                self.typed_tail(pc, a, next)?;
            }
        } else {
            self.generic(pc, insn)?;
        }
        if !self.fb.is_filled() {
            self.fb.jump(join, &[]);
        }
        self.fb.switch_to_block(join);
        Ok(())
    }

    // ---- element access the language emits (`Lang::JIT_ELEM`) ----------------------------

    pub(super) fn get_index_elem_inlines(&self, insn: &Insn) -> bool {
        L::JIT_ELEM.is_some_and(|e| e.words.layout.word_size == 8)
            && array_spec::<L>().is_none()
            && self.kind(insn.b()) == Kind::Boxed
            && self.num_kind_ok(insn.c())
    }

    pub(super) fn set_index_elem_inlines(&self, insn: &Insn) -> bool {
        L::JIT_ELEM.is_some_and(|e| e.set_num.is_some())
            && array_spec::<L>().is_none()
            && self.kind(insn.b()) == Kind::Boxed
            && self.num_kind_ok(insn.c())
            && self.num_kind_ok(insn.a())
    }

    /// Register `r` can be read as an `F64` by [`Self::num_or`].
    fn num_kind_ok(&self, r: usize) -> bool {
        match self.kind(r) {
            Kind::Num | Kind::Boxed => true,
            Kind::Int => self.spec.num_ints,
            _ => false,
        }
    }

    /// The `F64` number in register `r` (unboxed, or boxed with the number tag; else to `slow`).
    pub(super) fn num_or(&mut self, r: usize, slow: Block) -> V {
        match self.var(r) {
            Some(var) if self.kind(r) == Kind::Int => {
                let i = self.int_val(r, var);
                self.fb.convert(ConvOp::FromSint, Type::F64, i)
            }
            Some(var) => self.fb.use_var(var),
            None => {
                let t = self.tag(r);
                let ok = self.is_tag(t, self.spec.num_tag);
                self.guard_or(ok, slow);
                self.payload_f64(r)
            }
        }
    }

    /// `GetIndex a, b, c` through the language's element emitter: a number element converted
    /// here, anything else through the encoding's `unpack`.
    pub(super) fn get_index_elem(&mut self, pc: usize, insn: &Insn) -> Result<(), String> {
        if self.text_index(pc, insn)? {
            return Ok(());
        }
        let es = L::JIT_ELEM.ok_or("no elem spec")?;
        let (a, b, c) = (insn.a(), insn.b(), insn.c());
        self.boxed(a)?;
        let slow = self.fb.create_block();
        let join = self.fb.create_block();
        let idx = self.num_or(c, slow);
        let obj = self.slot_addr(b);
        let w = match self.elem_path(pc, insn) {
            ElemPath::View(kind) => (es.get_view.ok_or("no view read")?)(&mut self.fb, obj, idx, kind, slow),
            ElemPath::Ordinary => (es.get)(&mut self.fb, obj, idx, slow),
            ElemPath::Both => (es.get_fn(self.aot))(&mut self.fb, obj, idx, slow),
        };
        self.finish_word(pc, insn, a, w, es.words, slow, join)
    }

    /// How the access `insn` at `pc` finds an element by a key, where the keys were no numbers.
    pub(super) fn keyed(&self, pc: usize, insn: &Insn) -> Option<crate::bytecode::jit::WordFn> {
        let es = L::JIT_ELEM.filter(|e| e.words.layout.word_size == 8 && !self.aot && self.outer.is_none())?;
        let boxed = |r: usize| self.kind(r) == Kind::Boxed;
        let sets = insn.op() == Some(Op::SetIndex);
        let fit = boxed(insn.b()) && boxed(insn.c()) && (!sets || matches!(self.kind(insn.a()), Kind::Boxed | Kind::Num | Kind::Bool));
        (if sets { es.set_key } else { es.get_key }).filter(|_| fit && self.p.jit.elem_named(pc + insn.len as usize - 1))
    }

    /// The access [`Tr::keyed`] gave a function for.
    pub(super) fn keyed_access(&mut self, pc: usize, insn: &Insn) -> Result<(), String> {
        let (f, es) = self.keyed(pc, insn).zip(L::JIT_ELEM).ok_or("no keyed access")?;
        let (a, b, c) = (insn.a(), insn.b(), insn.c());
        let (slow, join) = (self.fb.create_block(), self.fb.create_block());
        if insn.op() == Some(Op::SetIndex) {
            let given = [b, a, c].map(|r| self.word_borrowed(es.words, r, slow));
            self.word_result(f, es.words, &given, slow);
            self.fb.jump(join, &[]);
            self.fb.switch_to_block(slow);
            self.fb.mark_cold();
            return self.generic_join(pc, insn, join);
        }
        self.boxed(a)?;
        let hole = self.i64c(es.words.layout.hole as i64);
        let given = [self.word_borrowed(es.words, b, slow), self.word_borrowed(es.words, c, slow), hole];
        let w = self.word_result(f, es.words, &given, slow);
        self.finish_word(pc, insn, a, w, es.words, slow, join)
    }

    /// Which element paths the access at `pc` needs, by what the interpreter saw there.
    pub(super) fn elem_path(&self, pc: usize, insn: &Insn) -> ElemPath {
        self.elem_path_in(self.p, pc, insn)
    }

    /// [`Tr::elem_path`] of an access of `q`.
    pub(super) fn elem_path_in(&self, q: &Frozen<L>, pc: usize, insn: &Insn) -> ElemPath {
        seen_elem_path::<L>(&q.jit, pc + insn.len as usize - 1, insn.op() == Some(Op::SetIndex), self.aot)
    }

    /// The end of a read whose fast path produced the borrowed word `w` (encoding `words`) for
    /// `R(a)`: a number stored here, a hole to `slow`, anything else cloned through `unpack`;
    /// `slow` runs the op's helper. Both continue at `join`.
    #[allow(clippy::too_many_arguments)]
    fn finish_word(
        &mut self,
        pc: usize,
        insn: &Insn,
        a: usize,
        w: V,
        words: PackFns,
        slow: Block,
        join: Block,
    ) -> Result<(), String> {
        self.word_to(a, w, words, slow, join)?;
        self.fb.switch_to_block(slow);
        self.fb.mark_cold();
        self.generic(pc, insn)?;
        if !self.fb.is_filled() {
            self.fb.jump(join, &[]);
        }
        self.fb.switch_to_block(join);
        Ok(())
    }

    /// Word `w` (encoding `words`, borrowed) into `R(a)`, then to `join`; a hole to `slow`.
    pub(super) fn word_to(&mut self, a: usize, w: V, words: PackFns, slow: Block, join: Block) -> Result<(), String> {
        let lay = words.layout;
        let commit = self.commit_block();
        let numb = self.fb.create_block();
        let other = self.fb.create_block();
        let isn = self.word_is_num(lay, w);
        self.fb.brif(isn, numb, &[], other, &[]);
        self.fb.switch_to_block(numb);
        self.num_word_to(a, w, join, commit)?;

        self.fb.switch_to_block(other);
        if self.typed.is_some_and(|(t, _)| t == a) {
            self.fb.mark_cold();
        }
        let hole = self.i64c(lay.hole as i64);
        let not_hole = self.fb.icmp(IntCC::Ne, w, hole);
        self.guard_or(not_hole, slow);
        self.store_word_with(words, a, w, join, commit);
        self.leave_commit(commit, a, join);
        Ok(())
    }

    // ---- field reads the language emits from the site's cache (`Lang::JIT_FIELD`) ----------

    pub(super) fn ic_field_inlines(&self, insn: &Insn) -> bool {
        !self.aot && L::JIT_FIELD.is_some_and(|f| f.words.layout.word_size == 8) && self.kind(insn.b()) == Kind::Boxed
    }

    /// `GetField a, b, k` through the language's emitter for the site's cache state; the
    /// helper when the cache holds nothing to inline.
    pub(super) fn ic_field_get(&mut self, pc: usize, insn: &Insn) -> Result<(), String> {
        let fs = L::JIT_FIELD.ok_or("no field spec")?;
        let (a, b) = (insn.a(), insn.b());
        let cells = self.p.ic(insn.ic());
        self.boxed(a)?;
        if self.computed_get(pc, insn)? {
            return Ok(());
        }
        let slow = self.fb.create_block();
        let kind = self.host.zip(L::JIT_KIND_FIELD).and_then(|(host, find)| find(host, self.p.whole(), pc));
        if let Some((tag, steady)) = kind {
            let t = self.tag(b);
            let is = self.is_tag(t, tag);
            self.guard_or(is, slow);
            steady.guard(&mut self.fb, slow);
            let w = self.known_word(steady.what);
            let join = self.fb.create_block();
            return self.finish_word(pc, insn, a, w, fs.words, slow, join);
        }
        let obj = self.slot_addr(b);
        let number = self.field_number(pc, insn);
        let read = self.field_word(cells, number.is_some(), slow, |tr| fs.read(&mut tr.fb, cells, number, obj, slow));
        let Some((w, _)) = read else {
            self.fb.jump(slow, &[]);
            self.fb.switch_to_block(slow);
            return self.generic(pc, insn);
        };
        let join = self.fb.create_block();
        self.finish_word(pc, insn, a, w, fs.words, slow, join)
    }

    pub(super) fn ic_field_set_inlines(&self, insn: &Insn) -> bool {
        !self.aot && L::JIT_FIELD.is_some_and(|f| f.set.is_some() && f.words.layout.word_size == 8)
            && self.kind(insn.b()) == Kind::Boxed
            && matches!(self.kind(insn.a()), Kind::Num | Kind::Bool | Kind::Boxed)
    }

    /// `SetField a, b, k` through the language's store emitters (a number overwriting a field,
    /// then a creation the cache recorded); the helper otherwise.
    pub(super) fn ic_field_set(&mut self, pc: usize, insn: &Insn) -> Result<(), String> {
        let fs = L::JIT_FIELD.ok_or("no field spec")?;
        let set = fs.set.ok_or("no field store")?;
        let (a, b) = (insn.a(), insn.b());
        let cells = self.p.ic(insn.ic());
        let join = self.fb.create_block();
        let obj = self.slot_addr(b);
        let name = &self.p.consts[insn.k()] as *const L::Value as *const u8;
        let take = self.take_field_source(pc, a, b);
        self.cached_store(fs, cells, name, obj, (a, take), join)?;
        let miss = self.fb.create_block();
        self.guard_register(a, &self.field_values(cells).adds, miss);
        let w = self.word_borrowed(fs.words, a, miss);
        if self.host.is_some_and(|host| (set.create)(&mut self.fb, std::ptr::from_ref(host).cast(), cells, obj, w, miss)) {
            self.own_stored(fs.words, a, take);
            self.fb.jump(join, &[]);
        } else {
            self.fb.jump(miss, &[]);
        }
        self.fb.switch_to_block(miss);
        self.fb.mark_cold();
        self.generic(pc, insn)?;
        if !self.fb.is_filled() {
            self.fb.jump(join, &[]);
        }
        self.fb.switch_to_block(join);
        Ok(())
    }

    /// As for a boxed Move, a dead register can supply the destination's reference.
    fn take_field_source(&self, pc: usize, a: usize, b: usize) -> bool {
        !self.aot && a != b && self.kind(a) == Kind::Boxed && !self.known_trivial(a) && self.dies_here(pc, a)
    }

    /// Write `R(a)` over the field of `obj` that `cells` find, then go to `join`. Goes on here when they
    /// find none.
    pub(super) fn cached_store(
        &mut self, fs: crate::bytecode::jit::IcFieldSpec<L::Ic>, cells: *const std::cell::Cell<L::Ic>, name: *const u8, obj: V, src: (usize, bool), join: Block,
    ) -> Result<(), String> {
        let (a, _) = src;
        let tags = self.field_values(cells).writes;
        if let Some(set) = fs.set.filter(|_| matches!(self.kind(a), Kind::Num | Kind::Boxed) && tags.tags >> self.spec.num_tag & 1 != 0) {
            let miss = self.fb.create_block();
            let n = self.num_or(a, miss);
            if tags.whole {
                let whole = self.whole_test(n);
                self.guard_or(whole, miss);
            }
            match (set.plain_ref)(&mut self.fb, cells, obj, miss) {
                Some(at) => {
                    let w = self.num_word_of(fs.words.layout, n);
                    (set.plain_put)(&mut self.fb, at, w);
                    self.fb.jump(join, &[]);
                }
                None => self.fb.jump(miss, &[]),
            }
            self.fb.switch_to_block(miss);
        }
        if let Some(spec) = L::JIT_SLOT_FIELD.filter(|s| s.set.is_some()) {
            let miss = self.fb.create_block();
            self.guard_register(a, &tags, miss);
            match spec.set.and_then(|f| f(&mut self.fb, cells, name, obj, miss)) {
                Some(at) => self.slot_store(spec, at, src, miss, join)?,
                None => self.fb.jump(miss, &[]),
            }
            self.fb.switch_to_block(miss);
        }
        Ok(())
    }

    /// Guard that the values of the words `x` and `y` have the same tag.
    fn guard_alike(&mut self, lay: PackLayoutInfo, x: V, y: V, miss: Block) {
        let numbers = (self.word_is_num(lay, x), self.word_is_num(lay, y));
        let numbers = self.fb.binary(BinaryOp::Band, numbers.0, numbers.1);
        let (differ, head, zero) = (self.fb.binary(BinaryOp::Bxor, x, y), self.i64c(!lay.payload_mask as i64), self.i64c(0));
        let differ = self.fb.binary(BinaryOp::Band, differ, head);
        let same = self.fb.icmp(IntCC::Eq, differ, zero);
        let alike = self.fb.binary(BinaryOp::Bor, numbers, same);
        self.guard_or(alike, miss);
    }

    /// [`Tr::guard_write`] of the value of `R(r)`.
    fn guard_register(&mut self, r: usize, may: &MayWrite, miss: Block) {
        if may.is_any() {
            return;
        }
        let tag = match self.kind(r) {
            Kind::Num => Some(self.spec.num_tag),
            Kind::Bool => Some(<L::Value as VmValue>::BOOL_TAG),
            Kind::Int => Some(self.int_tag()),
            _ => None,
        };
        let number = match self.kind(r) {
            Kind::Num if may.whole => Some(self.num_or(r, miss)),
            Kind::Boxed if may.whole => Some(self.payload_f64(r)),
            _ => None,
        };
        if number.is_none() && tag.is_some_and(|tag| may.tags >> tag & 1 != 0) {
            return;
        }
        let t = match tag {
            Some(tag) => self.i32c(tag.into()),
            None => self.tag(r),
        };
        if may.now.is_empty() {
            if let Some(n) = number {
                let broken = self.broken(t, n);
                let whole = crate::bytecode::jit::emit::not(&mut self.fb, broken);
                self.guard_or(whole, miss);
            }
            let is = self.in_mask(may.tags, t);
            self.guard_or(is, miss);
        } else {
            self.guard_noted(t, number, may, miss);
        }
    }

    /// Give the stored word its reference, only after the last possible miss.
    fn own_stored(&mut self, words: PackFns, r: usize, take: bool) {
        if self.kind(r) != Kind::Boxed {
            return;
        }
        if take {
            self.store_tag(r, self.spec.nil_tag);
            // The numeric and slow paths can still leave the original in the slot.
            self.facts.forget(r);
            return;
        }
        let handles = self.inline_handles_of(words.layout);
        let t = self.tag(r);
        let is_h = self.in_mask(handles, t);
        let inc = self.fb.create_block();
        let cont = self.fb.create_block();
        self.fb.brif(is_h, inc, &[], cont, &[]);
        self.fb.switch_to_block(inc);
        let s = self.slots();
        self.rc_inc(s, Self::roff(r));
        self.fb.jump(cont, &[]);
        self.fb.switch_to_block(cont);
    }
    /// Release the value the overwritten word `old` held and continue at `join`: nothing for a
    /// number, the hole, a boolean or a payload-free tag, an inline decrement of a shared
    /// counted handle, else the encoding's `release`.
    pub(super) fn release_word(&mut self, old: V, words: PackFns, join: Block) {
        let lay = words.layout;
        if self.is_plain(&lay, old) {
            self.fb.jump(join, &[]);
            return;
        }
        if self.word_tag(&lay, old).is_some_and(|t| self.inline_handles_of(lay) >> t & 1 != 0) {
            let ptr = self.handle_of_word(&lay, old);
            self.count_down((old, words), ptr, join);
            return;
        }
        if let Some((counted, ptr)) = self.counted_word(lay, old) {
            let count = self.fb.create_block();
            self.fb.brif(counted, count, &[], join, &[]);
            self.fb.switch_to_block(count);
            self.count_down((old, words), ptr, join);
            return;
        }
        let rel = self.fb.create_block();
        let not_num = self.fb.create_block();
        let isn = self.word_is_num(lay, old);
        self.fb.brif(isn, join, &[], not_num, &[]);
        self.fb.switch_to_block(not_num);
        let pm = self.i64c(lay.payload_mask as i64);
        let ptr = self.fb.binary(BinaryOp::Band, old, pm);
        let hi = self.fb.binary(BinaryOp::Bxor, old, ptr);
        let handles = self.inline_handles_of(lay);
        let bt = <L::Value as VmValue>::BOOL_TAG;
        let mut seen: Vec<u64> = Vec::new();
        let mut handle_dec: Option<Block> = None;
        for pass in 0..2 {
            for t in 0..lay.by_tag.len().min(64) {
                let tagw = lay.by_tag[t];
                let is_handle = handles >> t & 1 != 0;
                let free = t as u8 == bt
                    || tagw == lay.hole
                    || (t as u8 != self.spec.num_tag && self.spec.trivial >> t & 1 != 0 && tagw != 0);
                if (pass == 0) != is_handle || !(is_handle || free) || seen.contains(&tagw) {
                    continue;
                }
                seen.push(tagw);
                let next = self.fb.create_block();
                let tw = self.i64c(tagw as i64);
                let is = self.fb.icmp(IntCC::Eq, hi, tw);
                if !is_handle {
                    self.fb.brif(is, join, &[], next, &[]);
                    self.fb.switch_to_block(next);
                    continue;
                }
                let hd = match handle_dec {
                    Some(b) => b,
                    None => {
                        let b = self.fb.create_block();
                        handle_dec = Some(b);
                        b
                    }
                };
                self.fb.brif(is, hd, &[], next, &[]);
                self.fb.switch_to_block(next);
            }
        }
        self.fb.jump(rel, &[]);
        if let Some(hd) = handle_dec {
            // Every counted handle tag shares the decrement.
            self.fb.switch_to_block(hd);
            self.count_down((old, words), ptr, join);
        }
        self.release_with(words.release as usize, old, rel, join);
    }

    /// Take one owner from the handle `ptr` of the word `old`, release what it holds after the last one, and
    /// go to `join`.
    fn count_down(&mut self, (old, words): (V, PackFns), ptr: V, join: Block) {
        assert_eq!(words.layout, own_words::<L>().layout, "words of another encoding");
        let rc = self.spec.rc.expect("rc spec");
        let (mk, ty) = if rc.wide { (MemKind::I64, Type::I64) } else { (MemKind::I32, Type::I32) };
        let ptr = self.i64_to_ptr(ptr);
        let n = self.fb.load_with(mk, ptr, rc.offset, MemFlags::new(RC_CLASS));
        let one = self.fb.iconst(ty, 1);
        let n1 = self.fb.binary(BinaryOp::Isub, n, one);
        self.fb.store_with(mk, ptr, n1, rc.offset, MemFlags::new(RC_CLASS));
        // With the counts that have the sign, of which the greatest stays as it is.
        let few = self.fb.icmp(IntCC::Sle, n, one);
        let rel = self.fb.create_block();
        self.fb.brif(few, rel, &[], join, &[]);
        self.release_with(h_release_taken::<L> as HReleaseTaken as usize, old, rel, join);
    }

    /// The code of `rel`: have `release` release the value of the word `old`, then go to `join`.
    fn release_with(&mut self, release: usize, old: V, rel: Block, join: Block) {
        self.fb.switch_to_block(rel);
        self.fb.mark_cold();
        let f = self.helper(release, &[Type::I64], None);
        let effects = self.drops();
        self.fb.call_fn_with(f, &[old], effects);
        self.fb.jump(join, &[]);
    }

    /// Whether the word `w` holds a counted handle, and the handle if so ([`Tr::word_holds_handle`]).
    pub(super) fn counted_word(&mut self, lay: PackLayoutInfo, w: V) -> Option<(V, V)> {
        let counted = self.word_holds_handle(lay, w)?;
        Some((counted, self.handle_of_word(&lay, w)))
    }

    /// The word (encoding `words`) of `R(r)` without taking a reference: a number, nil, a
    /// boolean or an inline counted handle; anything else to `miss`.
    pub(super) fn word_borrowed(&mut self, words: PackFns, r: usize, miss: Block) -> V {
        let lay = words.layout;
        let bt = <L::Value as VmValue>::BOOL_TAG;
        match (self.var(r), self.kind(r)) {
            (Some(var), Kind::Num) => {
                let v = self.fb.use_var(var);
                return self.num_word_of(lay, v);
            }
            (Some(var), Kind::Bool) => {
                let Some(&bw) = lay.by_tag.get(bt as usize) else {
                    self.fb.jump(miss, &[]);
                    let dead = self.fb.create_block();
                    self.fb.switch_to_block(dead);
                    return self.i64c(0);
                };
                let v = self.fb.use_var(var);
                let v = self.fb.convert(ConvOp::Uext, Type::I64, v);
                let tagw = self.i64c(bw as i64);
                return self.fb.binary(BinaryOp::Bor, tagw, v);
            }
            _ => {}
        }
        let join = self.fb.create_block();
        let res = self.fb.append_block_param(join, Type::I64);
        let t = self.tag(r);
        let next = self.fb.create_block();
        let nb = self.fb.create_block();
        let is_n = self.is_tag(t, self.spec.num_tag);
        self.fb.brif(is_n, nb, &[], next, &[]);
        self.fb.switch_to_block(nb);
        let x = self.payload_f64(r);
        let w = self.num_word_of(lay, x);
        self.fb.jump(join, &[w]);
        self.fb.switch_to_block(next);
        let nil = self.spec.nil_tag;
        if let Some(&nw) = lay.by_tag.get(nil as usize) {
            let next = self.fb.create_block();
            let is_nil = self.is_tag(t, nil);
            let w = self.i64c(nw as i64);
            self.fb.brif(is_nil, join, &[w], next, &[]);
            self.fb.switch_to_block(next);
        }
        if let Some(&bw) = lay.by_tag.get(bt as usize) {
            let next = self.fb.create_block();
            let bb = self.fb.create_block();
            let is_b = self.is_tag(t, bt);
            self.fb.brif(is_b, bb, &[], next, &[]);
            self.fb.switch_to_block(bb);
            let s = self.slots();
            let byte = self.fb.load(MemKind::I64U8, s, Self::roff(r) + Self::BOOL);
            let tagw = self.i64c(bw as i64);
            let w = self.fb.binary(BinaryOp::Bor, tagw, byte);
            self.fb.jump(join, &[w]);
            self.fb.switch_to_block(next);
        }
        let handles = self.inline_handles_of(lay);
        let is_h = self.in_mask(handles, t);
        let hb = self.fb.create_block();
        self.fb.brif(is_h, hb, &[], miss, &[]);
        self.fb.switch_to_block(hb);
        let w = self.handle_word(lay, r, t);

        self.fb.jump(join, &[w]);
        self.fb.switch_to_block(join);
        res
    }

    /// The word of the counted handle in boxed register `r` with tag `t` (no reference taken):
    /// its `by_tag` word with the handle's pointer as payload.
    fn handle_word(&mut self, lay: PackLayoutInfo, r: usize, t: V) -> V {
        let tp = self.i32_to_ptr(t);
        let three = self.ptrc(3);
        let o = self.fb.binary(BinaryOp::Ishl, tp, three);
        let tbl = self.static_addr(lay.by_tag.as_ptr() as usize);
        let at = self.fb.binary(BinaryOp::Iadd, tbl, o);
        let tagw = self.fb.load(MemKind::I64, at, 0);
        let s = self.slots();
        let p = self.fb.load(HANDLE_AS_I64, s, Self::roff(r) + PAYLOAD);
        self.fb.binary(BinaryOp::Bor, tagw, p)
    }

    pub(super) fn num_word_of(&mut self, lay: PackLayoutInfo, v: V) -> V {
        if let Some(w) = self.word_of_number(&lay, v) {
            return w;
        }
        if self.is_ordered(v) {
            return self.fb.convert(ConvOp::Bitcast, Type::I64, v);
        }
        lay.emit_number(&mut self.fb, v)
    }

    /// `SetIndex a, b, c` of a number through the language's element emitter.
    pub(super) fn set_index_elem(&mut self, pc: usize, insn: &Insn) -> Result<(), String> {
        let es = L::JIT_ELEM.ok_or("no elem spec")?;
        let path = self.elem_path(pc, insn);
        let set = match path {
            ElemPath::Ordinary => es.set_num,
            _ => es.set_num_fn(self.aot),
        }
        .ok_or("no elem store")?;
        let (a, b, c) = (insn.a(), insn.b(), insn.c());
        let slow = self.fb.create_block();
        let join = self.fb.create_block();
        let idx = self.num_or(c, slow);
        let n = self.num_or(a, slow);
        let obj = self.slot_addr(b);
        match (path, es.set_num_view) {
            (ElemPath::View(kind), Some(view)) => view(&mut self.fb, obj, idx, n, kind, slow),
            _ => set(&mut self.fb, obj, idx, n, slow),
        }
        self.fb.jump(join, &[]);

        self.fb.switch_to_block(slow);
        if !self.aot && self.p.jit.elem_grew(pc + insn.len as usize - 1) {
            self.append_elem(insn, join);
        }
        self.fb.mark_cold();
        self.generic(pc, insn)?;
        if !self.fb.is_filled() {
            self.fb.jump(join, &[]);
        }
        self.fb.switch_to_block(join);
        Ok(())
    }
}

impl<L: Lang> Tr<'_, '_, L> {
    // ---- memory the language finds from the site cache (`SlotSpec`) -----------------------

    fn slot_layout_ok(&self, layout: SlotLayout) -> bool {
        match layout {
            SlotLayout::Value => self.spec.rc.is_some(),
            SlotLayout::Word(words) => words.layout.word_size == 8,
        }
    }

    pub(super) fn slot_field_inlines(&self, insn: &Insn) -> bool {
        L::JIT_SLOT_FIELD.is_some_and(|s| {
            let can_read = if self.aot { L::AOT_SLOT_FIELD.is_some() } else { s.get.is_some() };
            can_read && self.slot_layout_ok(s.layout)
        }) && self.kind(insn.b()) == Kind::Boxed
    }

    pub(super) fn slot_field_set_inlines(&self, insn: &Insn) -> bool {
        let Some(s) = L::JIT_SLOT_FIELD.filter(|s| {
            let can_write = if self.aot { L::AOT_SLOT_FIELD.is_some() } else { s.set.is_some() };
            can_write && self.slot_layout_ok(s.layout)
        }) else {
            return false;
        };
        let int = matches!(s.layout, SlotLayout::Value) && self.kind(insn.a()) == Kind::Int;
        self.kind(insn.b()) == Kind::Boxed && (int || matches!(self.kind(insn.a()), Kind::Num | Kind::Bool | Kind::Boxed))
    }

    pub(super) fn slot_global_inlines(&self) -> bool {
        !self.aot && L::JIT_SLOT_GLOBAL.is_some_and(|s| s.get.is_some() && self.slot_layout_ok(s.layout))
    }

    /// `GetField a, b, k` through the language's emitter: the value it finds copied into `R(a)`.
    pub(super) fn slot_field_get(&mut self, pc: usize, insn: &Insn) -> Result<(), String> {
        let spec = L::JIT_SLOT_FIELD.ok_or("no slot field spec")?;
        let obj = self.slot_addr(insn.b());
        self.slot_get(pc, insn, spec, obj)
    }

    /// `GetGlobal a, k` through the language's emitter over the closure's upvalues.
    pub(super) fn slot_global_get(&mut self, pc: usize, insn: &Insn) -> Result<(), String> {
        let spec = L::JIT_SLOT_GLOBAL.ok_or("no slot global spec")?;
        let obj = self.upvals;
        self.slot_get(pc, insn, spec, obj)
    }

    /// `GetGlobal a, k` through [`Lang::JIT_GLOBAL_GET`].
    pub(super) fn global_get(&mut self, pc: usize, insn: &Insn) -> Result<(), String> {
        let emit = L::JIT_GLOBAL_GET.ok_or("no global emitter")?;
        let words = L::JIT_FIELD.ok_or("no field spec")?.words;
        let a = insn.a();
        self.boxed(a)?;
        let slow = self.fb.create_block();
        let (host, own) = (self.host, self.own_words());
        let Some(found) = host.and_then(|host| emit(&mut self.fb, host, &mut self.pins, self.p.whole(), pc, self.lang, Some(own), slow)) else {
            self.fb.jump(slow, &[]);
            self.fb.switch_to_block(slow);
            return self.generic(pc, insn);
        };
        let join = self.fb.create_block();
        match found {
            GlobalAt::Known(what) => {
                let w = self.known_word(what);
                self.word_to(a, w, words, slow, join)?
            }
            GlobalAt::Word(w) => self.word_to(a, w, words, slow, join)?,
            GlobalAt::At(p, o) => {
                self.global_at(p);
                self.move_boxed(a, Src::Mem(p, o), pc, Fallback::Op);
                self.fb.jump(join, &[]);
            }
        }
        self.fb.switch_to_block(slow);
        self.fb.mark_cold();
        self.generic(pc, insn)?;
        if !self.fb.is_filled() {
            self.fb.jump(join, &[]);
        }
        self.fb.switch_to_block(join);
        Ok(())
    }

    /// Look through a few argument setup instructions for a call without
    /// crossing a block boundary or an intervening definition of its callee.
    fn read_callee(&self, reg: usize) -> bool {
        for (k, (_, i)) in self.an.insns.iter().enumerate().skip(self.cur + 1).take(6) {
            if self.an.leader[k] {
                break;
            }
            if matches!(i.op(), Some(Op::Call | Op::TailCall)) {
                return i.a() == reg;
            }
            if self.an.defs[k].contains(reg) {
                break;
            }
        }
        false
    }

    /// JIT emitters specialize on the current cell contents. An AOT
    /// lookup instead receives a symbol linked to the loaded prototype.
    fn resolve_slot(
        &mut self,
        insn: &Insn,
        emit: Option<crate::bytecode::jit::SlotFn<L::Ic>>,
        obj: V,
        write: bool,
        slow: Block,
    ) -> Option<V> {
        if self.aot {
            let live = L::AOT_SLOT_FIELD?;
            // The image linker relocates the symbol. In-process LLVM uses
            // the live address in its import table instead.
            let cells = self.sym(Sym::Ic(insn.ic() as u32), self.p.site(insn.ic()) as i64);
            let access = if write {
                SlotAccess::Write
            } else if self.read_callee(insn.a()) {
                SlotAccess::ReadCallee
            } else {
                SlotAccess::Read
            };
            live(&mut self.fb, cells, obj, access, slow)
        } else {
            let cells = self.p.ic(insn.ic());
            let name = &self.p.consts[insn.k()] as *const L::Value as *const u8;
            emit?(&mut self.fb, cells, name, obj, slow)
        }
    }

    fn slot_get(&mut self, pc: usize, insn: &Insn, spec: SlotSpec<L::Ic>, obj: V) -> Result<(), String> {
        let a = insn.a();
        self.boxed(a)?;
        let slow = self.fb.create_block();
        let Some(at) = self.resolve_slot(insn, spec.get, obj, false, slow) else {
            self.fb.jump(slow, &[]);
            self.fb.switch_to_block(slow);
            return self.generic(pc, insn);
        };
        let join = self.fb.create_block();
        self.slot_load(spec, at, a, slow, join)?;
        self.fb.switch_to_block(slow);
        self.fb.mark_cold();
        self.generic(pc, insn)?;
        if !self.fb.is_filled() {
            self.fb.jump(join, &[]);
        }
        self.fb.switch_to_block(join);
        Ok(())
    }

    /// The value at `at` (in `layout`) copied into boxed `R(a)`, then to `join`; to `slow`
    /// before anything is written when native code does not copy it inline.
    fn slot_load(&mut self, spec: SlotSpec<L::Ic>, at: V, a: usize, slow: Block, join: Block) -> Result<(), String> {
        match spec.layout {
            SlotLayout::Word(words) => {
                let w = self.fb.load_with(MemKind::I64, at, 0, MemFlags::new(spec.class));
                return self.word_to(a, w, words, slow, join);
            }
            SlotLayout::Value => {
                self.spec.rc.ok_or("no rc spec")?;
                self.value_to(a, at, MemFlags::DEFAULT, slow, join);
            }
        }
        Ok(())
    }

    /// `SetField a, b, k` through the language's emitter: `R(a)` stored over the value it finds.
    pub(super) fn slot_field_set(&mut self, pc: usize, insn: &Insn) -> Result<(), String> {
        let spec = L::JIT_SLOT_FIELD.ok_or("no slot field spec")?;
        let (a, b) = (insn.a(), insn.b());
        let slow = self.fb.create_block();
        let obj = self.slot_addr(b);
        let Some(at) = self.resolve_slot(insn, spec.set, obj, true, slow) else {
            self.fb.jump(slow, &[]);
            self.fb.switch_to_block(slow);
            return self.generic(pc, insn);
        };
        let join = self.fb.create_block();
        let take = self.take_field_source(pc, a, b);
        self.slot_store(spec, at, (a, take), slow, join)?;
        self.fb.switch_to_block(slow);
        self.fb.mark_cold();
        self.generic(pc, insn)?;
        if !self.fb.is_filled() {
            self.fb.jump(join, &[]);
        }
        self.fb.switch_to_block(join);
        Ok(())
    }

    /// `R(a)` stored over the value at `at` (in `layout`), then to `join`; to `slow` before
    /// anything is written when native code cannot store it inline. A word's old value is
    /// released after the store (its last reference through the encoding's `release`); a VM
    /// value's must keep a reference (the helper runs otherwise), so nothing runs code.
    pub(super) fn slot_store(&mut self, spec: SlotSpec<L::Ic>, at: V, (a, take): (usize, bool), slow: Block, join: Block) -> Result<(), String> {
        match spec.layout {
            SlotLayout::Word(words) => {
                let w = self.word_borrowed(words, a, slow);
                let class = MemFlags::new(spec.class);
                let old = self.fb.load_with(MemKind::I64, at, 0, class);
                if self.aot && L::JIT_FIELD.is_some_and(|f| f.values.is_some()) {
                    self.guard_alike(words.layout, w, old, slow);
                }
                self.fb.store_with(MemKind::I64, at, w, 0, class);
                self.own_stored(words, a, take);
                self.release_word(old, words, join);
            }
            SlotLayout::Value => {
                self.value_store(a, at, MemFlags::DEFAULT, slow)?;
                self.fb.jump(join, &[]);
            }
        }
        Ok(())
    }
    /// A clone of `R(a)` stored over the VM value at `at` (accessed with flags `fl`), whose
    /// release is a decrement; to `slow`, nothing written, when it would drop the old value or
    /// either value is neither trivial nor a counted handle.
    pub(super) fn value_store(&mut self, a: usize, at: V, fl: MemFlags, slow: Block) -> Result<(), String> {
        let rc = self.spec.rc.ok_or("no rc spec")?;
        let done = self.fb.create_block();
        let o0 = self.fb.load_with(MemKind::I64, at, 0, fl);
        let o1 = self.fb.load_with(MemKind::I64, at, 8, fl);
        let m = self.i64c(0xff);
        let ot = self.fb.binary(BinaryOp::Band, o0, m);
        let ot = self.fb.convert(ConvOp::Wrap, Type::I32, ot);
        let (mk, ty) = if rc.wide { (MemKind::I64, Type::I64) } else { (MemKind::I32, Type::I32) };
        // The old value: trivial, or a handle with a reference left after this one.
        let old_rc = self.fb.create_block();
        let checked = self.fb.create_block();
        let was_rc = self.fb.append_block_param(checked, Type::I32);
        let triv = self.in_mask(self.spec.trivial, ot);
        let zero = self.fb.iconst(Type::I32, 0);
        let one32 = self.fb.iconst(Type::I32, 1);
        self.fb.brif(triv, checked, &[zero], old_rc, &[]);
        self.fb.switch_to_block(old_rc);
        let is_rc = self.in_mask(rc.tags, ot);
        self.guard_or(is_rc, slow);
        let optr = if PTR == Type::I64 { o1 } else { self.fb.convert(ConvOp::Wrap, PTR, o1) };
        let n = self.fb.load_with(mk, optr, rc.offset, MemFlags::new(RC_CLASS));
        let one = self.fb.iconst(ty, 1);
        let more = self.fb.icmp(IntCC::Ugt, n, one);
        self.guard_or(more, slow);
        if rc.sticky {
            let max = self.fb.iconst(ty, -1);
            let stuck = self.fb.icmp(IntCC::Ne, n, max);
            self.guard_or(stuck, slow);
        }
        self.fb.jump(checked, &[one32]);
        self.fb.switch_to_block(checked);

        match (self.var(a), self.kind(a)) {
            (Some(var), Kind::Num) => {
                let v = self.fb.use_var(var);
                self.fb.store_with(MemKind::F64, at, v, PAYLOAD, fl);
                let t = self.i32c(self.spec.num_tag as i64);
                self.fb.store_with(MemKind::I32U8, at, t, 0, fl);
            }
            (Some(var), Kind::Int) => {
                let v = self.fb.use_var(var);
                self.fb.store_with(MemKind::I64, at, v, PAYLOAD, fl);
                let t = self.i32c(self.int_tag() as i64);
                self.fb.store_with(MemKind::I32U8, at, t, 0, fl);
            }
            (Some(var), Kind::Bool) => {
                let v = self.fb.use_var(var);
                self.fb.store_with(MemKind::I32U8, at, v, Self::BOOL, fl);
                let t = self.i32c(<L::Value as VmValue>::BOOL_TAG as i64);
                self.fb.store_with(MemKind::I32U8, at, t, 0, fl);
            }
            (None, _) => {
                let t = self.tag(a);
                let copy = self.fb.create_block();
                let other = self.fb.create_block();
                let triv = self.in_mask(self.spec.trivial, t);
                self.fb.brif(triv, copy, &[], other, &[]);
                self.fb.switch_to_block(other);
                let is_rc = self.in_mask(rc.tags, t);
                let inc = self.fb.create_block();
                // Not counted inline: nothing is written yet, so the helper can still run.
                self.fb.brif(is_rc, inc, &[], slow, &[]);
                self.fb.switch_to_block(inc);
                let s = self.slots();
                self.rc_inc(s, Self::roff(a));
                self.fb.jump(copy, &[]);
                self.fb.switch_to_block(copy);
                let s = self.slots();
                let w0 = self.fb.load(MemKind::I64, s, Self::roff(a));
                let w1 = self.fb.load(MemKind::I64, s, Self::roff(a) + 8);
                self.fb.store_with(MemKind::I64, at, w0, 0, fl);
                self.fb.store_with(MemKind::I64, at, w1, 8, fl);
            }
            _ => return Err(format!("register {a}: no inline field store")),
        }
        let dec = self.fb.create_block();
        self.fb.brif(was_rc, dec, &[], done, &[]);
        self.fb.switch_to_block(dec);
        let n = self.fb.load_with(mk, optr, rc.offset, MemFlags::new(RC_CLASS));
        let one = self.fb.iconst(ty, 1);
        let n1 = self.fb.binary(BinaryOp::Isub, n, one);
        self.fb.store_with(mk, optr, n1, rc.offset, MemFlags::new(RC_CLASS));
        self.fb.jump(done, &[]);
        self.fb.switch_to_block(done);
        Ok(())
    }

}

const _: () = assert!(VS == 16);

/// The path of the element access of `q` whose last word is at `last` by what it saw.
pub(super) fn seen_elem_path<L: Lang>(q: &impl Samples, last: usize, set: bool, aot: bool) -> ElemPath {
    let Some(es) = L::JIT_ELEM else { return ElemPath::Both };
    let (plain, view) = q.elem_seen(last);
    let has_view = if set { es.set_num_view.is_some() } else { es.get_view.is_some() };
    match view {
        Some(kind) if !plain && !aot && has_view => ElemPath::View(kind),
        None if plain => ElemPath::Ordinary,
        _ => ElemPath::Both,
    }
}

/// The element paths an access emits (see `Tr::elem_path`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ElemPath {
    Ordinary,
    /// Views only, of these kinds.
    View(ViewKinds),
    Both,
}

impl ElemPath {
    /// Whether it does for what takes the path `o`.
    pub(super) fn covers(self, o: ElemPath) -> bool {
        match (self, o) {
            (ElemPath::Both, _) => true,
            (ElemPath::View(a), ElemPath::View(b)) => a.covers(b),
            _ => self == o,
        }
    }
}
