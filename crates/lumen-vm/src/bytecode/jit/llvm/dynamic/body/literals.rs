//! Compact the repeated loads of a cold initializer into data. Each run
//! executes the existing load service in order, including retaining the
//! constant and releasing the previous slot. Containers are still built
//! by the original instructions on every execution.
use super::{Build, Lower, Node, Op, Refs, Service};
use lumen_codegen::{
    BinaryOp as Bin, ConvOp, FuncRef, Function, FunctionBuilder, IntCC, MemKind, Signature, Type, Value,
};

const LOADER: u32 = super::super::helpers::LOADER;
const DATA: u32 = 1 << 24;
// Amortize the helper call and data relocation over several service calls.
const MIN_RUN: usize = 4;

impl Lower<'_, '_, '_> {
    /// Only consecutive destinations, in one basic block and with the same
    /// rules. A loop head, handler or typed fallback is always a block entry.
    pub(super) fn constant_run(&mut self, rest: &[(Node, usize)]) -> Result<Option<usize>, String> {
        let Op::Const { dst, .. } = self.f.code[self.pc].op else { return Ok(None) };
        if self.state != self.out || !self.cold() || self.known_plain(dst as u32) || self.unit >= 0xff_ffff {
            return Ok(None);
        }
        let types = self.build.types.get(self.unit as usize);
        let mut count = 1;
        for &((state, pc), out) in rest {
            if pc != self.pc + count || state != self.state || out != state || self.blocks.contains_key(&(state, pc))
                || self.loops.iter().any(|&(head, _)| head == pc) {
                break;
            }
            let Op::Const { dst: r, .. } = self.f.code[pc].op else { break };
            if r != dst + count || self.build.ir.rules_at(self.f, pc) != self.rules { break; }
            // Keep direct stores direct. After the first service only
            // per-instruction facts can prove a different destination plain.
            if self.clean.at(pc, r) || types.and_then(|t| Self::type_tag(t.get(pc, r))).is_some_and(|tag| tag < super::abi::REF) {
                break;
            }
            count += 1;
        }
        if count < MIN_RUN { return Ok(None); }

        let offset = self.literals.len();
        for i in &self.f.code[self.pc..self.pc + count] {
            let Op::Const { dst, value } = &i.op else { unreachable!() };
            self.spellings.remove(&(*dst as u32));
            self.literals.extend_from_slice(&self.build.pool.add(value).to_le_bytes());
        }
        self.record_rules()?;
        let loader = loader(self.build, &mut self.b, &mut self.refs)?;
        let base = self.b.symbol_addr(DATA + self.unit);
        let offset = self.b.iconst(Type::I64, offset as i64);
        let data = self.b.binary(Bin::Iadd, base, offset);
        let (first, count32) = (self.int(dst as u32), self.int(count as u32));
        self.b.call_fn(loader, &[self.ctx, self.base, data, first, count32]);
        self.known.clear();
        Ok(Some(count))
    }

    pub(super) fn finish_literals(&mut self) -> Result<(), String> {
        if !self.literals.is_empty() {
            self.build.module.byte_literal(DATA + self.unit, &self.literals)?;
        }
        Ok(())
    }
}

fn signature() -> Signature {
    use Type::{I32, I64};
    Signature::new(vec![I64, I64, I64, I32, I32], vec![])
}

fn loader(build: &mut Build<'_>, b: &mut FunctionBuilder<'_>, refs: &mut Refs) -> Result<FuncRef, String> {
    build.reference(b, refs, LOADER, signature(), |build, sig| {
        let mut f = Function::new("load_constants", sig.clone());
        let mut body = FunctionBuilder::new(&mut f);
        let load = build.service(&mut body, &mut Refs::new(), Service::Load)?;
        emit(&mut body, load);
        body.finish();
        build.module.define_local(LOADER, &f, &[0, 1, 2], &[], 0, true)
    })
}

/// The byte literal is little endian even when the target differs from
/// the host. LLVM can combine the four byte loads on suitable targets.
fn index(b: &mut FunctionBuilder<'_>, at: Value) -> Value {
    let mut result = b.load(MemKind::I32U8, at, 0);
    for i in 1..4 {
        let byte = b.load(MemKind::I32U8, at, i);
        let shift = b.iconst(Type::I32, i64::from(i * 8));
        let part = b.binary(Bin::Ishl, byte, shift);
        result = b.binary(Bin::Bor, result, part);
    }
    result
}

/// `count` is always positive. The service cannot fail on valid registers.
fn emit(b: &mut FunctionBuilder<'_>, load: FuncRef) {
    let entry = b.create_entry_block();
    let p = b.block_params(entry);
    let (ctx, regs, data, first, count) = (p[0], p[1], p[2], p[3], p[4]);
    let (body, done) = (b.create_block(), b.create_block());
    let i = b.append_block_param(body, Type::I32);
    let zero = b.iconst(Type::I32, 0);
    b.jump(body, &[zero]);
    b.switch_to_block(body);
    let wide = b.convert(ConvOp::Uext, Type::I64, i);
    let width = b.iconst(Type::I64, 4);
    let offset = b.binary(Bin::Imul, wide, width);
    let at = b.binary(Bin::Iadd, data, offset);
    let k = index(b, at);
    let dst = b.binary(Bin::Iadd, first, i);
    b.call_fn(load, &[ctx, regs, dst, zero, zero, k]);
    let one = b.iconst(Type::I32, 1);
    let next = b.binary(Bin::Iadd, i, one);
    let more = b.icmp(IntCC::Ult, next, count);
    b.brif(more, body, &[next], done, &[]);
    b.switch_to_block(done);
    b.ret(&[]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_codegen::{interp::{run, BufferEnv, Env}, ExtFunc};

    struct Loads {
        data: BufferEnv,
        calls: Vec<Vec<u64>>,
    }

    impl Env for Loads {
        fn load(&mut self, addr: u64, bytes: u32) -> u64 { self.data.load(addr, bytes) }
        fn store(&mut self, _: u64, _: u32, _: u64) { panic!("the literal is immutable") }
        fn call(&mut self, f: &ExtFunc, _: &Signature, args: &[u64]) -> Result<Vec<u64>, u32> {
            assert_eq!(f.id, 9);
            self.calls.push(args.to_vec());
            Ok(vec![0])
        }
        fn call_indirect(&mut self, _: &Signature, _: u64, _: &[u64]) -> Result<Vec<u64>, u32> {
            unreachable!()
        }
    }

    #[test]
    fn constant_runs_keep_order_repetition_and_full_indices() {
        use Type::{I32, I64};
        let mut f = Function::new("loads", signature());
        let service = Signature::new(vec![I64, I64, I32, I32, I32, I32], vec![I32]);
        let load = f.import_function(service, 9);
        let mut b = FunctionBuilder::new(&mut f);
        emit(&mut b, load);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let keys = [0x8001_0203_u32, 0, 0x8001_0203, 0x105, u32::MAX];
        let mut mem = vec![0x55; 3];
        mem.extend(keys.into_iter().flat_map(u32::to_le_bytes));
        let mut env = Loads { data: BufferEnv { mem }, calls: vec![] };
        run(&f, &mut env, &[11, 12, 3, 17, keys.len() as u64]).unwrap();
        let want: Vec<_> = keys.iter().enumerate()
            .map(|(i, &k)| vec![11, 12, 17 + i as u64, 0, 0, u64::from(k)]).collect();
        assert_eq!(env.calls, want);
    }
}
