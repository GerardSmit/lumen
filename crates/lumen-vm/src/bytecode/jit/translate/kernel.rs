//! Guard a closed LLVM call before touching any user storage. Both paths
//! return to the same VM register window. The miss path can throw, suspend
//! or move the stack exactly like the original bytecode call.
use super::*;
use super::super::{llvm::{scalar::kernel::repr, KernelType}, Frame};

impl<L: Lang> Tr<'_, '_, L> {
    pub(super) fn kernel_call(&mut self, pc: usize, a: usize) -> Result<bool, String> {
        let Some(site) = self.kernels.and_then(|k| k.sites.get(&pc)).cloned() else {
            return Ok(false);
        };
        if !self.aot || self.outer.is_some() || PTR != Type::I64 {
            return Ok(false);
        }
        let miss = self.fb.create_block();
        let join = self.fb.create_block();
        let check = self.helper(ready::<L> as *const () as usize,
            &[PTR, Type::I32, Type::I32, Type::I32], Some(Type::I32));
        let reg = self.i32c(a as i64);
        let k = self.i32c(i64::from(site.constant));
        let budget = self.i32c(i64::from(site.budget));
        let ok = self.fb.call_fn(check, &[self.frame, reg, k, budget])[0];
        self.guard_or(ok, miss);

        let mut args = Vec::new();
        let slots = self.slots();
        for (i, parameter) in site.params.iter().enumerate() {
            let r = a + 1 + i;
            let (tag, kind) = match parameter {
                KernelType::Scalar(t) => repr::<L>(*t)?,
                #[cfg(feature = "aot-output")]
                KernelType::Unused => return Err("hidden arguments require a standalone entry".into()),
                _ => (site.tag, PTR_MEM),
            };
            let actual = self.tag(r);
            let valid = self.is_tag(actual, tag);
            self.guard_or(valid, miss);
            let value = self.fb.load(kind, slots, Self::roff(r) + PAYLOAD);
            if !matches!(parameter, KernelType::Scalar(_)) {
                let zero = self.ptrc(0);
                let valid = self.fb.icmp(IntCC::Ne, value, zero);
                self.guard_or(valid, miss);
            }
            if let KernelType::Value(lanes) = parameter {
                let mut offset = 0;
                for &t in lanes {
                    let (_, memory) = repr::<L>(t)?;
                    args.push(self.fb.load(memory, value, offset));
                    offset += memory.bytes() as i32;
                }
            } else {
                args.push(value);
            }
        }

        // All guards precede the call. Its complete graph has no backedge,
        // callback, managed reference or exception. Every byref owner is
        // still counted in the original VM frame until the call completes.
        let callee = self.fb.func.import_function(site.sig, site.id);
        let result = self.fb.call_fn(callee, &args);
        let bytes = match &site.result {
            Some(KernelType::Value(fields)) => fields.iter().map(|t| t.bits() / 8).sum(),
            _ => 0u32,
        };
        let window = a as u32 | ((site.result.is_some() as u32) << 8) | (site.extent << 9) | (bytes << 18);
        let packed = self.i32c(i64::from(window));
        let clear = self.helper(finish::<L> as *const () as usize,
            &[PTR, Type::I32, Type::I32], Some(PTR));
        let buffer = self.fb.call_fn(clear, &[self.frame, packed, budget])[0];
        match &site.result {
            Some(KernelType::Scalar(t)) => {
                let (tag, mem) = repr::<L>(*t)?;
                self.fb.store(mem, slots, result[0], Self::roff(a) + PAYLOAD);
                self.store_tag(a, tag);
            }
            Some(KernelType::Value(fields)) => {
                let mut offset = 0;
                for (&t, &v) in fields.iter().zip(&result) {
                    let (_, mem) = repr::<L>(t)?;
                    self.fb.store(mem, buffer, v, offset);
                    offset += mem.bytes() as i32;
                }
                self.fb.store(PTR_MEM, slots, buffer, Self::roff(a) + PAYLOAD);
                self.store_tag(a, site.tag);
            }
            Some(KernelType::Borrow(_)) => return Err("cannot return a borrowed address".into()),
            #[cfg(feature = "aot-output")]
            Some(KernelType::Unused) => return Err("a hidden argument cannot be returned".into()),
            None => {}
        }
        self.fb.jump(join, &[]);
        self.fb.switch_to_block(miss);
        self.fb.mark_cold();
        let st = self.call_pc(helpers::h_call::<L> as helpers::H1<L> as usize, pc, None);
        self.status(st, pc);
        self.fb.jump(join, &[]);
        self.fb.switch_to_block(join);
        Ok(true)
    }
}

// SAFETY: the JIT frame and caller are live. The checked constant index and
// slot refer to this prototype. No pointer to a previous run is embedded.
unsafe extern "C" fn ready<L: Lang>(frame: *mut Frame<L>, slot: u32, k: u32, budget: u32) -> u32 {
    let cx = &*(*frame).interp;
    super::super::llvm::stats::count(|s| s.numeric_attempts += 1);
    let th = &*cx.th;
    if th.attention != 0 || th.frames.len() + budget as usize >= th.limit as usize
        || (L::SAFEPOINTS && th.entry_budget <= budget as i32)
    {
        return 0;
    }
    let caller = th.frames.last().unwrap_unchecked();
    let callee = &th.stack[caller.base as usize + slot as usize];
    let active = &*(*frame).chunk;
    let Some(expected) = active.consts.get(k as usize) else { return 0 };
    (&*cx.lang).llvm_can_call(callee, expected) as u32
}

// SAFETY: the closed call has completed with no callbacks or stack changes.
// Drop the same slots as a fixed-count return. The language owns the result
// buffer and may only resize plain backing storage here.
unsafe extern "C" fn finish<L: Lang>(frame: *mut Frame<L>, window: u32, budget: u32) -> usize {
    let cx = &*(*frame).interp;
    super::super::llvm::stats::count(|s| s.numeric_calls += 1);
    let th = &mut *cx.th;
    if L::SAFEPOINTS {
        th.entry_budget -= budget as i32;
    }
    let func = th.frames.last().unwrap_unchecked().base as usize + (window & 255) as usize;
    let count = ((window >> 8) & 1) as usize;
    let extent = ((window >> 9) & 511) as usize;
    let bytes = (window >> 18) as usize;
    th.clear(func, (func + 1 + extent).max(th.top).min(th.stack.len()));
    th.top = func + count;
    if bytes == 0 { 0 } else { (&mut *cx.lang).llvm_value_buffer(bytes) }
}
