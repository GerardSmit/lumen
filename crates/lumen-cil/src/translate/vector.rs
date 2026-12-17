//! CoreLib implements fixed-size float vectors and rotations using Vector128 helpers.
//! Expose the scalar fields to the ordinary frame and arithmetic passes,
//! including on targets with no vector instructions.

mod geometry;
mod matrix;
mod quaternion;

use super::*;
use crate::objects::field_aux;
use crate::types::{MethodImpl, Store, TypeKind};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    Float,
    Vector2,
    Vector3,
    Vector4,
    Quaternion,
    Matrix3x2,
    Matrix4x4,
}

impl Shape {
    fn len(self) -> u8 {
        match self {
            Self::Float => 1,
            Self::Vector2 => 2,
            Self::Vector3 => 3,
            Self::Vector4 | Self::Quaternion => 4,
            Self::Matrix3x2 => 6,
            Self::Matrix4x4 => 16,
        }
    }

    /// Number of spatial axes and number of fields per stored row.
    fn matrix(self) -> Option<(u8, u8)> {
        match self {
            Self::Matrix3x2 => Some((2, 2)),
            Self::Matrix4x4 => Some((3, 4)),
            _ => None,
        }
    }

    fn packed(self, args: &[Self]) -> bool {
        use Shape::*;
        match (self, args) {
            (Vector2 | Vector3 | Vector4 | Matrix3x2 | Matrix4x4, [Float]) => true,
            (Vector3, [Vector2, Float]) | (Vector4, [Vector2, Float, Float]) => true,
            (Vector4 | Quaternion, [Vector3, Float]) => true,
            (Matrix3x2, [Vector2] | [Vector2, Vector2, Vector2]) => true,
            (Matrix4x4, [Matrix3x2] | [Vector4] | [Vector4, Vector4, Vector4, Vector4]) => true,
            _ => args.len() == self.len() as usize && args.iter().all(|&a| a == Float),
        }
    }
}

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
    fn vector_method(&mut self, m: MethodId) -> Option<(TypeId, Shape)> {
        let md = self.rt.ts.method(m);
        let (ty, asm) = (md.owner, md.asm);
        let sig = md.sig();
        if self.filter.is_some()
            || self.rt.debug.attached()
            || md.imp != MethodImpl::Il
            || md.inst.is_some()
            || md.impl_flags & (0x08 | 0x20 | 0x40) != 0
            || sig.vararg
            || sig.generic_arity != 0
            || sig.has_this == md.is_static()
            || self.rt.ts.ty(ty).def?.asm != asm
        {
            return None;
        }
        Some((ty, self.vector_shape(ty)?))
    }

    fn vector_shape(&mut self, ty: TypeId) -> Option<Shape> {
        let shape = match &*self.rt.ts.ty(ty).name {
            "System.Numerics.Vector2" => Shape::Vector2,
            "System.Numerics.Vector3" => Shape::Vector3,
            "System.Numerics.Vector4" => Shape::Vector4,
            "System.Numerics.Quaternion" => Shape::Quaternion,
            "System.Numerics.Matrix3x2" => Shape::Matrix3x2,
            "System.Numerics.Matrix4x4" => Shape::Matrix4x4,
            _ => return None,
        };
        let asm = self.rt.ts.ty(ty).def?.asm;
        if self.rt.ts.corelib_asm().ok()? != asm {
            return None;
        }
        self.rt.ts.ensure_layout(ty).ok()?;
        let td = self.rt.ts.ty(ty);
        if td.kind != TypeKind::Struct
            || td.obj.size.get() != u32::from(shape.len()) * 4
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
        let names: &[&str] = if shape == Shape::Matrix3x2 {
            &["M11", "M12", "M21", "M22", "M31", "M32"]
        } else if shape == Shape::Matrix4x4 {
            &[
                "M11", "M12", "M13", "M14", "M21", "M22", "M23", "M24",
                "M31", "M32", "M33", "M34", "M41", "M42", "M43", "M44",
            ]
        } else {
            &["X", "Y", "Z", "W"][..shape.len() as usize]
        };
        for (lane, name) in names.iter().enumerate() {
            let f = fields.next()?;
            if &*f.name != *name || f.store != Store::R4 || f.offset != lane as u32 * 4 {
                return None;
            }
        }
        fields.next().is_none().then_some(shape)
    }

    fn vector_param(&mut self, asm: AsmId, sig: &SigType) -> Option<Shape> {
        match sig {
            SigType::R4 => Some(Shape::Float),
            SigType::ValueType(_) | SigType::Type(_) => {
                let ty = self.rt.ts.type_of_sig(asm, sig).ok()?;
                self.vector_shape(ty)
            }
            _ => None,
        }
    }

    fn numerics_v11(&self, asm: AsmId) -> bool {
        let tables = self.rt.ts.universe.get(asm).metadata().tables();
        tables.row::<cildec::tables::AssemblyRow>(1).is_ok_and(|r| r.major_version == 11)
    }

    pub(super) fn vector_ctor(&mut self, m: MethodId, args: &[u8]) -> bool {
        let Some((_, shape)) = self.vector_method(m) else {
            return false;
        };
        let md = self.rt.ts.method(m);
        let (asm, sig) = (md.asm, md.sig().clone());
        if !sig.has_this || sig.ret != SigType::Void || args.len() != sig.params.len() + 1 {
            return false;
        }
        let Some(inputs) = sig.params.iter().map(|t| self.vector_param(asm, t)).collect::<Option<Vec<_>>>() else {
            return false;
        };
        if !shape.packed(&inputs) {
            return false;
        }
        if inputs.iter().all(|&s| s == Shape::Float) {
            for i in 0..shape.len() {
                self.vector_field(true, args[0], args[1 + i as usize % inputs.len()], i);
            }
        } else {
            // A direct .ctor call may modify the storage containing an input.
            // Preserve all source fields before writing through 'this'. For
            // newobj, 'this' and the arguments already live in the call window.
            let scratch = self.w.max(usize::from(*args.iter().max().unwrap()) + 1);
            let size: usize = inputs.iter().map(|s| usize::from(s.len())).sum();
            let end = scratch + size + if inputs == [Shape::Matrix3x2] { 2 } else { 0 };
            if end > MAX_FRAME {
                return false;
            }
            self.max_window = self.max_window.max(end - self.w);
            let mut r = scratch as u8;
            for (&s, &arg) in inputs.iter().zip(&args[1..]) {
                self.vector_input(s, r, arg);
                r += s.len();
            }
            let mut lanes = [0; 16];
            let dst = &mut lanes[..shape.len() as usize];
            self.packed_lanes(&inputs, scratch as u8, size as u8, r, dst);
            for (i, &lane) in dst.iter().enumerate() {
                self.vector_field(true, args[0], lane, i as u8);
            }
        }
        self.last_def = None;
        true
    }

    /// Share the lane mapping between constructors and static Create.
    fn packed_lanes(&mut self, args: &[Shape], first: u8, size: u8, tmp: u8, dst: &mut [u8]) {
        if args == [Shape::Matrix3x2] {
            // Matrix4x4 embeds the affine translation in row W, with
            // identity in the two coordinates absent from the source.
            self.load_number(tmp, Value::r4(0.0));
            self.load_number(tmp + 1, Value::r4(1.0));
            dst.fill(tmp);
            dst[10] = tmp + 1;
            dst[15] = tmp + 1;
            for (i, slot) in [0, 1, 4, 5, 12, 13].into_iter().enumerate() {
                dst[slot] = first + i as u8;
            }
        } else {
            for (i, slot) in dst.iter_mut().enumerate() {
                *slot = first + i as u8 % size;
            }
        }
    }

    fn vector_input(&mut self, shape: Shape, dst: u8, src: u8) {
        if shape == Shape::Float {
            self.mov(dst, src);
        } else {
            for lane in 0..shape.len() {
                self.vector_field(false, dst + lane, src, lane);
            }
        }
    }

    fn vector_field(&mut self, store: bool, a: u8, b: u8, lane: u8) {
        let op = if store { extops::STFLD } else { extops::LDFLD };
        let aux = field_aux(u32::from(lane) * 4, Store::R4, true).expect("small float vector");
        self.ext2(op, a, b, 0, aux);
    }

    pub(super) fn vector_intrinsic(&mut self, m: MethodId) -> Result<bool> {
        let Some((ty, shape)) = self.vector_method(m) else {
            return Ok(false);
        };
        let n = shape.len();
        let md = self.rt.ts.method(m);
        let instance = !md.is_static();
        let (asm, name) = (md.asm, md.name);
        if shape == Shape::Quaternion
            && matches!(name, "Normalize" | "Length" | "LengthSquared" | "Dot")
            && !self.numerics_v11(asm)
        {
            return Ok(false);
        }
        // A quaternion product is a Hamilton product, never a lane-wise
        // multiplication. In particular Divide, Lerp and Slerp cannot reuse
        // the vector operations below.
        if shape.matrix().is_some()
            || matches!(name, "Transform" | "TransformNormal" | "Create")
            || (shape == Shape::Quaternion && !matches!(name,
                "get_Zero" | "get_Identity" | "op_Addition" | "Add" | "op_Subtraction" |
                "Subtract" | "Negate" | "op_UnaryNegation" | "Length" | "LengthSquared" |
                "Normalize" | "Dot"))
        {
            return self.geometry(m, shape);
        }
        let sig = md.sig().clone();
        if !instance && sig.params.is_empty() {
            let unit = match name {
                "get_Zero" => None,
                "get_Identity" if shape == Shape::Quaternion => Some(3),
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
