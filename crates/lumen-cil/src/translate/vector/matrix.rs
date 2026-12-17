//! Scalarize the portable System.Numerics Matrix3x2 and Matrix4x4
//! implementation without changing the order of its single-precision sums.

use super::*;

#[derive(Clone, Copy)]
pub(super) enum Row {
    Position,
    Normal,
    Product(u8),
}

impl Translator<'_> {
    pub(super) fn matrix_property(&mut self, m: MethodId, matrix: Shape) -> Result<bool> {
        let md = self.rt.ts.method(m);
        let (asm, sig) = (md.asm, md.sig().clone());
        if matrix == Shape::Matrix3x2 && md.name == "GetDeterminant" {
            return self.determinant(m);
        }
        let Some((access, field)) = md.name.split_once('_') else { return Ok(false) };
        let Some((axes, stride)) = matrix.matrix() else { return Ok(false) };
        let row = if stride == 2 { Shape::Vector2 } else { Shape::Vector4 };
        let (first, shape) = match field {
            "Translation" => (axes * stride, if axes == 2 { Shape::Vector2 } else { Shape::Vector3 }),
            "X" => (0, row),
            "Y" => (stride, row),
            "Z" => (2 * stride, row),
            "W" if axes == 3 => (3 * stride, row),
            _ => return Ok(false),
        };
        let (write, arg) = match (access, sig.params.as_slice()) {
            ("get", []) => (false, &sig.ret),
            ("set", [arg]) if sig.ret == SigType::Void => (true, arg),
            _ => return Ok(false),
        };
        let Some(start) = self.stack.len().checked_sub(sig.arg_count()) else { return Ok(false) };
        let count = usize::from(shape.len());
        if self.stack[start].kind != Kind::Ptr
            || (write && self.stack[start + 1].kind != Kind::Val)
            || self.w + count > MAX_FRAME
            || self.vector_param(asm, arg) != Some(shape)
        {
            return Ok(false);
        }
        self.max_window = self.max_window.max(count);
        let w = self.w as u8;
        if write {
            let (_, value) = self.pop()?;
            let (_, this) = self.pop()?;
            self.vector_input(shape, w, value);
            for i in 0..shape.len() {
                self.vector_field(true, this, w + i, first + i);
            }
            // Translation writes only spatial components, preserving M44.
            self.last_def = None;
            Ok(true)
        } else {
            let ty = self.rt.ts.type_of_sig(asm, arg)?;
            let (_, this) = self.pop()?;
            for i in 0..shape.len() {
                self.vector_field(false, w + i, this, first + i);
            }
            self.vector_result(ty, &[w, w + 1, w + 2, w + 3][..count])
        }
    }

    /// Evaluate a*d - c*b in the same order as Matrix3x2.Impl. Both
    /// GetDeterminant and Invert use this expression.
    fn affine_determinant(&mut self, w: u8, det: u8, scratch: u8) {
        self.abc(Op::MulF32, det, w, w + 3);
        self.abc(Op::MulF32, scratch, w + 2, w + 1);
        self.abc(Op::SubF32, det, det, scratch);
    }

    fn determinant(&mut self, m: MethodId) -> Result<bool> {
        let md = self.rt.ts.method(m);
        if !self.numerics_v11(md.asm) || !md.sig().params.is_empty() || md.sig().ret != SigType::R4
            || self.stack.last().is_none_or(|e| e.kind != Kind::Ptr) || self.w + 5 > MAX_FRAME
        {
            return Ok(false);
        }
        let (_, this) = self.pop()?;
        self.max_window = self.max_window.max(5);
        let w = self.w as u8;
        for i in 0..4 {
            self.vector_field(false, w + i, this, i);
        }
        let dst = self.push_slot(Kind::R4)?;
        self.affine_determinant(w, dst, w + 4);
        Ok(true)
    }

    pub(super) fn invert_affine(&mut self, m: MethodId) -> Result<bool> {
        let md = self.rt.ts.method(m);
        let (asm, sig, ty) = (md.asm, md.sig().clone(), md.owner);
        let [mat, SigType::ByRef(dst)] = sig.params.as_slice() else { return Ok(false) };
        let Some(start) = self.stack.len().checked_sub(2) else { return Ok(false) };
        if !self.numerics_v11(asm) || sig.ret != SigType::Bool
            || self.stack[start].kind != Kind::Val || self.stack[start + 1].kind != Kind::Ptr
            || self.rt.ts.type_of_sig(asm, mat).ok() != Some(ty)
            || self.rt.ts.type_of_sig(asm, dst).ok() != Some(ty)
            || self.w + 10 > MAX_FRAME
        {
            return Ok(false);
        }

        // Snapshot all six input values before any store, including when
        // the out argument points back into the original matrix.
        self.max_window = self.max_window.max(10);
        let w = self.w as u8;
        let (det, tmp, result, status) = (w + 6, w + 7, w + 8, w + 9);
        let (_, target) = self.pop()?;
        let (_, source) = self.pop()?;
        self.vector_input(Shape::Matrix3x2, w, source);
        self.affine_determinant(w, det, tmp);
        // Single.Epsilon is the smallest positive subnormal. Both signed
        // zeros are singular and an unordered determinant takes the other path.
        self.load_number(tmp, Value::r4(0.0));
        let singular = self.b.cmp_jump(Op::JumpIfEq, det, tmp, false);
        self.load_number(tmp, Value::r4(1.0));
        self.abc(Op::DivF32, det, tmp, det);
        for (i, src, negative) in [(0, 3, false), (1, 1, true), (2, 2, true), (3, 0, false)] {
            let input = if negative {
                self.vector_unary(AOp::Neg, tmp, w + src);
                tmp
            } else {
                w + src
            };
            self.abc(Op::MulF32, result, input, det);
            self.vector_field(true, target, result, i);
        }
        for (i, a, b, c, d) in [(4, 2, 5, 4, 3), (5, 4, 1, 0, 5)] {
            self.abc(Op::MulF32, result, w + a, w + b);
            self.abc(Op::MulF32, tmp, w + c, w + d);
            self.abc(Op::SubF32, result, result, tmp);
            self.abc(Op::MulF32, result, result, det);
            self.vector_field(true, target, result, i);
        }
        self.load_number(status, Value::i4(1));
        let done = self.b.jump(Op::Jump, 0);
        self.b.here(singular).map_err(|e| e.to_string())?;
        // System.Single.NaN uses the negative quiet NaN pattern.
        self.load_number(tmp, Value::r4(f32::from_bits(0xffc0_0000)));
        for i in 0..6 {
            self.vector_field(true, target, tmp, i);
        }
        self.load_number(status, Value::i4(0));
        self.b.here(done).map_err(|e| e.to_string())?;
        self.last_def = None;
        let dst = self.push_slot(Kind::I4)?;
        self.mov(dst, status);
        Ok(true)
    }

    pub(super) fn transform_row(
        &mut self,
        v: u8,
        matrix: u8,
        out: u8,
        tmp: u8,
        (dim, width, stride): (u8, u8, u8),
        op: Row,
    ) {
        // Matrix3x2 operator* writes explicit left * right sums. The
        // vector transforms (including Matrix4x4's rows) spell the product
        // as matrix * component and add subsequent products on the left.
        let affine_product = stride == 2 && matches!(op, Row::Product(_));
        for row in 0..dim {
            let r = if row == 0 { out } else { tmp };
            for i in 0..width {
                let (x, y) = (v + row, matrix + row * stride + i);
                let (a, b) = if affine_product { (x, y) } else { (y, x) };
                self.abc(Op::MulF32, r + i, a, b);
            }
            if row > 0 {
                for i in 0..width {
                    let (a, b) = if affine_product { (out, tmp) } else { (tmp, out) };
                    self.abc(Op::AddF32, out + i, a + i, b + i);
                }
            }
        }
        // Never mix translation into a normal or the basis rows of an
        // affine product, even if a translation component is non-finite.
        let translation = match op {
            Row::Position if stride == 2 => Some(4),
            Row::Position if dim < 4 => Some(12),
            Row::Product(2) if stride == 2 => Some(4),
            _ => None,
        };
        if let Some(offset) = translation {
            for i in 0..width {
                self.abc(Op::AddF32, out + i, out + i, matrix + offset + i);
            }
        }
    }

    pub(super) fn rotation_matrix(&mut self, q: u8, out: u8, tmp: u8, dst: &mut [u8]) {
        // Matrix4x4.Impl.CreateFromQuaternion computes these products once,
        // then doubles the *sum*, including on the diagonal. Doubling a
        // quaternion component first would change rounding and overflow.
        let (x, y, z, w) = (q, q + 1, q + 2, q + 3);
        let (xx, yy, zz) = (tmp, tmp + 1, tmp + 2);
        let (xy, wz, xz, wy, yz, wx) = (tmp + 3, tmp + 4, tmp + 5, tmp + 6, tmp + 7, tmp + 8);
        for (r, a, b) in [
            (xx, x, x), (yy, y, y), (zz, z, z),
            (xy, x, y), (wz, z, w), (xz, z, x), (wy, y, w), (yz, y, z), (wx, x, w),
        ] {
            self.abc(Op::MulF32, r, a, b);
        }
        let (zero, one, two) = (out + 3, tmp + 9, tmp + 10);
        self.load_number(zero, Value::r4(0.0));
        self.load_number(one, Value::r4(1.0));
        self.load_number(two, Value::r4(2.0));
        for (i, a, b) in [(0, yy, zz), (5, zz, xx), (10, yy, xx)] {
            self.abc(Op::AddF32, out + i, a, b);
            self.abc(Op::MulF32, out + i, two, out + i);
            self.abc(Op::SubF32, out + i, one, out + i);
        }
        for (plus, minus, a, b) in [(1, 4, xy, wz), (8, 2, xz, wy), (6, 9, yz, wx)] {
            self.abc(Op::AddF32, out + plus, a, b);
            self.abc(Op::SubF32, out + minus, a, b);
            self.abc(Op::MulF32, out + plus, two, out + plus);
            self.abc(Op::MulF32, out + minus, two, out + minus);
        }
        for i in [3, 7, 11, 12, 13, 14] {
            dst[i] = zero;
        }
        dst[15] = one;
    }

    pub(super) fn rotate_matrix(&mut self, matrix: u8, out: u8, tmp: u8, dst: &mut [u8]) {
        // Matrix4x4.Transform is *not* Multiply(matrix, CreateFromQuaternion(q)).
        // It doubles the rotation components first, subtracts each diagonal
        // term separately, and leaves each row's W untouched.
        let q = matrix + 16;
        let (x, y, z, w) = (q, q + 1, q + 2, q + 3);
        let (x2, y2, z2) = (out, out + 1, out + 2);
        for i in 0..3 {
            self.abc(Op::AddF32, out + i, q + i, q + i);
        }
        let (wx, wy, wz) = (out + 3, out + 4, out + 5);
        let (xx, xy, xz, yy, yz, zz) = (out + 6, out + 7, out + 8, out + 9, out + 10, out + 11);
        for (r, a, b) in [
            (wx, w, x2), (wy, w, y2), (wz, w, z2),
            (xx, x, x2), (xy, x, y2), (xz, x, z2),
            (yy, y, y2), (yz, y, z2), (zz, z, z2),
        ] {
            self.abc(Op::MulF32, r, a, b);
        }
        let one = out + 12;
        self.load_number(one, Value::r4(1.0));
        for (i, a, b) in [(0, yy, zz), (4, xx, zz), (8, xx, yy)] {
            self.abc(Op::SubF32, tmp + i, one, a);
            self.abc(Op::SubF32, tmp + i, tmp + i, b);
        }
        for (plus, minus, a, b) in [(1, 3, xy, wz), (6, 2, xz, wy), (5, 7, yz, wx)] {
            self.abc(Op::AddF32, tmp + plus, a, b);
            self.abc(Op::SubF32, tmp + minus, a, b);
        }
        // All nine coefficients are now in tmp. Reuse out for the result.
        for row in [0, 4, 8, 12] {
            for col in 0..3 {
                let r = out + row + col;
                self.abc(Op::MulF32, r, matrix + row, tmp + col);
                for k in 1..3 {
                    self.abc(Op::MulF32, tmp + 9, matrix + row + k, tmp + 3 * k + col);
                    self.abc(Op::AddF32, r, r, tmp + 9);
                }
            }
            dst[row as usize + 3] = matrix + row + 3;
        }
    }
}
