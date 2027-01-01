//! Requests to services from code that seldom runs. A call of a service passes six arguments, which is most of
//! what an operation adds to a body. Here the operands go in one word to a helper of the module, one for each
//! service, that takes it apart and calls the service.
use super::{Bin, ConvOp, Function, FunctionBuilder, Lower, Refs, Service, Type, Value};
use lumen_codegen::Signature;

const REQUEST: u32 = super::super::helpers::REQUEST;
const BITS: u32 = 16;

/// `(context, registers, operands)`. Answers with the status of the service.
fn signature() -> Signature {
    use Type::{I32, I64};
    Signature::new(vec![I64, I64, I64], vec![I32])
}

/// The operands in one word, the first one lowest. None when one of them is too large.
fn packed(operands: [u32; 4]) -> Option<i64> {
    operands.iter().rev().try_fold(0u64, |all, &n| (n >> BITS == 0).then_some(all << BITS | u64::from(n))).map(|all| all as i64)
}

impl Lower<'_, '_, '_> {
    /// Call `service` in the short way when the current code seldom runs. What calls functions does so only in
    /// code that runs once: the helper takes native stack, of which recursion has to get by with little.
    pub(super) fn request(&mut self, service: Service, operands: [u32; 4]) -> Result<Option<Value>, String> {
        let enters = matches!(service, Service::Call | Service::CallSite | Service::CallList | Service::Construct | Service::ConstructList);
        let aside = self.b.current_block().is_some_and(|block| self.b.func.blocks[block.index()].cold);
        // An extra native frame on a recursive call costs stack even in size builds.
        let share = if enters { self.infrequent() } else { self.cold() || aside };
        if !share || self.build.opt == lumen_llvm::Optimization::None { return Ok(None); }
        let Some(word) = packed(operands) else { return Ok(None) };
        let id = REQUEST + service as u32;
        let helper = self.build.reference(&mut self.b, &mut self.refs, id, signature(), |build, sig| {
            let mut f = Function::new("request", sig.clone());
            let mut b = FunctionBuilder::new(&mut f);
            let entry = b.create_entry_block();
            let p = b.block_params(entry).to_vec();
            let target = build.service(&mut b, &mut Refs::new(), service)?;
            let mut args = vec![p[0], p[1]];
            for n in 0..4 {
                let shift = b.iconst(Type::I64, i64::from(n * BITS));
                let down = b.binary(Bin::Ushr, p[2], shift);
                let low = b.convert(ConvOp::Wrap, Type::I32, down);
                let mask = b.iconst(Type::I32, (1 << BITS) - 1);
                args.push(b.binary(Bin::Band, low, mask));
            }
            let status = b.call_fn(target, &args)[0];
            b.ret(&[status]);
            b.finish();
            build.module.define_local(id, &f, &[0, 1], &[], 0, true)
        })?;
        let word = self.b.iconst(Type::I64, word);
        Ok(Some(self.b.call_fn(helper, &[self.ctx, self.base, word])[0]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bytecode::jit::llvm::Compiler;
    use crate::ir::{Builder, Const, Module, Op};
    use lumen_llvm::Optimization;

    #[test]
    fn operands_share_a_word_only_when_each_fits() {
        assert_eq!(packed([1, 2, 3, 4]), Some(0x0004_0003_0002_0001));
        assert_eq!(packed([0xffff; 4]), Some(-1));
        assert_eq!(packed([0; 4]), Some(0));
        for at in 0..4 {
            for large in [0x1_0000, u32::MAX] {
                let mut operands = [7; 4];
                operands[at] = large;
                assert_eq!(packed(operands), None);
            }
        }
    }

    #[test]
    fn a_failed_guard_asks_through_the_helper_of_the_module() {
        let lowered = |opt| {
            let mut b = Builder::new("read", 1);
            let dst = b.reg();
            for name in ["first", "second"] {
                b.emit(Op::GetCell { dst, cell: 0, unset: false });
                b.emit(Op::SetGlobal { name: Const::text(name), src: dst });
            }
            b.ret([0]);
            let mut main = Builder::new("main", 0);
            let read = main.reg();
            main.emit(Op::Closure { dst: read, function: 1, captures: vec![] });
            main.emit(Op::SetGlobal { name: Const::text("read"), src: read });
            main.ret([read]);
            let program = Module { functions: vec![main.finish().unwrap(), b.finish().unwrap()], init: vec![0], ..Module::default() };
            let mut c = Compiler::for_function(opt, "program", None).unwrap();
            c.add_program(program).unwrap();
            c.finish().unwrap().ir().unwrap()
        };
        let helper = format!("@lumen_local_{}(", REQUEST + Service::GetCell as u32);
        let calls = |text: &str, name: &str| text.lines().filter(|l| l.contains("call ") && l.contains(name)).count();
        let text = lowered(Optimization::Speed);
        assert_eq!(calls(&text, "@lumen_d1_get_cell("), 1, "{text}");
        assert!(calls(&text, &helper) > 0, "{text}");
        // A size build uses the same service for both ordinary reads.
        let small = lowered(Optimization::Size);
        assert_eq!(calls(&small, "@lumen_d1_get_cell("), 1, "{small}");
        assert!(calls(&small, &helper) >= 2, "{small}");
        // Without optimization the lowering stays readable.
        let text = lowered(Optimization::None);
        assert!(calls(&text, "@lumen_d1_get_cell(") > 1 && !text.contains(&helper), "{text}");
    }
}
