//! Portable System.Numerics.Quaternion operations. Keep each single-precision
//! product and addition in the order used by Quaternion.cs and Vector4.cs.

use super::*;

#[derive(Clone, Copy)]
pub(super) enum BlendRule {
    Ordered,
    SignBit,
}

impl Translator<'_> {
    /// Two .NET 11 CoreLibs use different tests for the short arc. Find
    /// the actual Vector128 operation, following at most one forwarding
    /// call to Quaternion's internal Vector128 overload.
    pub(super) fn blend_rule(&self, m: MethodId) -> Option<BlendRule> {
        let md = self.rt.ts.method(m);
        let asm = self.rt.ts.universe.get(md.asm);
        let mut rid = md.rid;
        for _ in 0..2 {
            let body = asm.method_body(rid).ok()??;
            let mut next = None;
            for item in body.folded_instructions() {
                let ins = item.ok()?.instruction;
                let cildec::Operand::Method(token) = ins.operand else { continue };
                if ins.opcode != OpCode::Call {
                    continue;
                }
                let method = match token.table()? {
                    TableId::MethodSpec => asm.method_spec(token.rid()).ok()?.0,
                    _ => token,
                };
                let (owner, name) = match method.table()? {
                    TableId::MethodDef => (asm.method_owner(method.rid())?, asm.method_name(method.rid())),
                    TableId::MemberRef => {
                        let r = asm.member_ref(method.rid()).ok()?;
                        if r.parent.table() != Some(TableId::TypeDef) {
                            continue;
                        }
                        (r.parent.rid(), r.name)
                    }
                    _ => continue,
                };
                match (asm.type_name(owner).ok()?, name) {
                    (("System.Runtime.Intrinsics", "Vector128"), "GreaterThanOrEqual") => return Some(BlendRule::Ordered),
                    (("System.Runtime.Intrinsics", "Vector128"), "IsPositive") => return Some(BlendRule::SignBit),
                    (("System.Numerics", "Quaternion"), "Lerp") if method.table() == Some(TableId::MethodDef) => {
                        next = Some(method.rid());
                    }
                    _ => {}
                }
            }
            rid = next?;
        }
        None
    }

    pub(super) fn conjugate(&mut self, q: u8, out: u8, tmp: u8) {
        self.load_number(tmp, Value::r4(-1.0));
        self.load_number(tmp + 1, Value::r4(1.0));
        for i in 0..4 {
            self.abc(Op::MulF32, out + i, q + i, if i == 3 { tmp + 1 } else { tmp });
        }
    }

    pub(super) fn hamilton(&mut self, left: u8, right: u8, out: u8, tmp: u8) {
        // CoreLib starts with right * left.W. It then shuffles right for
        // each remaining component of left, applies a sign vector to each
        // product, and adds the accumulated result as the last operand.
        let (p, m) = (tmp + 4, tmp + 5);
        self.load_number(p, Value::r4(1.0));
        self.load_number(m, Value::r4(-1.0));
        for i in 0..4 {
            self.abc(Op::MulF32, out + i, right + i, left + 3);
        }
        for (k, shuffle, signs) in [
            (0, [3, 2, 1, 0], [p, m, p, m]),
            (1, [2, 3, 0, 1], [p, p, m, m]),
            (2, [1, 0, 3, 2], [m, p, p, m]),
        ] {
            for i in 0..4 {
                self.abc(Op::MulF32, tmp + i, right + shuffle[i as usize], left + k);
            }
            for i in 0..4 {
                self.abc(Op::MulF32, tmp + i, tmp + i, signs[i as usize]);
            }
            for i in 0..4 {
                self.abc(Op::AddF32, out + i, tmp + i, out + i);
            }
        }
    }

    pub(super) fn rotate_vector(&mut self, v: u8, dim: u8, out: u8, tmp: u8) {
        let q = v + dim;
        // Vector4.Transform extends the input to (x, y, z, 1), with z = +0
        // for Vector2. A Vector4 keeps its actual W. Do not normalize the
        // quaternion or replace the conjugate by the multiplicative inverse.
        let padded = tmp + 10;
        let value = if dim == 4 {
            v
        } else {
            for i in 0..dim {
                self.mov(padded + i, v + i);
            }
            if dim == 2 {
                self.load_number(padded + 2, Value::r4(0.0));
            }
            self.load_number(padded + 3, Value::r4(1.0));
            padded
        };
        // Concatenate reverses its arguments: q * (value * Conjugate(q)).
        self.conjugate(q, out, tmp);
        self.hamilton(value, out, tmp + 6, tmp);
        self.hamilton(q, tmp + 6, out, tmp);
    }

    fn dot4(&mut self, x: u8, y: u8, tmp: u8) {
        for i in 0..4 {
            self.abc(Op::MulF32, tmp + i, x + i, y + i);
        }
        self.abc(Op::AddF32, tmp, tmp, tmp + 1);
        self.abc(Op::AddF32, tmp + 2, tmp + 2, tmp + 3);
        self.abc(Op::AddF32, tmp, tmp, tmp + 2);
    }

    pub(super) fn inverse_quaternion(&mut self, q: u8, out: u8, tmp: u8) -> Result<()> {
        self.dot4(q, q, tmp);
        self.conjugate(q, out, tmp + 4);
        for i in 0..4 {
            self.abc(Op::DivF32, out + i, out + i, tmp);
        }
        // The AndNot mask in Quaternion.Inverse clears all bits for a
        // squared length <= 2^-23. In particular unordered does not clear it.
        self.load_number(tmp + 1, Value::r4(f32::EPSILON));
        let skip = self.b.cmp_jump(Op::JumpIfLe, tmp, tmp + 1, true);
        for i in 0..4 {
            self.load_number(out + i, Value::r4(0.0));
        }
        self.b.here(skip).map_err(|e| e.to_string())
    }

    pub(super) fn blend_quaternion(&mut self, x: u8, y: u8, out: u8, tmp: u8, rule: BlendRule) -> Result<()> {
        // IsPositive uses the sign bit of the dot product, which differs
        // from the ordered comparison on negative zero and NaNs.
        self.dot4(x, y, tmp);
        match rule {
            BlendRule::Ordered => self.load_number(tmp + 1, Value::r4(0.0)),
            BlendRule::SignBit => {
                self.ext2(extops::ARITH, tmp, tmp, 0, extops::with_kinds(AOp::ToBits as u32, Kind::R4.tag(), None));
                self.load_number(tmp + 1, Value::i4(0));
            }
        }
        let keep = self.b.cmp_jump(Op::JumpIfLe, tmp + 1, tmp, false);
        for i in 0..4 {
            self.vector_unary(AOp::Neg, y + i, y + i);
        }
        self.b.here(keep).map_err(|e| e.to_string())?;
        let amount = y + 4;
        self.load_number(tmp, Value::r4(1.0));
        self.abc(Op::SubF32, tmp, tmp, amount);
        for i in 0..4 {
            self.abc(Op::MulF32, out + i, x + i, tmp);
            self.abc(Op::MulF32, tmp + 1, y + i, amount);
            self.abc(Op::AddF32, out + i, out + i, tmp + 1);
        }
        self.dot4(out, out, tmp);
        self.vector_unary(AOp::Math, tmp, tmp);
        for i in 0..4 {
            self.abc(Op::DivF32, out + i, out + i, tmp);
        }
        Ok(())
    }
}
