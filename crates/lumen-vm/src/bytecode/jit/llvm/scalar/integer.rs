//! Fixed-width semantics for unboxed integer lanes. Division is only valid
//! when the compiler has removed both LLVM undefined cases.
use super::{scalar, Arg, ArithOp, Bin, FunctionBuilder, Insn, Lang, Regs, Type, Value};
use crate::bytecode::jit::IntRound;
use lumen_codegen::{InstData, ValueDef};

#[derive(Clone, Copy)]
pub enum WrappingOp {
    Complement,
    LogicalRight,
}

pub(super) fn negate(b: &mut FunctionBuilder<'_>, value: Value) -> Value {
    let zero = b.iconst(Type::I64, 0);
    b.binary(Bin::Isub, zero, value)
}

pub(super) fn shift(b: &mut FunctionBuilder<'_>, op: Bin, value: Value, count: Value) -> Value {
    let mask = b.iconst(Type::I64, 63);
    let count = b.binary(Bin::Band, count, mask);
    b.binary(op, value, count)
}

pub(super) fn divide<L: Lang>(
    b: &mut FunctionBuilder<'_>, x: Value, y: Value, op: ArithOp,
) -> Result<Value, String> {
    let spec = L::JIT.unwrap().int_div.unwrap();
    if spec.round != IntRound::Trunc {
        return Err("expected truncating integer division".into());
    }
    let divisor = match b.func.values[y.index()].def {
        ValueDef::Result(inst, _) => match *b.func.inst(inst) {
            InstData::Iconst { ty: Type::I64, imm } => Some(imm),
            _ => None,
        },
        _ => None,
    };
    let rem = op == ArithOp::Mod;
    match divisor {
        None | Some(0) => Err("expected a nonzero constant integer divisor".into()),
        Some(-1) if rem && spec.checked_rem => Err("remainder may overflow".into()),
        Some(-1) if rem => Ok(b.iconst(Type::I64, 0)),
        Some(-1) => Ok(negate(b, x)),
        Some(_) => Ok(b.binary(if rem { Bin::Srem } else { Bin::Sdiv }, x, y)),
    }
}

pub(super) fn extension<L: Lang>(
    b: &mut FunctionBuilder<'_>, regs: &Regs, i: &Insn, op: WrappingOp,
) -> Result<Arg, String> {
    let get = |reg| {
        let arg = scalar(regs, reg)?;
        if Some(arg.tag) != L::JIT.unwrap().int_tag {
            return Err("expected a signed integer operand".to_string());
        }
        Ok(arg)
    };
    let left = get(i.b())?;
    let v = match op {
        WrappingOp::LogicalRight => shift(b, Bin::Ushr, left.v, get(i.c())?.v),
        WrappingOp::Complement => {
            let mask = b.iconst(Type::I64, -1);
            b.binary(Bin::Bxor, left.v, mask)
        }
    };
    Ok(Arg { v, ..left })
}
