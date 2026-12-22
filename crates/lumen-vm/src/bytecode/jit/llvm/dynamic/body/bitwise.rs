//! Inline the 32-bit numeric case of Context::bitwise in ordinary bodies.
//! Unlike a typed loop or twin, each input may still require conversion.
use super::*;
use super::super::bits;

impl Lower<'_, '_, '_> {
    fn bit_operand(&mut self, r: u32, tag: Value, slow: Block) -> Value {
        match self.tag_of(r) {
            Some(abi::NUM) => {
                let x = self.bits(MemKind::F64, r);
                emit::wrapping_i32(&mut self.b, x)
            }
            Some(abi::INT32) => {
                let bits = self.bits(MemKind::I64, r);
                self.b.convert(ConvOp::Wrap, Type::I32, bits)
            }
            _ => {
                let x = self.bits(MemKind::I64, r);
                bits::narrow(&mut self.b, tag, x, slow)
            }
        }
    }

    pub(super) fn bitwise(
        &mut self, op: Arith, a: u32, x: u32, rhs: &Operand, slow: impl FnOnce(&mut Self) -> Result<(), String>,
    ) -> Result<(), String> {
        if !self.rules.number_bits() { return slow(self); }
        let (y, constant) = match rhs {
            Operand::Reg(y) => (*y as u32, None),
            Operand::Const(k) => match k.bit_number() {
                Some(n) => (0, Some(n)),
                None => return slow(self),
            },
        };
        let tx = self.tag(x);
        let other = self.b.create_block();
        let left = self.bit_operand(x, tx, other);
        let right = match constant {
            Some(n) => self.b.iconst(Type::I32, i64::from(lumen_common::arithmetic::trunc_i32_wrapping(n))),
            None => {
                let ty = self.tag(y);
                self.bit_operand(y, ty, other)
            }
        };
        if self.rules.checks_bit_rhs() {
            let zero = self.int(0);
            let valid = self.b.icmp(IntCC::Sge, right, zero);
            self.check(valid, other);
        }
        // The codegen operations mask a shift count by the operand width.
        let result = self.b.binary(bits::operator(op), left, right);
        let convert = if self.rules.has(Rules::UNSIGNED_BITS) || op == Arith::UShr { ConvOp::FromUint } else { ConvOp::FromSint };
        let value = self.b.convert(convert, Type::F64, result);
        self.store(a, abi::NUM, MemKind::F64, value)?;
        self.or(other, slow)
    }
}
