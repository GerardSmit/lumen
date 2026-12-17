//! Exact signatures for operations on more than one kind of float aggregate.
//! Inputs are flattened into a private part of the call window. The result is
//! an ordinary value-type temporary, so normal promotion and escape rules apply.

use super::*;
use super::matrix::Row;
use super::quaternion::BlendRule;
use Shape::*;

#[derive(Clone, Copy)]
enum Geometry {
    Create,
    Conjugate,
    Hamilton { reverse: bool },
    Inverse,
    Divide,
    Blend(BlendRule),
    Rotate,
    RotateMatrix,
    Transform { normal: bool },
    Product,
    Scale,
    AddOrSub(Op),
    Negate,
    Lerp,
    Transpose,
    Identity,
    Translation,
    Scaling,
    Rotation,
}

impl Geometry {
    fn select(t: &Translator<'_>, m: MethodId, shape: Shape, args: &[Shape]) -> Option<Self> {
        let name = t.rt.ts.method(m).name;
        let op = match (shape, name, args) {
            (_, "Create", args) if shape.packed(args) => Self::Create,
            (Quaternion, "Conjugate", [Quaternion]) => Self::Conjugate,
            (Quaternion, "op_Multiply" | "Multiply", [Quaternion, Quaternion]) => Self::Hamilton { reverse: false },
            (Quaternion, "Concatenate", [Quaternion, Quaternion]) => Self::Hamilton { reverse: true },
            (Quaternion, "Inverse", [Quaternion]) => Self::Inverse,
            (Quaternion, "op_Division" | "Divide", [Quaternion, Quaternion]) => Self::Divide,
            (Quaternion, "Lerp", [Quaternion, Quaternion, Float]) => Self::Blend(t.blend_rule(m)?),
            (Vector2, "Transform", [Vector2, Quaternion])
            | (Vector3, "Transform", [Vector3, Quaternion])
            | (Vector4, "Transform", [Vector2 | Vector3 | Vector4, Quaternion]) => Self::Rotate,
            (Matrix4x4, "Transform", [Matrix4x4, Quaternion]) => Self::RotateMatrix,
            (Vector2, "Transform" | "TransformNormal", [Vector2, Matrix3x2 | Matrix4x4])
            | (Vector3, "Transform" | "TransformNormal", [Vector3, Matrix4x4])
            | (Vector4, "Transform", [Vector2 | Vector3 | Vector4, Matrix4x4]) => {
                Self::Transform { normal: name == "TransformNormal" }
            }
            (Quaternion, "op_Multiply" | "Multiply", [Quaternion, Float]) => Self::Scale,
            (Matrix3x2 | Matrix4x4, name, args) if args.first() == Some(&shape) => match (name, &args[1..]) {
                ("op_Multiply" | "Multiply", [right]) if *right == shape => Self::Product,
                ("op_Multiply" | "Multiply", [Float]) => Self::Scale,
                ("op_Addition" | "Add", [right]) if *right == shape => Self::AddOrSub(Op::AddF32),
                ("op_Subtraction" | "Subtract", [right]) if *right == shape => Self::AddOrSub(Op::SubF32),
                ("op_UnaryNegation" | "Negate", []) => Self::Negate,
                ("Lerp", [right, Float]) if *right == shape => Self::Lerp,
                ("Transpose", []) if shape == Matrix4x4 => Self::Transpose,
                _ => return None,
            },
            (Matrix3x2 | Matrix4x4, "get_Identity", []) => Self::Identity,
            (Matrix3x2, "CreateTranslation", [Vector2] | [Float, Float]) => Self::Translation,
            (Matrix3x2, "CreateScale", [Float | Vector2] | [Float | Vector2, Vector2]
                | [Float, Float] | [Float, Float, Vector2]) => Self::Scaling,
            (Matrix4x4, "CreateTranslation", [Vector3] | [Float, Float, Float]) => Self::Translation,
            (Matrix4x4, "CreateScale", [Float | Vector3] | [Float | Vector3, Vector3]
                | [Float, Float, Float] | [Float, Float, Float, Vector3]) => Self::Scaling,
            (Matrix4x4, "CreateFromQuaternion", [Quaternion]) => Self::Rotation,
            _ => return None,
        };
        Some(op)
    }

    // Number of additional registers after the inputs and output. A rotation
    // computes all four coordinates even if only two or three are returned.
    fn scratch(self) -> usize {
        match self {
            Self::Transpose | Self::Scale | Self::AddOrSub(_) | Self::Negate => 0,
            Self::Create | Self::Identity | Self::Translation | Self::Conjugate | Self::Lerp => 2,
            Self::Scaling => 3,
            Self::Transform { .. } | Self::Product | Self::Blend(_) => 4,
            Self::Hamilton { .. } | Self::Inverse => 6,
            Self::Divide | Self::RotateMatrix => 10,
            Self::Rotation => 11,
            Self::Rotate => 14,
        }
    }
}

impl Translator<'_> {
    pub(super) fn geometry(&mut self, m: MethodId, shape: Shape) -> Result<bool> {
        let md = self.rt.ts.method(m);
        let (asm, ty, sig) = (md.asm, md.owner, md.sig().clone());
        if sig.has_this {
            return if shape.matrix().is_some() { self.matrix_property(m, shape) } else { Ok(false) };
        }
        if shape == Matrix3x2 && md.name == "Invert" {
            return self.invert_affine(m);
        }
        if sig.params.len() > 16 || self.rt.ts.type_of_sig(asm, &sig.ret).ok() != Some(ty) {
            return Ok(false);
        }
        let Some(start) = self.stack.len().checked_sub(sig.params.len()) else { return Ok(false) };
        let mut params = [Float; 16];
        let args = &mut params[..sig.params.len()];
        for (i, t) in sig.params.iter().enumerate() {
            let Some(p) = self.vector_param(asm, t) else { return Ok(false) };
            let kind = if p == Float { Kind::R4 } else { Kind::Val };
            if self.stack[start + i].kind != kind {
                return Ok(false);
            }
            args[i] = p;
        }
        let Some(op) = Geometry::select(self, m, shape, args) else { return Ok(false) };
        // The implementation of Transform and quaternion arithmetic has
        // changed across CoreLib releases. Only inline the arithmetic order
        // known from the .NET 11 sources for these operations.
        if matches!(op, Geometry::Hamilton { .. } | Geometry::Conjugate | Geometry::Rotate | Geometry::Inverse
            | Geometry::Divide | Geometry::Blend(_) | Geometry::Transform { .. }
            | Geometry::Product | Geometry::Rotation | Geometry::RotateMatrix | Geometry::Lerp)
            && !self.numerics_v11(asm)
        {
            return Ok(false);
        }
        let n = shape.len();
        let inputs = args.iter().map(|s| usize::from(s.len())).sum::<usize>();
        let width = if matches!(op, Geometry::Rotate) { 4 } else { n };
        let needed = inputs + usize::from(width) + op.scratch();
        if self.w + needed > MAX_FRAME {
            return Ok(false);
        }
        self.max_window = self.max_window.max(needed);
        let w = self.w as u8;
        let out = w + inputs as u8;
        let mut cursor = out;
        for &s in args.iter().rev() {
            let (_, base) = self.pop()?;
            cursor -= s.len();
            self.vector_input(s, cursor, base);
        }
        let tmp = out + width;
        let mut lanes = [0; 16];
        let dst = &mut lanes[..usize::from(n)];
        for i in 0..n {
            dst[i as usize] = out + i;
        }
        match op {
            Geometry::Create => self.packed_lanes(args, w, inputs as u8, tmp, dst),
            Geometry::Conjugate => self.conjugate(w, out, tmp),
            Geometry::Hamilton { reverse } => {
                let (left, right) = if reverse { (w + 4, w) } else { (w, w + 4) };
                self.hamilton(left, right, out, tmp);
            }
            Geometry::Inverse => self.inverse_quaternion(w, out, tmp)?,
            Geometry::Divide => {
                self.inverse_quaternion(w + 4, tmp + 6, tmp)?;
                self.hamilton(w, tmp + 6, out, tmp);
            }
            Geometry::Blend(rule) => self.blend_quaternion(w, w + 4, out, tmp, rule)?,
            Geometry::Rotate => self.rotate_vector(w, args[0].len(), out, tmp),
            Geometry::RotateMatrix => self.rotate_matrix(w, out, tmp, dst),
            Geometry::Transform { normal } => {
                let dim = args[0].len();
                let (_, stride) = args[1].matrix().expect("verified transform matrix");
                let op = if normal { Row::Normal } else { Row::Position };
                self.transform_row(w, w + dim, out, tmp, (dim, n, stride), op);
            }
            Geometry::Product => {
                let (axes, stride) = shape.matrix().expect("verified matrix product");
                for row in 0..=axes {
                    let offset = stride * row;
                    self.transform_row(w + offset, w + n, out + offset, tmp, (stride, stride, stride), Row::Product(row));
                }
            }
            Geometry::Scale | Geometry::AddOrSub(_) | Geometry::Negate | Geometry::Lerp => {
                if matches!(op, Geometry::Lerp) {
                    self.load_number(tmp, Value::r4(1.0));
                    self.abc(Op::SubF32, tmp, tmp, w + n * 2);
                }
                for i in 0..n {
                    match op {
                        Geometry::Scale => self.abc(Op::MulF32, out + i, w + i, w + n),
                        Geometry::AddOrSub(op) => self.abc(op, out + i, w + i, w + n + i),
                        Geometry::Negate => self.vector_unary(AOp::Neg, out + i, w + i),
                        Geometry::Lerp => {
                            self.abc(Op::MulF32, out + i, w + i, tmp);
                            self.abc(Op::MulF32, tmp + 1, w + n + i, w + n * 2);
                            self.abc(Op::AddF32, out + i, out + i, tmp + 1);
                        }
                        _ => unreachable!(),
                    }
                }
            }
            Geometry::Transpose => {
                for i in 0..16 {
                    dst[i as usize] = w + (i % 4) * 4 + i / 4;
                }
            }
            Geometry::Identity | Geometry::Translation | Geometry::Scaling => {
                self.load_number(tmp, Value::r4(0.0));
                self.load_number(tmp + 1, Value::r4(1.0));
                dst.fill(tmp);
                let (axes, stride) = shape.matrix().expect("verified matrix constructor");
                let translation = axes * stride;
                for i in 0..stride {
                    dst[((stride + 1) * i) as usize] = tmp + 1;
                }
                if matches!(op, Geometry::Translation) {
                    for i in 0..axes {
                        dst[(translation + i) as usize] = w + i;
                    }
                } else if matches!(op, Geometry::Scaling) {
                    let scales = if matches!(args, [Float] | [Float, Vector2 | Vector3]) { 1 } else { axes };
                    for i in 0..axes {
                        let scale = w + i % scales;
                        dst[((stride + 1) * i) as usize] = scale;
                        if inputs > usize::from(scales) {
                            self.abc(Op::SubF32, tmp + 2, tmp + 1, scale);
                            self.abc(Op::MulF32, out + i, w + scales + i, tmp + 2);
                            dst[(translation + i) as usize] = out + i;
                        }
                    }
                }
            }
            Geometry::Rotation => self.rotation_matrix(w, out, tmp, dst),
        }
        self.vector_result(ty, dst)
    }

    pub(super) fn vector_result(&mut self, ty: TypeId, lanes: &[u8]) -> Result<bool> {
        let dst = self.push_temp(ty)?;
        self.ext2(extops::ZERO, dst, 0, 0, ty.0);
        for (i, &r) in lanes.iter().enumerate() {
            self.vector_field(true, dst, r, i as u8);
        }
        self.last_def = None;
        Ok(true)
    }
}
