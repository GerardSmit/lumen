//! Word operations shared by dynamic arithmetic and exact native calls.
use crate::aot_abi::dynamic as abi;
use crate::bytecode::jit::{emit, Int32Op};
use crate::ir::Arith;
use lumen_codegen::{BinaryOp as Bin, Block, ConvOp, FunctionBuilder, IntCC, Type, Value};

pub(super) fn operator(op: Arith) -> Bin {
    emit::bits_op(match op {
        Arith::And => Int32Op::And,
        Arith::Or => Int32Op::Or,
        Arith::Xor => Int32Op::Xor,
        Arith::Shl => Int32Op::Shl,
        Arith::Shr => Int32Op::Shr,
        Arith::UShr => Int32Op::UShr,
        _ => unreachable!("a numeric operation has its own lowering"),
    })
}

/// The low word after conversion through a double. Integer payloads in the
/// exact range already hold the right bits. Larger integers must be rounded
/// first. Leave those, objects and other conversions to the service.
pub(super) fn narrow(b: &mut FunctionBuilder<'_>, tag: Value, bits: Value, slow: Block) -> Value {
    let num = b.iconst(Type::I32, i64::from(abi::NUM));
    let float = b.icmp(IntCC::Eq, tag, num);
    let [double, whole, join] = std::array::from_fn(|_| b.create_block());
    let result = b.append_block_param(join, Type::I32);
    b.brif(float, double, &[], whole, &[]);
    b.switch_to_block(whole);
    let int = b.iconst(Type::I32, i64::from(abi::INT));
    let int32 = b.iconst(Type::I32, i64::from(abi::INT32));
    let wide = b.icmp(IntCC::Eq, tag, int);
    let exact = emit::exact_range(b, bits);
    let safe = b.binary(Bin::Band, wide, exact);
    let small = b.icmp(IntCC::Eq, tag, int32);
    let valid = b.binary(Bin::Bor, small, safe);
    b.guard(valid, slow);
    let low = b.convert(ConvOp::Wrap, Type::I32, bits);
    b.jump(join, &[low]);
    b.switch_to_block(double);
    let value = b.convert(ConvOp::Bitcast, Type::F64, bits);
    let low = emit::wrapping_i32(b, value);
    b.jump(join, &[low]);
    b.switch_to_block(join);
    result
}

const REDUCE: u32 = (1 << 27) + 0x50_0007;

fn reduction_signature() -> lumen_codegen::Signature {
    lumen_codegen::Signature::new(vec![Type::F64], vec![Type::I32])
}

/// Only the cold, general reduction in wrapping_i32 needs to extract the
/// double's significand. Sharing it leaves the exact in-range conversion
/// small enough to inline in callers. No guest frame or runtime is needed.
fn cold_reductions(f: &lumen_codegen::Function) -> Vec<(lumen_codegen::Inst, Value)> {
    use lumen_codegen::InstData;
    f.blocks.iter().filter(|block| block.cold).flat_map(|block| &block.insts).filter_map(|&i| {
        let InstData::Convert { op: ConvOp::ToInt32Modulo, arg, .. } = *f.inst(i) else { return None };
        f.i32_roundtrip(arg, ConvOp::ToInt32Modulo).is_none().then_some((i, arg))
    }).collect()
}

fn reduce_with(f: &mut lumen_codegen::Function, func: lumen_codegen::FuncRef, uses: Vec<(lumen_codegen::Inst, Value)>) {
    f.set_func_effects(func, lumen_codegen::CallEffects::READNONE);
    for (i, arg) in uses {
        // The helper has the same single operand, result and source line.
        f.insts[i.index()] = lumen_codegen::InstData::Call { func, args: [arg].as_slice().into() };
    }
}

pub(super) fn share_reductions(
    build: &mut super::program::Build<'_>, b: &mut FunctionBuilder<'_>, refs: &mut super::program::Refs,
) -> Result<(), String> {
    let uses = cold_reductions(b.func);
    if uses.is_empty() { return Ok(()); }
    let func = build.reference(b, refs, REDUCE, reduction_signature(), |build, sig| {
        let mut f = lumen_codegen::Function::new("reduce_i32", sig.clone());
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let value = b.block_params(entry)[0];
        let result = b.convert(ConvOp::ToInt32Modulo, Type::I32, value);
        b.ret(&[result]);
        b.finish();
        build.module.define_local(REDUCE, &f, &[], &[], 0, true)
    })?;
    reduce_with(b.func, func, uses);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_codegen::{Function, InstData};

    #[test]
    fn only_general_cold_conversions_share_the_local_helper() {
        let mut f = Function::new("reduce", reduction_signature());
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let x = b.block_params(entry)[0];
        let hot = b.convert(ConvOp::ToInt32Modulo, Type::I32, x);
        let a = emit::wrapping_i32(&mut b, x);
        let y = b.convert(ConvOp::FromUint, Type::F64, a);
        let exact = emit::wrapping_i32(&mut b, y);
        let z = b.binary(Bin::Fadd, x, y);
        let c = emit::wrapping_i32(&mut b, z);
        let first = b.binary(Bin::Bxor, hot, exact);
        let result = b.binary(Bin::Bxor, first, c);
        b.ret(&[result]);
        b.finish();
        let uses = cold_reductions(&f);
        assert_eq!(uses.len(), 2);
        let func = f.import_function(reduction_signature(), REDUCE);
        reduce_with(&mut f, func, uses);
        lumen_codegen::verify::verify(&f).unwrap();
        assert_eq!(f.insts.iter().filter(|i| matches!(i, InstData::Call { .. })).count(), 2);
        assert_eq!(f.insts.iter().filter(|i| matches!(i, InstData::Convert { op: ConvOp::ToInt32Modulo, .. })).count(), 1);
        assert!(cold_reductions(&f).is_empty());
    }
}
