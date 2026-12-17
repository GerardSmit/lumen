//! The instruction-by-instruction half of the translator.

use lumen_vm::bytecode::{op::RegType, ArithOp};

use super::*;

/// Retry with long forward branches only after the actual translated body
/// overflows a short offset. IL byte lengths cannot predict inlining or a
/// switch's expansion into a sequence of comparisons.
pub(super) const NEEDS_FAR: &str = "\0needs far branches";
pub(super) const NEEDS_JOIN: &str = "\0backedge widened a stack slot";

pub(super) fn i4_literal(ins: &Instruction) -> Option<i32> {
    use OpCode::*;
    Some(match (ins.opcode, &ins.operand) {
        (LdcI4M1, _) => -1,
        (LdcI40, _) => 0,
        (LdcI41, _) => 1,
        (LdcI42, _) => 2,
        (LdcI43, _) => 3,
        (LdcI44, _) => 4,
        (LdcI45, _) => 5,
        (LdcI46, _) => 6,
        (LdcI47, _) => 7,
        (LdcI48, _) => 8,
        (LdcI4 | LdcI4S, Operand::I8(v)) => *v as i32,
        (LdcI4 | LdcI4S, Operand::I32(v)) => *v,
        _ => return None,
    })
}

// Use the translator's live register facts (including aliases and stack
// entries restored at branch targets). A promoted result alone is insufficient:
// e.g. R4 + R8 must still widen its first operand.
fn specialize(op: AOp, left: Kind, right: Kind) -> Option<Op> {
    let reg = |kind| Some(match kind {
        Kind::I4 => RegType::I32,
        Kind::I8 => RegType::I64,
        Kind::R4 => RegType::F32,
        Kind::R8 => RegType::F64,
        _ => return None,
    });
    let op = match op {
        AOp::Add => ArithOp::Add,
        AOp::Sub => ArithOp::Sub,
        AOp::Mul => ArithOp::Mul,
        AOp::Div => ArithOp::Div,
        AOp::Rem => ArithOp::Mod,
        _ => return None,
    };
    reg(left)?.binary(op, reg(right)?)
}

impl Translator<'_> {
    pub(super) fn run(&mut self) -> Result<()> {
        self.run_bound(&[])
    }

    pub(super) fn run_bound(&mut self, bindings: &[Option<accessor::Binding>]) -> Result<()> {
        let n = self.body.insns.len();
        let (first, end) = self.filter.unwrap_or((0, n));
        if self.filter.is_none() {
            self.prologue()?;
        }
        let mut wide = self.wide_calls();
        for i in first..end {
            if self.skip > 0 {
                self.skip -= 1;
                self.pc_of[i] = self.b.pc();
                self.emitted[i] = true;
                continue;
            }
            if self.filter.is_none() && self.eh.in_filter(i) {
                self.pc_of[i] = self.b.pc();
                self.emitted[i] = true;
                continue;
            }
            let leader = self.leaders[i];
            if self.g.plan.dead[i] {
                self.pc_of[i] = self.b.pc();
                self.emitted[i] = true;
                continue;
            }
            if leader {
                if self.reachable {
                    self.flush()?;
                    self.note_target(i);
                } else {
                    let st = self.label_state.get(&i).cloned().unwrap_or_default();
                    self.stack = st.into_iter().map(|kind| Ent::new(kind, Loc::Slot)).collect();
                    self.reachable = true;
                }
            } else if !self.reachable {
                self.pc_of[i] = self.b.pc();
                self.emitted[i] = true;
                continue;
            }
            self.pc_of[i] = self.b.pc();
            self.emitted[i] = true;
            if leader {
                self.last_def = None;
            }
            let ins = self.body.insns[i].clone();
            self.eh.cur = i;
            self.cur_insn = i;

            self.b.line(ins.first_offset);
            if self.filter.is_none() {
                self.emit_pushes(i)?;
            }
            if leader && !self.joins.is_empty() {
                self.normalize_join(i)?;
            }
            if wide.last().is_some_and(|p| p.start == i) {
                self.emit_wide_call(wide.pop().unwrap())?;
            } else if let Some(&Some(binding)) = bindings.get(i) {
                self.emit_bound(binding)?;
            } else {
                self.insn(i, &ins.instruction).map_err(|e| format!("{e} (IL_{:04x} {})", ins.instruction.offset, ins.instruction.opcode.name()))?;
            }
        }
        if self.retry_join {
            return Err(NEEDS_JOIN.into());
        }
        self.pc_of[end] = self.b.pc();
        self.emitted[end] = true;
        if self.reachable {
            return Err("method falls off the end of its body".into());
        }
        let pending = std::mem::take(&mut self.pending);
        for (l, target) in pending {
            let pc = self.pc_of[target];
            self.patch_branch(l, pc)?;
        }
        if self.filter.is_none() {
            self.emit_stubs()?;
        }
        Ok(())
    }

    pub(super) fn build_filters(&mut self, name: &str) -> Result<Vec<Value>> {
        let mut out = Vec::new();
        for (k, range) in self.eh.filter_ranges().into_iter().enumerate() {
            let md = self.rt.ts.method(self.mid);
            let (asm_id, rid) = (md.asm, md.rid);
            let asm = self.rt.ts.universe.get(asm_id).clone();
            let body = Rc::new(IlBody::decode(&asm, rid)?.ok_or("filter of a method without a body")?);
            let fname = format!("{name}#filter{k}");
            let mut far = false;
            let mut joins = HashMap::new();
            loop {
                let mut t = Translator::new(&mut *self.rt, self.mid, asm_id, body.clone(), &fname, self.g.args.clone(), Some(range), false, self.pin_hint)?;
                t.far_branches = far;
                t.joins = joins;
                let result = t.run();
                joins = std::mem::take(&mut t.joins);
                match result {
                    Err(e) if e == NEEDS_JOIN => continue,
                    Err(e) if !far && e.contains(NEEDS_FAR) => {
                        far = true;
                        continue;
                    }
                    r => r?,
                }
                if t.g.uses_ctx {
                    return Err(format!("filter of a shared instantiation: {NEEDS_EXACT}"));
                }
                t.frame_patches()?;
                let p = t.finish(&fname, Vec::new())?;
                let v = self.rt.new_closure(Closure { proto: Rc::new(p), upvals: Box::new([]) });
                out.push(v);
                break;
            }
        }
        Ok(out)
    }

    fn prologue(&mut self) -> Result<()> {
        self.prologue_storage()?;
        self.init_pins();
        self.normalize_args()?;
        for i in 0..self.locals.len() {
            if self.homes[self.nargs + i] != Home::Reg || self.local_kinds[i] == Kind::Val {
                continue;
            }
            let dst = self.local_reg(i)?;
            let ty = self.locals[i].clone();
            let v = self.rt.ts.default_value(self.asm, &ty);
            match v {
                Value::Null => {
                    self.b.abc(Op::LoadNil, dst, 0, 0);
                }
                v => {
                    let k = self.konst(Const::number(&v), v);
                    self.b.load_k(dst, k);
                }
            }
        }
        Ok(())
    }

    pub(super) fn finish(mut self, name: &str, filters: Vec<Value>) -> Result<lumen_vm::bytecode::Proto<Runtime>> {
        let eh = self.eh_tables(filters);
        let end = self.b.pc();
        for i in 0..self.nargs.min(self.anchor as usize) {
            let r = self.arg_reg(i)?;
            self.b.local(&format!("arg{i}"), r, 0, end, false);
        }
        for i in 0..(self.anchor as usize).saturating_sub(self.nargs) {
            let r = self.local_reg(i)?;
            self.b.local(&format!("local{i}"), r, 0, end, false);
        }
        if self.g.uses_ctx {
            self.b.upvals(1);
        }
        let mid = self.mid;
        let data = CilProto { method: mid, lookups: std::mem::take(&mut self.g.lookup_consts), eh };
        let full = (self.w + 2 + self.max_window).min(255);
        // A method's declared evaluation stack can be much larger than its
        // actual operands. The verifier already sees core op and call windows.
        // Reserve locals, pins and the anchor, and keep the conservative bound
        // for hidden handler, filter and suspension state.
        let p = if self.async_body || self.filter.is_some() || !self.eh.regions.is_empty() {
            self.b.reserve_wide(full);
            self.b.finish(data)
        } else {
            self.b.reserve_wide(self.s);
            let ext_regs = |i: &lumen_vm::bytecode::Insn| {
                // A names the destination or first operand. A rewritten
                // virtual receiver is also an input. Unknown footprints keep
                // the full window, including any implicit scratch registers.
                match i.opcode() {
                    extops::ADOPT => i.a() + 1,
                    _ => match super::facts::reads(i) {
                        Some(ranges) => ranges.iter().fold(i.a() + 1, |n, &(first, count)| n.max(first as usize + count as usize)),
                        None => full,
                    },
                }
            };
            if self.max_window != 0 {
                self.b.compact_window(self.w as u8, ext_regs);
            }
            self.b.finish_with_ext_regs(data, ext_regs)
        };
        p.map_err(|e| format!("{name}: {e}"))
    }

    fn load_arg(&mut self, i: usize) -> Result<()> {
        self.ldarg(i)
    }

    fn load_local(&mut self, i: usize) -> Result<()> {
        self.ldloc(i)
    }

    pub(super) fn store_to(&mut self, dst: u8, i: usize) -> Result<()> {
        let (e, src) = self.pop()?;
        let had_alias = self.spill_aliases_of(dst)?;
        if e.loc == Loc::Slot && !had_alias && !self.leaders[i] {
            if let Some((pc, d, end)) = self.last_def {
                if d == src && end == self.b.pc() {
                    let w = self.b.word_at(pc);
                    self.b.set_word(pc, (w & !0xff00) | (dst as u32) << 8);
                    self.last_def = None;
                    return Ok(());
                }
            }
        }
        self.mov(dst, src);
        Ok(())
    }

    fn branch_target(&self, ins: &Instruction) -> Result<usize> {
        match &ins.operand {
            Operand::BranchTarget(t) => self.body.index_of.get(t).copied().ok_or_else(|| "branch into the middle of an instruction".into()),
            _ => Err("branch without a target".into()),
        }
    }

    fn note_target(&mut self, target: usize) {
        let Some(known) = self.label_state.get(&target) else {
            self.label_state.insert(target, self.kinds());
            return;
        };
        // IL merges int32 and native int, or the two floating stack
        // precisions. The tagged VM needs one physical representation for
        // all incoming values before arithmetic, calls and return checks.
        for (depth, (&a, b)) in known.iter().zip(&self.stack).enumerate() {
            if a == b.kind {
                continue;
            }
            let Some(to @ (Kind::NI | Kind::R8)) = promote(a, b.kind) else { continue };
            let conversions = self.joins.entry(target).or_default();
            if !conversions.iter().any(|&(d, _)| d == depth) {
                conversions.push((depth, to));
                // All forward inputs are known before the leader. A later
                // backedge can only add each widening once. Collect all
                // such edges before retrying the affected method or filter.
                self.retry_join |= self.emitted[target];
            }
        }
    }

    fn normalize_join(&mut self, i: usize) -> Result<()> {
        let Some(conversions) = self.joins.get(&i) else { return Ok(()) };
        for (depth, to) in conversions.clone() {
            let r = self.slot(depth)?;
            let entry = self.stack.get_mut(depth).ok_or("stack depth differs at a branch target")?;
            if promote(entry.kind, to) != Some(to) {
                return Err("incompatible numeric stack types at a branch target".into());
            }
            entry.kind = to;
            let flags = match to {
                Kind::NI => conv::I,
                Kind::R8 => conv::R8,
                _ => unreachable!(),
            };
            // The input tag depends on the selected edge. Leave it out
            // of the instruction's static hints. Both conversions are
            // identities on values that already have the wider tag.
            self.ext2(extops::CONV, r, r, 0, flags);
        }
        self.last_def = None;
        Ok(())
    }

    pub(super) fn jump(&mut self, i: usize, target: usize) -> Result<()> {
        self.note_target(target);
        self.branch_to(target, target <= i)
    }

    pub(super) fn patch_branch(&mut self, l: Label, pc: usize) -> Result<()> {
        self.b.patch(l, pc).map_err(|e| if self.far_branches { e.to_string() } else { NEEDS_FAR.into() })
    }

    pub(super) fn branch_to(&mut self, target: usize, back: bool) -> Result<()> {
        if back && self.label_known(target) && self.b.pc().saturating_sub(self.pc_of[target]) > i16::MAX as usize {
            // JumpX does not poll the VM. Go over it to a short backward
            // edge which performs the normal interrupt, GC and OSR checks
            // before the long transfer to the loop header.
            let over = self.b.jump(Op::Jump, 0);
            let trampoline = self.b.pc();
            let far = self.b.jump_far();
            self.jump_to_index(far, target)?;
            self.b.here(over).map_err(|e| e.to_string())?;
            return self.b.jump_to(Op::JumpBack, 0, None, trampoline).map_err(|e| e.to_string());
        }
        let l = if back {
            self.b.jump(Op::JumpBack, 0)
        } else if self.far_branches {
            self.b.jump_far()
        } else {
            self.b.jump(Op::Jump, 0)
        };
        self.jump_to_index(l, target)
    }

    fn cond_jump_truth(&mut self, target: usize, reg: u8, when_true: bool) -> Result<()> {
        self.note_target(target);
        if self.label_known(target) || self.far_branches {
            let skip = self.b.jump(if when_true { Op::JumpIfNot } else { Op::JumpIf }, reg);
            return self.jump_over(skip, target);
        }
        let l = self.b.jump(if when_true { Op::JumpIf } else { Op::JumpIfNot }, reg);
        self.jump_to_index(l, target)
    }

    fn cmp_jump(&mut self, target: usize, op: Op, a: u8, b: u8) -> Result<()> {
        self.note_target(target);
        if self.label_known(target) || self.far_branches {
            let skip = self.b.cmp_jump(op, a, b, true);
            return self.jump_over(skip, target);
        }
        let l = self.b.cmp_jump(op, a, b, false);
        self.jump_to_index(l, target)
    }

    /// Keep the inverse condition local, even when the real branch needs
    /// a 24-bit offset or a loop poll.
    fn jump_over(&mut self, skip: Label, target: usize) -> Result<()> {
        self.branch_to(target, self.label_known(target))?;
        self.b.here(skip).map_err(|e| e.to_string())
    }

    fn binary_kinds(&mut self) -> Result<(Ent, u8, Ent, u8)> {
        let (eb, rb) = self.pop()?;
        let (ea, ra) = self.pop()?;
        Ok((ea, ra, eb, rb))
    }

    fn arith(&mut self, op: AOp) -> Result<()> {
        if op.is_unary() {
            let (e, r) = self.pop()?;
            let valid = match op {
                AOp::CkFinite => e.kind.is_float(),
                AOp::Neg => e.kind.is_float() || e.kind.is_int(),
                _ => e.kind.is_int(),
            };
            if !valid {
                return Err(format!("{op:?} on {:?}", e.kind));
            }
            let dst = self.push_slot(e.kind)?;
            self.ext2(extops::ARITH, dst, r, 0, extops::with_kinds(op as u32, e.kind.tag(), None));
            return Ok(());
        }
        let (ea, ra, eb, rb) = self.binary_kinds()?;
        let kind = if matches!(op, AOp::Shl | AOp::Shr | AOp::ShrUn) {
            if !ea.kind.is_int() || !matches!(eb.kind, Kind::I4 | Kind::NI) {
                return Err(format!("shift of {:?} by {:?}", ea.kind, eb.kind));
            }
            ea.kind
        } else if (ea.kind == Kind::Ptr && eb.kind.is_int()) || (eb.kind == Kind::Ptr && ea.kind.is_int()) {
            // IL can address a byte inside a stack allocation with a 64-bit
            // byte offset. Masking an address yields a native integer.
            match op {
                AOp::Add | AOp::AddOvfUn => Kind::Ptr,
                AOp::Sub | AOp::SubOvfUn if ea.kind == Kind::Ptr => Kind::Ptr,
                AOp::And | AOp::Or | AOp::Xor | AOp::RemUn | AOp::Sub | AOp::Mul | AOp::Div | AOp::Rem => Kind::NI,
                _ => return Err(format!("{op:?} on {:?} and {:?}", ea.kind, eb.kind)),
            }
        } else {
            let k = promote(ea.kind, eb.kind).ok_or_else(|| format!("{op:?} on {:?} and {:?}", ea.kind, eb.kind))?;
            let int_only = !matches!(op, AOp::Add | AOp::Sub | AOp::Mul | AOp::Div | AOp::Rem | AOp::Neg);
            if int_only && !k.is_int() {
                return Err(format!("{op:?} on {k:?}"));
            }
            k
        };
        let dst = self.push_slot(kind)?;
        match specialize(op, ea.kind, eb.kind) {
            Some(core) => self.abc(core, dst, ra, rb),
            None => self.ext2(extops::ARITH, dst, ra, rb, extops::with_kinds(op as u32, ea.kind.tag(), eb.kind.tag())),
        }
        Ok(())
    }

    pub(super) fn convert(&mut self, mut flags: u32, to: Kind) -> Result<()> {
        let (e, r) = self.pop()?;
        if e.kind == Kind::Ref && (to.is_int() || to == Kind::Ptr) {
            self.pin_owner(e.kind, r);
            flags |= crate::arith::REF_SOURCE;
            if to == Kind::Ptr {
                flags |= crate::arith::REF_AS_PTR;
            }
        } else if !(e.kind.is_int() || e.kind.is_float() || e.kind == Kind::Ptr) {
            return Err(format!("conversion of {:?}", e.kind));
        }
        let dst = self.push_slot(to)?;
        self.ext2(extops::CONV, dst, r, 0, extops::with_kinds(flags, e.kind.tag(), None));
        Ok(())
    }

    fn loads_i4(&self, ins: &Instruction) -> bool {
        use OpCode::*;
        let short = |base: OpCode| (ins.opcode as usize) - (base as usize);
        match ins.opcode {
            LdcI4M1 | LdcI40 | LdcI41 | LdcI42 | LdcI43 | LdcI44 | LdcI45 | LdcI46
            | LdcI47 | LdcI48 | LdcI4S | LdcI4 => true,
            Ldarg0 | Ldarg1 | Ldarg2 | Ldarg3 => self.arg_kinds.get(short(Ldarg0)) == Some(&Kind::I4),
            Ldloc0 | Ldloc1 | Ldloc2 | Ldloc3 => self.local_kinds.get(short(Ldloc0)) == Some(&Kind::I4),
            Ldarg | LdargS => matches!(ins.operand, Operand::Var(n) if self.arg_kinds.get(n as usize) == Some(&Kind::I4)),
            Ldloc | LdlocS => matches!(ins.operand, Operand::Var(n) if self.local_kinds.get(n as usize) == Some(&Kind::I4)),
            _ => false,
        }
    }

    /// Dropping the high bits before a wrapping operation is redundant if
    /// they are discarded again before anything can observe them. Track the
    /// operand through a short, straight-line expression of int32 values.
    /// Never cross a join, effect, division, checked operation or shift.
    fn narrow_discarded(&self, i: usize, op: OpCode) -> bool {
        use OpCode::*;
        let mut depth = self.stack.len();
        if self.rt.debug.attached() || !self.stack.last().is_some_and(|e| e.kind == Kind::I4) {
            return false;
        }
        let mut above = 0;
        for j in i + 1..self.body.insns.len().min(i + 13) {
            if self.leaders[j] || self.g.plan.dead[j] {
                return false;
            }
            let ins = &self.body.insns[j].instruction;
            match ins.opcode {
                ConvI1 | ConvU1 if above == 0 => return true,
                ConvI2 | ConvU2 if above == 0 && matches!(op, ConvI2 | ConvU2) => return true,
                ConvI1 | ConvU1 | ConvI2 | ConvU2 | ConvI4 | ConvU4 | Neg | Not => {}
                Add | Sub | Mul | And | Or | Xor => {
                    if above != 0 {
                        above -= 1;
                    } else if depth > 1 && self.stack[depth - 2].kind == Kind::I4 {
                        depth -= 1;
                    } else {
                        return false;
                    }
                }
                _ if self.loads_i4(ins) => above += 1,
                _ => return false,
            }
        }
        false
    }

    fn compare_value(&mut self, cond: Cond) -> Result<()> {
        let (ea, ra, eb, rb) = self.binary_kinds()?;
        let dst = self.push_slot(Kind::I4)?;
        self.ext2(extops::CMP, dst, ra, rb, extops::with_kinds(cond as u32, ea.kind.tag(), eb.kind.tag()));
        Ok(())
    }

    fn branch_cmp(&mut self, i: usize, ins: &Instruction, op: Op) -> Result<()> {
        let target = self.branch_target(ins)?;
        let (_ea, ra, _eb, rb) = self.binary_kinds()?;
        self.flush()?;
        self.cmp_jump(target, op, ra, rb)?;
        let _ = i;
        Ok(())
    }

    fn branch_cmp_un(&mut self, ins: &Instruction, cond: Cond) -> Result<()> {
        let target = self.branch_target(ins)?;
        let (ea, ra, eb, rb) = self.binary_kinds()?;
        self.flush()?;
        let scratch = self.slot(self.stack.len())?;
        self.ext2(extops::CMP, scratch, ra, rb, extops::with_kinds(cond as u32, ea.kind.tag(), eb.kind.tag()));
        self.cond_jump_truth(target, scratch, true)
    }

    /// The call window of a call of `func` with the top `n` stack entries as arguments.
    pub(super) fn emit_call(&mut self, n: usize, func: (Const, Value), ret: Option<Kind>, dynamic: Option<u32>) -> Result<()> {
        let mut args = Vec::with_capacity(n);
        for _ in 0..n {
            args.push(self.pop()?.1);
        }
        args.reverse();
        self.max_window = self.max_window.max(n + 1);
        let w = self.reg(self.w)?;
        match dynamic {
            Some(idx) => self.emit_lookup(w, idx),
            None => self.load_const(w, func.0, func.1),
        }
        for (j, r) in args.iter().enumerate() {
            let dst = self.reg(self.w + 1 + j)?;
            self.b.abc(Op::Move, dst, *r, 0);
        }
        self.b.abc(Op::Call, w, (n + 1) as u8, ret.is_some() as u8 + 1);
        self.last_def = None;
        if let Some(k) = ret {
            let dst = self.push_slot(k)?;
            self.mov(dst, w);
        }
        Ok(())
    }

    /// The static field a token names: its id (or the lookup index of one that depends on a
    /// shared generic parameter), whether that is a lookup, and its kind.
    fn static_field(&mut self, token: cildec::Token, write: bool) -> Result<(u32, bool, Kind)> {
        if !matches!(token.table(), Some(TableId::Field | TableId::MemberRef)) {
            return Err("fields of other assemblies are not supported yet (P1-1)".into());
        }
        let f = self.rt.ts.resolve_field_token(self.asm, token, &self.g.args)?;
        let dynamic = self.dynamic_field(f, token);
        let fd = self.rt.ts.field(f);
        if !fd.is_static() {
            return Err("instance fields are not supported yet (P1-1)".into());
        }
        let (asm, ty) = (fd.asm, fd.ty.clone());
        let kind = kind_of(self.rt, asm, &ty)?;
        if write {
            // Statics store tagged values just like register locals.
            let narrow = if kind == Kind::I4 { self.narrow_int(asm, &ty) } else { None };
            self.normalize_slot(kind, narrow)?;
        }
        Ok(match dynamic {
            Some(idx) => (self.lookup_const(idx), true, kind),
            None => (f.0, false, kind),
        })
    }

    pub(super) fn insn(&mut self, i: usize, ins: &Instruction) -> Result<()> {
        use OpCode::*;
        let var = |o: &Operand| -> Result<usize> {
            match o {
                Operand::Var(v) => Ok(*v as usize),
                _ => Err("missing variable operand".to_string()),
            }
        };
        if self.apply_fold(i, ins)?
            || (!self.private_values.is_empty() && self.emit_private_value(i)?)
            || (!self.local_arrays.is_empty() && self.emit_local_array(i)?)
        {
            return Ok(());
        }
        match ins.opcode {
            Nop | Break => {}
            Ldarg0 => self.load_arg(0)?,
            Ldarg1 => self.load_arg(1)?,
            Ldarg2 => self.load_arg(2)?,
            Ldarg3 => self.load_arg(3)?,
            LdargS | Ldarg => self.load_arg(var(&ins.operand)?)?,
            Ldloc0 => self.load_local(0)?,
            Ldloc1 => self.load_local(1)?,
            Ldloc2 => self.load_local(2)?,
            Ldloc3 => self.load_local(3)?,
            LdlocS | Ldloc => self.load_local(var(&ins.operand)?)?,
            Stloc0 => self.stloc(0, i)?,
            Stloc1 => self.stloc(1, i)?,
            Stloc2 => self.stloc(2, i)?,
            Stloc3 => self.stloc(3, i)?,
            StlocS | Stloc => self.stloc(var(&ins.operand)?, i)?,
            StargS | Starg => self.starg(var(&ins.operand)?, i)?,
            Ldnull => {
                let r = self.push_slot(Kind::Ref)?;
                let s = self.def_start();
                self.b.abc(Op::LoadNil, r, 0, 0);
                self.def_end(s, r);
            }
            LdcI4M1 | LdcI40 | LdcI41 | LdcI42 | LdcI43 | LdcI44 | LdcI45 | LdcI46 | LdcI47 | LdcI48 | LdcI4S | LdcI4 => {
                let x = i4_literal(ins).ok_or("bad ldc.i4 operand")?;
                let r = self.push_slot(Kind::I4)?;
                self.load_number(r, Value::i4(x));
            }
            LdcI8 => {
                let Operand::I64(x) = ins.operand else { return Err("bad ldc.i8 operand".into()) };
                let r = self.push_slot(Kind::I8)?;
                self.load_number(r, Value::I8(x));
            }
            LdcR4 => {
                let Operand::R32(x) = ins.operand else { return Err("bad ldc.r4 operand".into()) };
                let r = self.push_slot(Kind::R4)?;
                self.load_number(r, Value::r4(x));
            }
            LdcR8 => {
                let Operand::R64(x) = ins.operand else { return Err("bad ldc.r8 operand".into()) };
                let r = self.push_slot(Kind::R8)?;
                self.load_number(r, Value::R8(x));
            }
            Ldstr => {
                let Operand::String(t) = ins.operand else { return Err("bad ldstr operand".into()) };
                let literal = crate::objects::Literal { asm: self.asm, token: t };
                let id = self.rt.bind_literal(literal)?;
                let r = self.push_slot(Kind::Ref)?;
                self.ext2(extops::LDSTR, r, 0, 0, id);
            }
            Dup => {
                let depth = self.stack.len().checked_sub(1).ok_or("dup on an empty stack")?;
                self.box_now(depth)?;
                let top = self.stack[depth];
                match top.loc {
                    Loc::Reg(r) => self.push_alias(top.kind, r),
                    Loc::Slot => {
                        let src = self.slot(depth)?;
                        let dst = self.push_slot(top.kind)?;
                        self.mov(dst, src);
                    }
                }
            }
            Pop => {
                let discarded = self.pop()?;
                self.release_popped(discarded);
            }
            Call | Callvirt if self.body.insns[i].prefixes.constrained.is_some() => {
                let Operand::Method(t) = ins.operand else { return Err("bad call operand".into()) };
                let c = self.body.insns[i].prefixes.constrained.unwrap_or(t);
                self.constrained_call(t, c)?
            }
            Jmp => {
                let Operand::Method(t) = ins.operand else { return Err("bad jmp operand".into()) };
                self.jmp_method(t)?;
            }
            Call => {
                let Operand::Method(t) = ins.operand else { return Err("bad call operand".into()) };
                if !self.devirt_default_equals(i, t)? && !self.p15_call(i, t)? {
                    self.call_site(t, super::objects::CallMode::Call)?
                }
            }
            Ret => {
                if self.returns {
                    self.normalize_return()?;
                    let (e, r) = self.pop()?;
                    let addr = |k: Option<Kind>| matches!(k, Some(Kind::Ptr | Kind::NI));
                    if Some(e.kind) != self.ret_kind && !(addr(Some(e.kind)) && addr(self.ret_kind)) {
                        return Err(format!("return of {:?} from a method returning {:?}", e.kind, self.ret_kind));
                    }
                    let r = if e.kind == Kind::Val { self.return_struct(r)? } else { r };
                    self.pin_xfer();
                    self.frame_end();
                    self.b.abc(Op::Return, r, 2, 0);
                } else {
                    self.pin_xfer();
                    self.frame_end();
                    self.b.abc(Op::Return, 0, 1, 0);
                }
                self.stack.clear();
                self.reachable = false;
            }
            Br | BrS => {
                self.flush()?;
                let t = self.branch_target(ins)?;
                self.jump(i, t)?;
                self.reachable = false;
            }
            Brtrue | BrtrueS | Brfalse | BrfalseS => {
                let t = self.branch_target(ins)?;
                let (_e, r) = self.pop()?;
                self.flush()?;
                self.cond_jump_truth(t, r, matches!(ins.opcode, Brtrue | BrtrueS))?
            }
            Beq | BeqS => self.branch_cmp(i, ins, Op::JumpIfEq)?,
            Bge | BgeS => self.branch_cmp(i, ins, Op::JumpIfGe)?,
            Bgt | BgtS => self.branch_cmp(i, ins, Op::JumpIfGt)?,
            Ble | BleS => self.branch_cmp(i, ins, Op::JumpIfLe)?,
            Blt | BltS => self.branch_cmp(i, ins, Op::JumpIfLt)?,
            BneUn | BneUnS => self.branch_cmp(i, ins, Op::JumpIfNe)?,
            BgeUn | BgeUnS => self.branch_cmp_un(ins, Cond::GeUn)?,
            BgtUn | BgtUnS => self.branch_cmp_un(ins, Cond::GtUn)?,
            BleUn | BleUnS => self.branch_cmp_un(ins, Cond::LeUn)?,
            BltUn | BltUnS => self.branch_cmp_un(ins, Cond::LtUn)?,
            Switch => {
                let Operand::Switch(targets) = &ins.operand else { return Err("bad switch operand".into()) };
                let (_e, r) = self.pop()?;
                self.flush()?;
                let scratch = self.slot(self.stack.len() + 1)?;
                for (k, t) in targets.iter().enumerate() {
                    let ti = *self.body.index_of.get(t).ok_or("switch target in the middle of an instruction")?;
                    self.load_number(scratch, Value::i4(k as i32));
                    self.cmp_jump(ti, Op::JumpIfEq, r, scratch)?;
                }
                self.last_def = None;
            }
            Ceq => self.compare_value(Cond::Eq)?,
            Clt => self.compare_value(Cond::Lt)?,
            Cgt => self.compare_value(Cond::Gt)?,
            CltUn => self.compare_value(Cond::LtUn)?,
            CgtUn => self.compare_value(Cond::GtUn)?,
            Add => self.arith(AOp::Add)?,
            Sub => self.arith(AOp::Sub)?,
            Mul => self.arith(AOp::Mul)?,
            Div => self.arith(AOp::Div)?,
            DivUn => self.arith(AOp::DivUn)?,
            Rem => self.arith(AOp::Rem)?,
            RemUn => self.arith(AOp::RemUn)?,
            And => self.arith(AOp::And)?,
            Or => self.arith(AOp::Or)?,
            Xor => self.arith(AOp::Xor)?,
            Shl => self.arith(AOp::Shl)?,
            Shr => self.arith(AOp::Shr)?,
            ShrUn => self.arith(AOp::ShrUn)?,
            Neg => self.arith(AOp::Neg)?,
            Ckfinite => self.arith(AOp::CkFinite)?,
            Not => self.arith(AOp::Not)?,
            AddOvf => self.arith(AOp::AddOvf)?,
            AddOvfUn => self.arith(AOp::AddOvfUn)?,
            SubOvf => self.arith(AOp::SubOvf)?,
            SubOvfUn => self.arith(AOp::SubOvfUn)?,
            MulOvf => self.arith(AOp::MulOvf)?,
            MulOvfUn => self.arith(AOp::MulOvfUn)?,
            ConvI1 | ConvI2 | ConvU1 | ConvU2 if self.narrow_discarded(i, ins.opcode) => {}
            ConvI1 => self.convert(conv::I1, Kind::I4)?,
            ConvI2 => self.convert(conv::I2, Kind::I4)?,
            ConvI4 => self.convert(conv::I4, Kind::I4)?,
            ConvI8 => self.convert(conv::I8, Kind::I8)?,
            ConvU1 => self.convert(conv::U1, Kind::I4)?,
            ConvU2 => self.convert(conv::U2, Kind::I4)?,
            ConvU4 => self.convert(conv::U4, Kind::I4)?,
            ConvU8 => self.convert(conv::U8, Kind::I8)?,
            ConvI => self.convert(conv::I, Kind::NI)?,
            ConvU => self.convert(conv::U, Kind::NI)?,
            ConvR4 => self.convert(conv::R4, Kind::R4)?,
            ConvR8 => self.convert(conv::R8, Kind::R8)?,
            ConvRUn => self.convert(conv::R_UN, Kind::R8)?,
            ConvOvfI1 => self.convert(conv::I1 | conv::OVF, Kind::I4)?,
            ConvOvfI2 => self.convert(conv::I2 | conv::OVF, Kind::I4)?,
            ConvOvfI4 => self.convert(conv::I4 | conv::OVF, Kind::I4)?,
            ConvOvfI8 => self.convert(conv::I8 | conv::OVF, Kind::I8)?,
            ConvOvfU1 => self.convert(conv::U1 | conv::OVF, Kind::I4)?,
            ConvOvfU2 => self.convert(conv::U2 | conv::OVF, Kind::I4)?,
            ConvOvfU4 => self.convert(conv::U4 | conv::OVF, Kind::I4)?,
            ConvOvfU8 => self.convert(conv::U8 | conv::OVF, Kind::I8)?,
            ConvOvfI => self.convert(conv::I | conv::OVF, Kind::NI)?,
            ConvOvfU => self.convert(conv::U | conv::OVF, Kind::NI)?,
            ConvOvfI1Un => self.convert(conv::I1 | conv::OVF | conv::UN, Kind::I4)?,
            ConvOvfI2Un => self.convert(conv::I2 | conv::OVF | conv::UN, Kind::I4)?,
            ConvOvfI4Un => self.convert(conv::I4 | conv::OVF | conv::UN, Kind::I4)?,
            ConvOvfI8Un => self.convert(conv::I8 | conv::OVF | conv::UN, Kind::I8)?,
            ConvOvfU1Un => self.convert(conv::U1 | conv::OVF | conv::UN, Kind::I4)?,
            ConvOvfU2Un => self.convert(conv::U2 | conv::OVF | conv::UN, Kind::I4)?,
            ConvOvfU4Un => self.convert(conv::U4 | conv::OVF | conv::UN, Kind::I4)?,
            ConvOvfU8Un => self.convert(conv::U8 | conv::OVF | conv::UN, Kind::I8)?,
            ConvOvfIUn => self.convert(conv::I | conv::OVF | conv::UN, Kind::NI)?,
            ConvOvfUUn => self.convert(conv::U | conv::OVF | conv::UN, Kind::NI)?,
            Ldsfld => {
                if self.dynamic_numeric_cast(i)? || self.value_insn(i, ins)? {
                    return Ok(());
                }
                let Operand::Field(t) = ins.operand else { return Err("bad ldsfld operand".into()) };
                let (f, dynamic, kind) = self.static_field(t, false)?;
                let r = self.push_slot(kind)?;
                self.ext2(if dynamic { crate::generics::GLDSFLD } else { extops::LDSFLD }, r, 0, 0, f);
            }
            Stsfld => {
                if self.value_insn(i, ins)? {
                    return Ok(());
                }
                let Operand::Field(t) = ins.operand else { return Err("bad stsfld operand".into()) };
                let (f, dynamic, _) = self.static_field(t, true)?;
                let (_e, r) = self.pop()?;
                self.ext2(if dynamic { crate::generics::GSTSFLD } else { extops::STSFLD }, r, 0, 0, f);
                self.last_def = None;
            }
            Newobj if self.value_insn(i, ins)? => {}
            Leave | LeaveS => {
                let t = self.branch_target(ins)?;
                self.leave(i, t)?
            }
            Endfinally => self.endfinally(i)?,
            Endfilter => self.endfilter()?,
            Throw => self.throw()?,
            Rethrow => self.rethrow(i)?,
            Ldftn | Ldvirtftn | Newobj | Callvirt if self.p15(ins)? => {}
            other => {
                if !self.value_insn(i, ins)? && !self.object_insn(i, ins)? {
                    return Err(format!("IL opcode {} is not supported yet", other.name()));
                }
            }
        }
        Ok(())
    }
}
