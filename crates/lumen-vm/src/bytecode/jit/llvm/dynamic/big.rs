//! One-limb arbitrary-precision integers. A failed guard resumes at the
//! original operation with both input words intact. Only an observed width
//! conversion may discard high bits.
use crate::aot_abi::dynamic::{self as abi, Intrinsic};
use crate::bytecode::CmpOp;
use crate::ir::{Arith, Const};
use lumen_codegen::{BinaryOp as Bin, Block, ConvOp, FunctionBuilder, IntCC, Type, Value};

pub(super) fn literal(value: &Const) -> Option<u64> {
    let Const::Big { negative: false, magnitude } = value else { return None };
    let n = magnitude.len().min(8);
    if magnitude[n..].iter().any(|&b| b != 0) { return None; }
    let mut bytes = [0; 8];
    bytes[..n].copy_from_slice(&magnitude[..n]);
    Some(u64::from_le_bytes(bytes))
}

pub(super) fn compare(b: &mut FunctionBuilder<'_>, op: CmpOp, x: Value, y: Value) -> Value {
    b.icmp(match op {
        CmpOp::Eq => IntCC::Eq,
        CmpOp::Ne => IntCC::Ne,
        CmpOp::Lt => IntCC::Ult,
        CmpOp::Le => IntCC::Ule,
        CmpOp::Gt => IntCC::Ugt,
        CmpOp::Ge => IntCC::Uge,
    }, x, y)
}

pub(super) fn supported(op: Arith) -> bool { !matches!(op, Arith::Pow | Arith::UShr) }

pub(super) fn from_number(b: &mut FunctionBuilder<'_>, x: Value, miss: Block) -> Value {
    let bits = b.integer_from_f64(x, Type::I64, miss);
    let limit = b.iconst(Type::I64, i64::MIN);
    b.guard_in_bounds(bits, limit, miss);
    bits
}

/// A conversion involving a one-limb integer after the shared call
/// helper has verified the current hook and argument count.
pub(super) fn convert_argument(
    b: &mut FunctionBuilder<'_>, id: Value, arg: Value, input: Value, miss: Block,
) -> (Value, Value) {
    let big = b.iconst(Type::I32, i64::from(abi::BIG_UINT));
    let num = b.iconst(Type::I32, i64::from(abi::NUM));
    let to_big = b.iconst(Type::I32, Intrinsic::ToBig as i64);
    let integer = b.icmp(IntCC::Eq, id, to_big);
    let [make, read, done] = std::array::from_fn(|_| b.create_block());
    let tag = b.append_block_param(done, Type::I32);
    let result = b.append_block_param(done, Type::I64);
    b.brif(integer, make, &[], read, &[]);
    b.switch_to_block(make);
    let fits = b.icmp(IntCC::Eq, arg, num);
    b.guard(fits, miss);
    let x = b.convert(ConvOp::Bitcast, Type::F64, input);
    let value = from_number(b, x, miss);
    b.jump(done, &[big, value]);
    b.switch_to_block(read);
    let [a, d] = [Intrinsic::ToNumber, Intrinsic::NumberOf].map(|i| {
        let expected = b.iconst(Type::I32, i as i64);
        b.icmp(IntCC::Eq, id, expected)
    });
    let ok = b.binary(Bin::Bor, a, d);
    b.guard(ok, miss);
    let fits = b.icmp(IntCC::Eq, arg, big);
    b.guard(fits, miss);
    let number = b.convert(ConvOp::FromUint, Type::F64, input);
    let value = b.convert(ConvOp::Bitcast, Type::I64, number);
    b.jump(done, &[num, value]);
    b.switch_to_block(done);
    (tag, result)
}

/// Validate the exact, nonnegative bit count of a one-limb conversion.
pub(super) fn width(b: &mut FunctionBuilder<'_>, n: Value, slow: Block) -> Value {
    let count = b.index_from_f64(n, Type::I64, slow);
    let last = b.iconst(Type::I64, 64);
    let fits = b.icmp(IntCC::Ule, count, last);
    b.guard(fits, slow);
    count
}

pub(super) fn mask(b: &mut FunctionBuilder<'_>, count: Value, x: Value) -> Value {
    let one = b.iconst(Type::I64, 1);
    let width = b.iconst(Type::I64, 64);
    let full = b.icmp(IntCC::Eq, count, width);
    let last = b.iconst(Type::I64, 63);
    let shift = b.binary(Bin::Band, count, last);
    let limit = b.binary(Bin::Ishl, one, shift);
    let mask = b.binary(Bin::Isub, limit, one);
    let result = b.binary(Bin::Band, x, mask);
    b.select(full, x, result)
}

/// Keep the full mathematical result unless only its low limb is observable.
/// A division or right shift always needs both complete inputs.
pub(super) fn binary(
    b: &mut FunctionBuilder<'_>, op: Arith, x: Value, y: Value, low: bool, slow: Block,
) -> Value {
    match op {
        Arith::Add | Arith::Sub => {
            let add = op == Arith::Add;
            let v = b.binary(if add { Bin::Iadd } else { Bin::Isub }, x, y);
            if !low {
                let fits = if add { b.icmp(IntCC::Uge, v, x) } else { b.icmp(IntCC::Uge, x, y) };
                b.guard(fits, slow);
            }
            v
        }
        Arith::Mul => {
            if !low {
                // A product of two 32-bit magnitudes always fits one limb.
                let both = b.binary(Bin::Bor, x, y);
                let limit = b.iconst(Type::I64, i64::from(u32::MAX));
                let fits = b.icmp(IntCC::Ule, both, limit);
                b.guard(fits, slow);
            }
            b.binary(Bin::Imul, x, y)
        }
        Arith::Div | Arith::IDiv | Arith::Mod => {
            let zero = b.iconst(Type::I64, 0);
            let valid = b.icmp(IntCC::Ne, y, zero);
            b.guard(valid, slow);
            b.binary(if op == Arith::Mod { Bin::Urem } else { Bin::Udiv }, x, y)
        }
        Arith::Shl | Arith::Shr => {
            let width = b.iconst(Type::I64, 64);
            b.guard_in_bounds(y, width, slow);
            if op == Arith::Shr { return b.binary(Bin::Ushr, x, y); }
            let v = b.binary(Bin::Ishl, x, y);
            if !low {
                let original = b.binary(Bin::Ushr, v, y);
                let fits = b.icmp(IntCC::Eq, original, x);
                b.guard(fits, slow);
            }
            v
        }
        Arith::And | Arith::Or | Arith::Xor => b.binary(super::bits::operator(op), x, y),
        _ => unreachable!("unsupported one-limb operation"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_codegen::{interp::{run, BufferEnv}, verify::verify, Function, Signature};

    #[test]
    fn numbers_past_the_signed_range_are_left_to_the_runtime() {
        let mut f = Function::new("make", Signature::new(vec![Type::F64], vec![Type::I64, Type::I32]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let x = b.block_params(entry)[0];
        let miss = b.create_block();
        let value = from_number(&mut b, x, miss);
        let yes = b.iconst(Type::I32, 1);
        b.ret(&[value, yes]);
        b.switch_to_block(miss);
        let (zero, no) = (b.iconst(Type::I64, 0), b.iconst(Type::I32, 0));
        b.ret(&[zero, no]);
        b.finish();
        let make = |x: f64| run(&f, &mut BufferEnv { mem: vec![] }, &[x.to_bits()]).unwrap();
        let below = (1u64 << 63) - 1024;
        for n in [0, 1, 1 << 53, below] { assert_eq!(make(n as f64), [n, 1]); }
        for x in [(1u64 << 63) as f64, -1.0, 0.5, f64::NAN] { assert_eq!(make(x), [0, 0]); }
    }

    #[test]
    fn exact_arithmetic_bails_before_wrapping_and_width_masks_the_low_limb() {
        for (op, x, y, cut, expected) in [
            (Arith::Add, u64::MAX, 1, None, [1, 0]),
            (Arith::Sub, 1, 2, None, [1, 0]),
            (Arith::Shl, 1 << 63, 1, None, [1, 0]),
            (Arith::Shr, 1 << 63, 63, None, [0, 1]),
            (Arith::Shr, 1, 64, None, [1, 0]),
            (Arith::Div, u64::MAX, 2, None, [0, u64::MAX / 2]),
            (Arith::Mod, 1, 0, None, [1, 0]),
            (Arith::Mul, u64::MAX, 3, None, [1, 0]),
            (Arith::Mul, u64::MAX, 3, Some(0.), [0, 0]),
            (Arith::Mul, u64::MAX, 3, Some(8.), [0, 253]),
            (Arith::Mul, u64::MAX, 3, Some(64.), [0, u64::MAX - 2]),
            (Arith::Mul, u64::MAX, 3, Some(65.), [1, 0]),
            (Arith::Add, u64::MAX, 1, Some(0.5), [1, 0]),
        ] {
            let sig = Signature::new(vec![Type::I64, Type::I64], vec![Type::I32, Type::I64]);
            let mut f = Function::new("one_integer", sig);
            let mut b = FunctionBuilder::new(&mut f);
            let entry = b.create_entry_block();
            let (left, right) = (b.block_params(entry)[0], b.block_params(entry)[1]);
            let miss = b.create_block();
            let mut result = binary(&mut b, op, left, right, cut.is_some(), miss);
            if let Some(n) = cut {
                let v = b.f64const(n);
                let count = width(&mut b, v, miss);
                result = mask(&mut b, count, result);
            }
            let ok = b.iconst(Type::I32, 0);
            b.ret(&[ok, result]);
            b.switch_to_block(miss);
            let failure = b.iconst(Type::I32, 1);
            let zero = b.iconst(Type::I64, 0);
            b.ret(&[failure, zero]);
            b.finish();
            verify(&f).unwrap();
            assert_eq!(run(&f, &mut BufferEnv { mem: vec![] }, &[x, y]).unwrap(), expected, "{op:?} {cut:?}");
        }
    }
}
