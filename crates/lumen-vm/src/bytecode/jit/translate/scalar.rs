//! Guarded conversions and comparisons on boxed 32-bit scalars.
//! Tag mismatches use the original leaf, including its normal helper fallback.

use super::*;
use crate::bytecode::jit::{ExtLeaf, ScalarOp};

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
        let binary = matches!(op, ScalarOp::F32Compare { .. });
        if writes != Some((dst as u8, 1)) || dst >= self.n()
            || x >= self.n() || self.var(x).is_some()
            || (binary && (y >= self.n() || self.var(y).is_some()))
        {
            return self.ext_leaf_branch(pc, i, writes, leaf, None);
        }
        self.boxed(dst)?;
        let slow = self.fb.create_block();
        let join = self.fb.create_block();
        let expected = if matches!(op, ScalarOp::I32ToF32 { .. }) { int } else { float };
        let tx = self.tag(x);
        let mut valid = self.is_tag(tx, expected);
        if binary {
            let ty = self.tag(y);
            let second = self.is_tag(ty, float);
            valid = self.fb.binary(BinaryOp::Band, valid, second);
        }
        self.guard_or(valid, slow);
        let slots = self.slots();
        match op {
            ScalarOp::I32ToF32 { unsigned } => {
                let v = self.payload_i32(x);
                let convert = if unsigned { ConvOp::FromUint } else { ConvOp::FromSint };
                let z = self.fb.convert(convert, Type::F32, v);
                self.drop_reg(dst);
                self.fb.store(MemKind::F32, slots, z, Self::roff(dst) + PAYLOAD);
                self.store_tag(dst, float);
            }
            ScalarOp::F32ToI32 { unsigned } => {
                let v = self.fb.load(MemKind::F32, slots, Self::roff(x) + PAYLOAD);
                let convert = if unsigned { ConvOp::ToUintSat } else { ConvOp::ToSintSat };
                let z = self.fb.convert(convert, Type::I32, v);
                self.raw_i32(dst, z, int);
            }
            ScalarOp::F32Compare { op, negate } => {
                let a = self.fb.load(MemKind::F32, slots, Self::roff(x) + PAYLOAD);
                let b = self.fb.load(MemKind::F32, slots, Self::roff(y) + PAYLOAD);
                let mut z = self.fb.fcmp(fcc(op), a, b);
                if negate {
                    let one = self.i32c(1);
                    z = self.fb.binary(BinaryOp::Bxor, z, one);
                }
                self.raw_i32(dst, z, int);
            }
        }
        self.fb.jump(join, &[]);
        self.fb.switch_to_block(slow);
        self.fb.mark_cold();
        self.ext_leaf_branch(pc, i, writes, leaf, None)?;
        if !self.fb.is_filled() {
            self.fb.jump(join, &[]);
        }
        self.fb.switch_to_block(join);
        Ok(())
    }
}
