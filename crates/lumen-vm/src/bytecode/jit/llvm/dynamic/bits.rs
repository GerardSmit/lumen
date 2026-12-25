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
    let low = emit::to_int32(b, value);
    b.jump(join, &[low]);
    b.switch_to_block(join);
    result
}
