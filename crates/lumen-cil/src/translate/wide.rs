//! Large direct calls. For independent numeric expressions we can stage
//! arguments in the final window in IL order. No expression may re-enter
//! the VM, borrow the window or transfer control into the middle of it.

use super::*;

pub(super) struct WideCall {
    pub start: usize,
    ends: Vec<usize>,
    method: MethodId,
}

fn scalar(t: &SigType) -> bool {
    use SigType::*;
    matches!(t, Bool | Char | I1 | U1 | I2 | U2 | I4 | U4 | I8 | U8 | R4 | R8 | IntPtr | UIntPtr)
}

impl Translator<'_> {
    /// Returned in reverse instruction order for consumption by the forward walk.
    pub(super) fn wide_calls(&mut self) -> Vec<WideCall> {
        let mut plans = Vec::new();
        if (self.body.max_stack as usize) < MAX_FRAME / 2 || self.g.shared || self.filter.is_some()
            || self.async_body || !self.body.handlers.is_empty() || self.rt.debug.attached()
        {
            return plans;
        }
        for i in (0..self.body.insns.len()).rev() {
            let ins = &self.body.insns[i].instruction;
            if ins.opcode != OpCode::Call || self.g.plan.dead[i] {
                continue;
            }
            let Operand::Method(token) = ins.operand else { continue };
            let Ok(CallTarget::Method(method)) = self.rt.ts.resolve_callee_in(self.asm, token, &self.g.args) else { continue };
            let md = self.rt.ts.method(method);
            let sig = md.sig();
            let n = sig.params.len();
            if md.asm != self.asm || sig.has_this || self.w + n < MAX_FRAME || n > i
                || !sig.params.iter().all(scalar) || (sig.returns_value() && !scalar(&sig.ret))
            {
                continue;
            }
            if let Some(plan) = self.wide_arguments(method, n, i) {
                plans.push(plan);
            }
        }
        plans
    }

    fn wide_arguments(&self, method: MethodId, count: usize, call: usize) -> Option<WideCall> {
        use OpCode::*;
        let mut start = call;
        let mut ends = Vec::with_capacity(count);
        for _ in 0..count {
            ends.push(start);
            let mut needed = 1;
            while needed != 0 {
                start = start.checked_sub(1)?;
                match self.body.insns[start].instruction.opcode {
                    Ldloc0 | Ldloc1 | Ldloc2 | Ldloc3 | LdlocS | Ldloc
                    | Ldarg0 | Ldarg1 | Ldarg2 | Ldarg3 | LdargS | Ldarg
                    | LdcI4M1 | LdcI40 | LdcI41 | LdcI42 | LdcI43 | LdcI44 | LdcI45 | LdcI46
                    | LdcI47 | LdcI48 | LdcI4S | LdcI4 | LdcI8 | LdcR4 | LdcR8 => needed -= 1,
                    ConvI1 | ConvI2 | ConvI4 | ConvI8 | ConvU1 | ConvU2 | ConvU4 | ConvU8
                    | ConvI | ConvU | ConvR4 | ConvR8 | ConvRUn | Neg | Not => {}
                    Add | Sub | Mul | And | Or | Xor | Shl | Shr | ShrUn => needed += 1,
                    _ => return None,
                }
            }
        }
        for j in start..=call {
            let f = &self.body.insns[j];
            if self.g.plan.dead[j] || f.first_offset != f.instruction.offset || (j != start && self.leaders[j]) {
                return None;
            }
        }
        ends.reverse();
        Some(WideCall { start, ends, method })
    }

    pub(super) fn emit_wide_call(&mut self, plan: WideCall) -> Result<()> {
        let n = plan.ends.len();
        if self.w + n >= u16::MAX as usize {
            return Err("wide call exceeds the VM frame limit".into());
        }
        let body = self.body.clone();
        let sig = self.rt.ts.method(plan.method).sig().clone();
        self.flush()?;
        let mut at = plan.start;
        for (j, end) in plan.ends.into_iter().enumerate() {
            for idx in at..end {
                self.cur_insn = idx;
                self.insn(idx, &body.insns[idx].instruction)?;
            }
            at = end;
            let (arg, r) = self.pop()?;
            if arg.kind != kind_of(self.rt, self.asm, &sig.params[j])? {
                return Err(format!("incompatible wide call argument {j}"));
            }
            self.b.abc(Op::MoveTo, r, 0, 0);
            self.b.aux((self.w + 1 + j) as u32);
            self.last_def = None;
        }
        let w = self.reg(self.w)?;
        let func = self.rt.method_value(plan.method);
        self.load_const(w, Const::Method(plan.method), func);
        let results = 1 + sig.returns_value() as u8;
        if n < u8::MAX as usize {
            self.b.abc(Op::Call, w, (n + 1) as u8, results);
        } else {
            self.b.abc(Op::CallWide, w, 0, results);
            self.b.aux(n as u32);
        }
        self.last_def = None;
        if sig.returns_value() {
            let kind = kind_of(self.rt, self.asm, &sig.ret)?;
            let dst = self.push_slot(kind)?;
            self.mov(dst, w);
        }
        self.skip = at - plan.start;
        Ok(())
    }
}
