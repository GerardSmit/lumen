//! CoreLib implements fixed-size float vectors using Vector128 helpers.
//! Expose the scalar fields to the ordinary frame and arithmetic passes,
//! including on targets with no vector instructions.

use super::*;
use crate::objects::field_aux;
use crate::types::Store;

#[derive(Clone, Copy)]
enum Operation {
    Binary(Op),
    Unary(AOp),
    Cross,
    Dot,
    Length,
    Distance,
    DistanceSquared,
    Normalize,
    Lerp,
    Reflect,
}

impl Translator<'_> {
    /// Check the defining assembly and the concrete layout. In particular a
    /// user-defined type with the same name must run its own methods.
    fn float_vector(&mut self, m: MethodId) -> Option<(TypeId, u8)> {
        let md = self.rt.ts.method(m);
        let (ty, asm) = (md.owner, md.asm);
        let n = match &*self.rt.ts.ty(ty).name {
            "System.Numerics.Vector2" => 2,
            "System.Numerics.Vector3" => 3,
            "System.Numerics.Vector4" => 4,
            _ => return None,
        };
        if self.filter.is_some()
            || self.rt.debug.attached()
            || md.impl_flags & (0x08 | 0x20 | 0x40) != 0
            || self.rt.ts.corelib_asm().ok()? != asm
        {
            return None;
        }
        self.rt.ts.ensure_layout(ty).ok()?;
        let td = self.rt.ts.ty(ty);
        if td.obj.size.get() != u32::from(n) * 4
            || !td.mt.ref_offsets().is_empty()
            || (td.cctor.is_some() && !self.rt.ts.initialises_lazily(ty))
        {
            return None;
        }
        let mut fields = td
            .fields
            .iter()
            .map(|&f| self.rt.ts.field(f))
            .filter(|f| !f.is_static());
        for (lane, name) in ["X", "Y", "Z", "W"].iter().take(n as usize).enumerate() {
            let f = fields.next()?;
            if &*f.name != *name || f.store != Store::R4 || f.offset != lane as u32 * 4 {
                return None;
            }
        }
        fields.next().is_none().then_some((ty, n))
    }

    pub(super) fn vector_ctor(&mut self, m: MethodId, args: &[u8]) -> bool {
        let Some((_, n)) = self.float_vector(m) else {
            return false;
        };
        let sig = self.rt.ts.method(m).sig();
        let k = sig.params.len();
        if (k != 1 && k != n as usize)
            || args.len() != k + 1
            || !sig.params.iter().all(|t| matches!(t, SigType::R4))
        {
            return false;
        }
        for i in 0..n {
            self.vector_field(true, args[0], args[1 + i as usize % k], i);
        }
        self.last_def = None;
        true
    }

    fn vector_field(&mut self, store: bool, a: u8, b: u8, lane: u8) {
        let op = if store { extops::STFLD } else { extops::LDFLD };
        let aux = field_aux(u32::from(lane) * 4, Store::R4, true).expect("small float vector");
        self.ext2(op, a, b, 0, aux);
    }

    pub(super) fn vector_intrinsic(&mut self, m: MethodId) -> Result<bool> {
        let Some((ty, n)) = self.float_vector(m) else {
            return Ok(false);
        };
        let md = self.rt.ts.method(m);
        let instance = !md.is_static();
        let (asm, sig, name) = (md.asm, md.sig().clone(), md.name);
        if !instance && sig.params.is_empty() {
            let unit = match name {
                "get_Zero" => None,
                "get_One" => Some(n),
                "get_UnitX" => Some(0),
                "get_UnitY" => Some(1),
                "get_UnitZ" if n >= 3 => Some(2),
                "get_UnitW" if n == 4 => Some(3),
                _ => return Ok(false),
            };
            if self.rt.ts.type_of_sig(asm, &sig.ret).ok() != Some(ty) {
                return Ok(false);
            }
            let dst = self.push_temp(ty)?;
            self.ext2(extops::ZERO, dst, 0, 0, ty.0);
            if let Some(unit) = unit {
                let one = self.reg(self.w)?;
                self.load_number(one, Value::r4(1.0));
                for lane in 0..n {
                    if unit == n || unit == lane {
                        self.vector_field(true, dst, one, lane);
                    }
                }
            }
            self.last_def = None;
            return Ok(true);
        }
        let operation = match name {
            "op_Addition" | "Add" => Operation::Binary(Op::AddF32),
            "op_Subtraction" | "Subtract" => Operation::Binary(Op::SubF32),
            "op_Multiply" | "Multiply" => Operation::Binary(Op::MulF32),
            "op_Division" | "Divide" => Operation::Binary(Op::DivF32),
            "Negate" | "op_UnaryNegation" => Operation::Unary(AOp::Neg),
            "Abs" => Operation::Unary(AOp::Abs),
            "SquareRoot" => Operation::Unary(AOp::Math),
            "Cross" if n == 3 => Operation::Cross,
            "Dot" => Operation::Dot,
            "Distance" => Operation::Distance,
            "DistanceSquared" => Operation::DistanceSquared,
            "Length" if instance => Operation::Length,
            "LengthSquared" if instance => Operation::Dot,
            "Normalize" => Operation::Normalize,
            "Lerp" => Operation::Lerp,
            "Reflect" => Operation::Reflect,
            _ => return Ok(false),
        };
        let reduce = matches!(operation, Operation::Dot | Operation::DistanceSquared | Operation::Length | Operation::Distance);
        if (reduce && sig.ret != SigType::R4)
            || (!reduce && self.rt.ts.type_of_sig(asm, &sig.ret).ok() != Some(ty))
        {
            return Ok(false);
        }
        let count: usize = match operation {
            _ if instance => 1,
            Operation::Unary(_) | Operation::Normalize => 1,
            Operation::Lerp => 3,
            _ => 2,
        };
        let Some(start) = self.stack.len().checked_sub(count) else { return Ok(false) };
        let mut scalar = [false; 3];
        if instance {
            if !matches!(name, "Length" | "LengthSquared") || !sig.params.is_empty() || self.stack[start].kind != Kind::Ptr {
                return Ok(false);
            }
        } else {
            if sig.params.len() != count {
                return Ok(false);
            }
            for (j, t) in sig.params.iter().enumerate() {
                scalar[j] = *t == SigType::R4;
                let valid = if scalar[j] {
                    (matches!(operation, Operation::Binary(_)) || (j == 2 && matches!(operation, Operation::Lerp)))
                        && self.stack[start + j].kind == Kind::R4
                } else {
                    self.rt.ts.type_of_sig(asm, t).ok() == Some(ty)
                        && self.stack[start + j].kind == Kind::Val
                };
                if !valid {
                    return Ok(false);
                }
            }
            if scalar[..count].iter().all(|&s| s) {
                return Ok(false);
            }
        }

        // All reads precede the result. In particular the destination may
        // reuse the evaluation register containing the first source address.
        let needed = (count + 1) * n as usize + 2;
        if self.w + needed > MAX_FRAME {
            return Ok(false);
        }
        self.max_window = self.max_window.max(needed);
        let w = self.w as u8;
        let mut bases = [0; 3];
        for r in bases[..count].iter_mut().rev() {
            *r = self.pop()?.1;
        }
        let mut lanes = [[0; 4]; 3];
        for j in 0..count {
            let base = bases[j];
            if scalar[j] {
                lanes[j].fill(base);
            } else if let Some(k) = (0..j).find(|&k| bases[k] == base && !scalar[k]) {
                lanes[j] = lanes[k];
            } else {
                for lane in 0..n {
                    let r = w + n * j as u8 + lane;
                    self.vector_field(false, r, base, lane);
                    lanes[j][lane as usize] = r;
                }
            }
        }
        if count == 1 {
            lanes[1] = lanes[0];
        }
        let [x, y, amount] = lanes;
        let res = w + count as u8 * n;
        let tmp = res + n;
        if matches!(operation, Operation::Lerp) {
            self.load_number(tmp, Value::r4(1.0));
        }
        for lane in 0..n {
            let i = lane as usize;
            let r = res + lane;
            match operation {
                Operation::Cross => {
                    let (p, q) = ((i + 1) % 3, (i + 2) % 3);
                    self.abc(Op::MulF32, r, x[p], y[q]);
                    self.abc(Op::MulF32, tmp, x[q], y[p]);
                    self.abc(Op::SubF32, r, r, tmp);
                }
                Operation::Dot | Operation::Length | Operation::Normalize | Operation::Reflect =>
                    self.abc(Op::MulF32, r, x[i], y[i]),
                Operation::Distance | Operation::DistanceSquared => {
                    self.abc(Op::SubF32, r, x[i], y[i]);
                    self.abc(Op::MulF32, r, r, r);
                }
                Operation::Lerp => {
                    // Match the portable MultiplyAddEstimate order, including
                    // extrapolation and cancellation in the first product.
                    self.abc(Op::SubF32, r, tmp, amount[i]);
                    self.abc(Op::MulF32, r, x[i], r);
                    self.abc(Op::MulF32, tmp + 1, y[i], amount[i]);
                    self.abc(Op::AddF32, r, r, tmp + 1);
                }
                Operation::Binary(op) => self.abc(op, r, x[i], y[i]),
                Operation::Unary(op) => self.vector_unary(op, r, x[i]),
            }
        }
        if reduce || matches!(operation, Operation::Normalize | Operation::Reflect) {
            // Vector128.Sum pairs the two halves. Unused lanes are +0,
            // which also determines the sign of a zero result.
            self.abc(Op::AddF32, res, res, res + 1);
            if n < 4 {
                self.load_number(tmp, Value::r4(0.0));
            }
            let upper = if n == 2 {
                tmp
            } else {
                self.abc(Op::AddF32, res + 2, res + 2, if n == 4 { res + 3 } else { tmp });
                res + 2
            };
            let sum = if reduce { self.push_slot(Kind::R4)? } else { tmp };
            self.abc(Op::AddF32, sum, res, upper);
            if matches!(operation, Operation::Normalize | Operation::Length | Operation::Distance) {
                self.vector_unary(AOp::Math, sum, sum);
            }
            if matches!(operation, Operation::Normalize) {
                for lane in 0..n {
                    self.abc(Op::DivF32, res + lane, x[lane as usize], sum);
                }
            } else if matches!(operation, Operation::Reflect) {
                self.abc(Op::AddF32, sum, sum, sum);
                self.vector_unary(AOp::Neg, sum, sum);
                for lane in 0..n {
                    self.abc(Op::MulF32, res + lane, sum, y[lane as usize]);
                    self.abc(Op::AddF32, res + lane, res + lane, x[lane as usize]);
                }
            }
        }
        if !reduce {
            let dst = self.push_temp(ty)?;
            self.ext2(extops::ZERO, dst, 0, 0, ty.0);
            for lane in 0..n {
                self.vector_field(true, dst, res + lane, lane);
            }
        }
        self.last_def = None;
        Ok(true)
    }

    fn vector_unary(&mut self, op: AOp, dst: u8, src: u8) {
        let math = if op == AOp::Math {
            (crate::arith::MATH.iter().position(|f| f.name == "Sqrt").expect("Sqrt math intrinsic") as u32) << 8
        } else {
            0
        };
        self.ext2(extops::ARITH, dst, src, 0, extops::with_kinds(op as u32 | math, Kind::R4.tag(), None));
    }
}
