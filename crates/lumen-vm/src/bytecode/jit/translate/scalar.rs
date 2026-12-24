//! Guarded conversions, arithmetic and comparisons on boxed scalars. Tag mismatches use the
//! original leaf, including its normal helper fallback.

use super::*;
use crate::bytecode::jit::{ExtLeaf, F32Op, IntOperand, IntWidth, MemWidth, ScalarOp};
use crate::bytecode::op::RegType;
use crate::bytecode::{F64Op, MathOp};

pub(in crate::bytecode::jit) fn bitcast_target(ty: RegType) -> RegType {
    match ty {
        RegType::I32 => RegType::F32,
        RegType::I64 => RegType::F64,
        RegType::F32 => RegType::I32,
        RegType::F64 => RegType::I64,
    }
}

/// IEEE minimum/maximum also preserve the first NaN's exact payload. A
/// platform min instruction may quiet a signaling NaN or choose the second
/// operand on ties. Use the original bits for both zeros and unordered pairs.
pub(in crate::bytecode::jit) fn scalar_math<U, B>(
    fb: &mut FunctionBuilder<'_>, op: &MathOp<U, B>, x: V, y: V,
) -> Option<V> {
    let minimum = match op {
        MathOp::Min => true,
        MathOp::Max => false,
        _ => return math_inline(fb, op, x, y),
    };
    let ty = fb.func.value_type(x);
    let bits = if ty == Type::F32 { Type::I32 } else { Type::I64 };
    let a = fb.convert(ConvOp::Bitcast, bits, x);
    let b = fb.convert(ConvOp::Bitcast, bits, y);
    let tied = fb.binary(if minimum { BinaryOp::Bor } else { BinaryOp::Band }, a, b);
    let tied = fb.convert(ConvOp::Bitcast, ty, tied);
    let take_x = fb.fcmp(if minimum { FloatCC::Lt } else { FloatCC::Gt }, x, y);
    let ordered = fb.select(take_x, x, y);
    let equal = fb.fcmp(FloatCC::Eq, x, y);
    let either = fb.select(equal, tied, ordered);
    let x_number = fb.fcmp(FloatCC::Eq, x, x);
    Some(fb.select(x_number, either, x))
}

pub(in crate::bytecode::jit) fn scalar_repr<L: Lang>(ty: RegType) -> Option<(u8, MemKind)> {
    Some(match ty {
        RegType::I32 => (L::JIT_I32?, MemKind::I32),
        RegType::I64 => (L::JIT?.int_tag?, MemKind::I64),
        RegType::F32 => (L::JIT_F32?, MemKind::F32),
        RegType::F64 => (L::JIT?.num_tag, MemKind::F64),
    })
}

pub(in crate::bytecode::jit) fn negate(fb: &mut FunctionBuilder<'_>, v: V) -> V {
    let ty = fb.func.value_type(v);
    if ty.is_float() {
        fb.unary(UnaryOp::Fneg, v)
    } else {
        let zero = fb.iconst(ty, 0);
        fb.binary(BinaryOp::Isub, zero, v)
    }
}

/// Negate the result of the comparison so unordered inputs stay observable.
pub(in crate::bytecode::jit) fn float_compare(fb: &mut FunctionBuilder<'_>, cmp: CmpOp, negate: bool, a: V, b: V) -> V {
    let result = fb.fcmp(fcc(cmp), a, b);
    if negate { fb.unary(UnaryOp::Eqz, result) } else { result }
}

pub(in crate::bytecode::jit) fn int_binary(op: I32Op) -> Option<BinaryOp> {
    Some(match op {
        I32Op::Add => BinaryOp::Iadd,
        I32Op::Sub => BinaryOp::Isub,
        I32Op::Mul => BinaryOp::Imul,
        I32Op::And => BinaryOp::Band,
        I32Op::Or => BinaryOp::Bor,
        I32Op::Xor => BinaryOp::Bxor,
        // Codegen defines shifts modulo the width of the result.
        I32Op::Shl => BinaryOp::Ishl,
        I32Op::Shr => BinaryOp::Sshr,
        I32Op::ShrUn => BinaryOp::Ushr,
        _ => return None,
    })
}

impl<L: Lang> Tr<'_, '_, L> {
    pub(super) fn scalar_leaf(
        &mut self,
        pc: usize,
        i: &Insn,
        writes: Option<(u8, u8)>,
        leaf: ExtLeaf,
        op: ScalarOp,
    ) -> Result<(), String> {
        let (Some(int), Some(float)) = (L::JIT_I32, L::JIT_F32) else {
            return self.ext_leaf_branch(pc, i, writes, leaf, None);
        };
        let (dst, x, y) = (i.a(), i.b(), i.c());
        let binary = match op {
            ScalarOp::Bitcast { .. } | ScalarOp::FloatConvert { .. } | ScalarOp::IsNaN { .. } | ScalarOp::Neg { .. }
            | ScalarOp::I32ToF32 { .. } | ScalarOp::F32ToI32 { .. } | ScalarOp::IntConvert { .. } => false,
            ScalarOp::F32 { op } => op.binary(),
            ScalarOp::F64 { op: F64Op::Call(_) | F64Op::Call2(_) | F64Op::Sin(_) | F64Op::Cos(_) } => {
                return self.ext_leaf_branch(pc, i, writes, leaf, None);
            }
            ScalarOp::F64 { op } => op.binary(),
            ScalarOp::F32Compare { .. } | ScalarOp::F64Compare { .. } | ScalarOp::HandleCompare { .. }
            | ScalarOp::IntCompare { .. } | ScalarOp::Int { .. } => true,
        };
        if writes != Some((dst as u8, 1)) || dst >= self.n() || x >= self.n()
            || (binary && (y >= self.n() || self.var(y).is_some()))
        {
            return self.ext_leaf_branch(pc, i, writes, leaf, None);
        }
        if let Some(var) = self.var(x) {
            // A double produced by arithmetic or ToNum can already be in
            // SSA. Read it before replacing the slot, including A == B.
            if matches!(op, ScalarOp::FloatConvert { to_double: false }) && self.kind(x) == Kind::Num {
                self.boxed(dst)?;
                let v = self.fb.use_var(var);
                let z = self.fb.convert(ConvOp::Demote, Type::F32, v);
                self.memory_result(dst as u8, float, MemKind::F32, z);
                self.keep_tags = true;
                return Ok(());
            }
            return self.ext_leaf_branch(pc, i, writes, leaf, None);
        }
        self.boxed(dst)?;
        let before = self.facts.clone();
        let miss = self.fb.create_block();
        let (tag, kind, z) = match op {
            ScalarOp::Neg { ty } => {
                let (tag, kind) = scalar_repr::<L>(ty).ok_or("unsupported scalar negation")?;
                let a = self.source(x, tag, kind, miss);
                (tag, kind, negate(&mut self.fb, a))
            }
            ScalarOp::Bitcast { from } => {
                let (input, mem) = scalar_repr::<L>(from).ok_or("unsupported bitcast source")?;
                let (tag, kind) = scalar_repr::<L>(bitcast_target(from)).ok_or("unsupported bitcast result")?;
                let v = self.source(x, input, mem, miss);
                (tag, kind, self.fb.convert(ConvOp::Bitcast, kind.ty(), v))
            }
            ScalarOp::FloatConvert { to_double } => {
                let (single, double) = ((float, MemKind::F32), (self.spec.num_tag, MemKind::F64));
                let (from, (tag, kind), cast) = if to_double {
                    (single, double, ConvOp::Promote)
                } else {
                    (double, single, ConvOp::Demote)
                };
                let z = if self.facts.tags[x] == Some(tag) {
                    self.source(x, tag, kind, miss)
                } else {
                    let v = self.source(x, from.0, from.1, miss);
                    self.fb.convert(cast, kind.ty(), v)
                };
                (tag, kind, z)
            }
            ScalarOp::IsNaN { double } => {
                let (tag, kind) = if double { (self.spec.num_tag, MemKind::F64) } else { (float, MemKind::F32) };
                let v = self.source(x, tag, kind, miss);
                (int, MemKind::I32, self.fb.fcmp(FloatCC::Ne, v, v))
            }
            ScalarOp::I32ToF32 { unsigned } => {
                let v = self.source(x, int, MemKind::I32, miss);
                let convert = if unsigned { ConvOp::FromUint } else { ConvOp::FromSint };
                (float, MemKind::F32, self.fb.convert(convert, Type::F32, v))
            }
            ScalarOp::F32ToI32 { unsigned } => {
                let v = self.source(x, float, MemKind::F32, miss);
                let convert = if unsigned { ConvOp::ToUintSat } else { ConvOp::ToSintSat };
                (int, MemKind::I32, self.fb.convert(convert, Type::I32, v))
            }
            ScalarOp::F32Compare { op: cmp, negate } | ScalarOp::F64Compare { op: cmp, negate } => {
                let (tag, kind) = if matches!(op, ScalarOp::F64Compare { .. }) {
                    (self.spec.num_tag, MemKind::F64)
                } else {
                    (float, MemKind::F32)
                };
                let a = self.source(x, tag, kind, miss);
                let b = self.source(y, tag, kind, miss);
                (int, MemKind::I32, float_compare(&mut self.fb, cmp, negate, a, b))
            }
            ScalarOp::F64 { op } => {
                let tag = self.spec.num_tag;
                let a = self.source(x, tag, MemKind::F64, miss);
                let b = if op.binary() { self.source(y, tag, MemKind::F64, miss) } else { a };
                (tag, MemKind::F64, scalar_math(&mut self.fb, &op, a, b).expect("inline math operation"))
            }
            ScalarOp::F32 { op } => {
                let a = self.source(x, float, MemKind::F32, miss);
                let b = if op.binary() { self.source(y, float, MemKind::F32, miss) } else { a };
                let z = match op {
                    F32Op::Call(f) | F32Op::Sin(f) | F32Op::Cos(f) => {
                        let bits = self.fb.convert(ConvOp::Bitcast, Type::I32, a);
                        let f = self.helper(f as usize, &[Type::I32], Some(Type::I32));
                        let z = self.fb.call_fn(f, &[bits])[0];
                        self.fb.convert(ConvOp::Bitcast, Type::F32, z)
                    }
                    F32Op::Call2(none) => match none {},
                    _ => scalar_math(&mut self.fb, &op, a, b).expect("an operation of its own"),
                };
                (float, MemKind::F32, z)
            }
            ScalarOp::HandleCompare { op, tags, nil } => {
                let a = self.handle(x, tags, nil, miss);
                let b = self.handle(y, tags, nil, miss);
                (int, MemKind::I32, self.fb.icmp(int_cc(op), a, b))
            }
            ScalarOp::IntCompare { op, x: kx, y: ky } => {
                let ty = match (Self::int_type(kx.width), Self::int_type(ky.width)) {
                    _ if kx.width == IntWidth::Pointer || ky.width == IntWidth::Pointer => PTR,
                    (Type::I32, Type::I32) => Type::I32,
                    _ => Type::I64,
                };
                let a = self.int_source(x, kx, ty, miss);
                let b = self.int_source(y, ky, ty, miss);
                (int, MemKind::I32, self.fb.icmp(int_cc(op), a, b))
            }
            ScalarOp::Int { op, x: kx, y: ky, to } => {
                let Some(bop) = int_binary(op) else { return self.ext_leaf_branch(pc, i, writes, leaf, None) };
                // Work in the result width, extending or reducing the shift count as needed.
                let ty = Self::int_type(to.width);
                let a = self.int_source(x, kx, ty, miss);
                let b = self.int_source(y, ky, ty, miss);
                let z = self.fb.binary(bop, a, b);
                let (kind, z) = int_result(&mut self.fb, z, to.width);
                (to.tag, kind, z)
            }
            ScalarOp::IntConvert { from, to } => {
                let a = self.int_source(x, from, Self::int_type(to.width), miss);
                let (kind, z) = int_result(&mut self.fb, a, to.width);
                (to.tag, kind, z)
            }
        };
        self.memory_result(dst as u8, tag, kind, z);
        self.memory_join(miss, pc + i.len as usize, before, |t| t.ext_slow(pc, i, writes, leaf))?;
        self.keep_tags = true;
        Ok(())
    }

    /// The handle in register `r`, or zero for `nil`.
    fn handle(&mut self, r: usize, tags: u64, nil: u8, miss: Block) -> V {
        let known = self.facts.tags[r];
        if known == Some(nil) {
            return self.ptrc(0);
        }
        let t = self.tag(r);
        let matches = self.in_mask(tags | 1 << nil, t);
        self.guard_or(matches, miss);
        let v = match self.held(r, PTR_MEM) {
            Some(v) => v,
            None => {
                let slots = self.slots();
                self.fb.load(PTR_MEM, slots, Self::roff(r) + PAYLOAD)
            }
        };
        if known.is_some() {
            return v;
        }
        let is_nil = self.is_tag(t, nil);
        let zero = self.ptrc(0);
        self.fb.select(is_nil, zero, v)
    }

    /// The type an integer of this width is computed in.
    fn int_type(w: IntWidth) -> Type {
        match w {
            IntWidth::I64 => Type::I64,
            IntWidth::Pointer => PTR,
            _ => Type::I32,
        }
    }

    /// Integer register `r` as `ty`: extended as its width says, or cut.
    fn int_source(&mut self, r: usize, from: IntOperand, ty: Type, miss: Block) -> V {
        let v = match from.width {
            IntWidth::Pointer => self.address(r, from.tag, from.integer, miss).0,
            IntWidth::I64 => self.source(r, from.tag, MemKind::I64, miss),
            _ => self.source(r, from.tag, MemKind::I32, miss),
        };
        int_cast(&mut self.fb, v, from.width, ty)
    }
}

pub(in crate::bytecode::jit) fn int_cast(fb: &mut FunctionBuilder<'_>, v: V, width: IntWidth, ty: Type) -> V {
    let op = match fb.func.value_type(v) {
        t if t == ty => return v,
        Type::I64 => ConvOp::Wrap,
        _ => match width {
            IntWidth::I8 | IntWidth::I16 | IntWidth::I32 => ConvOp::Sext,
            _ => ConvOp::Uext,
        },
    };
    fb.convert(op, ty, v)
}

/// The 64-bit integer `v` cut to `w` and extended again.
pub(in crate::bytecode::jit) fn narrow64(fb: &mut FunctionBuilder<'_>, v: V, w: IntWidth) -> V {
    if w == IntWidth::I64 || (w == IntWidth::Pointer && PTR == Type::I64) {
        return v;
    }
    let low = fb.convert(ConvOp::Wrap, Type::I32, v);
    let low = int_result(fb, low, w).1;
    int_cast(fb, low, w, Type::I64)
}

/// `v` narrowed to `w`, as a payload.
pub(in crate::bytecode::jit) fn int_result(fb: &mut FunctionBuilder<'_>, v: V, w: IntWidth) -> (MemKind, V) {
    match w {
        IntWidth::I8 => (MemKind::I32, fb.unary(UnaryOp::Sext8, v)),
        IntWidth::I16 => (MemKind::I32, fb.unary(UnaryOp::Sext16, v)),
        IntWidth::U8 | IntWidth::U16 => {
            let mask = fb.iconst(Type::I32, if w == IntWidth::U8 { 0xff } else { 0xffff });
            (MemKind::I32, fb.binary(BinaryOp::Band, v, mask))
        }
        IntWidth::I32 | IntWidth::U32 => (MemKind::I32, v),
        IntWidth::I64 => (MemKind::I64, v),
        IntWidth::Pointer => (super::memory::payload(MemWidth::Pointer), v),
    }
}
