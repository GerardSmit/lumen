use super::*;

impl Lower<'_> {
    pub(super) unsafe fn lanes(&self, lane: Lane) -> Ty {
        (self.api.LLVMVectorType)(self.ty(lane.ty()), lane.count().into())
    }

    pub(super) unsafe fn splat(&self, lane: Lane, arg: Val) -> Val {
        let undef = (self.api.LLVMGetUndef)(self.lanes(lane));
        let first = (self.api.LLVMBuildInsertElement)(self.b, undef, arg, self.iconst(32, 0), ANON);
        let mask =
            (self.api.LLVMConstNull)((self.api.LLVMVectorType)(self.int(32), lane.count().into()));
        let lanes = (self.api.LLVMBuildShuffleVector)(self.b, first, undef, mask, ANON);
        self.cast(op::BITCAST, lanes, self.ty(Type::V128))
    }

    pub(super) unsafe fn vector(&self, op: VectorOp, a: Val, b: Val) -> Val {
        use VectorOp::*;
        let lane = op.lane().unwrap_or(Lane::I32);
        let ty = self.lanes(lane);
        let a = self.cast(op::BITCAST, a, ty);
        let b = self.cast(op::BITCAST, b, ty);
        let result = match op {
            And => self.bin(op::AND, a, b),
            AndNot => self.bin(
                op::AND,
                a,
                self.bin(op::XOR, b, (self.api.LLVMConstAllOnes)(ty)),
            ),
            Or => self.bin(op::OR, a, b),
            Xor => self.bin(op::XOR, a, b),
            I32x4Add => self.bin(op::ADD, a, b),
            I32x4Sub => self.bin(op::SUB, a, b),
            I32x4Mul => self.bin(op::MUL, a, b),
            I32x4Min => self.intrinsic("llvm.smin", &mut [ty], &mut [a, b]),
            I32x4Max => self.intrinsic("llvm.smax", &mut [ty], &mut [a, b]),
            F32x4Add | F64x2Add => self.bin(op::FADD, a, b),
            F32x4Sub | F64x2Sub => self.bin(op::FSUB, a, b),
            F32x4Mul | F64x2Mul => self.bin(op::FMUL, a, b),
            F32x4Div | F64x2Div => self.bin(op::FDIV, a, b),
            F32x4Min | F64x2Min => self.intrinsic("llvm.minimum", &mut [ty], &mut [a, b]),
            F32x4Max | F64x2Max => self.intrinsic("llvm.maximum", &mut [ty], &mut [a, b]),
            I32x4Eq | I32x4Lt | F32x4Eq | F32x4Lt | F64x2Eq | F64x2Lt => {
                let pred = match op {
                    I32x4Eq => self.icmp(IntCC::Eq, a, b),
                    I32x4Lt => self.icmp(IntCC::Slt, a, b),
                    F32x4Eq | F64x2Eq => self.fcmp(FloatCC::Eq, a, b),
                    _ => self.fcmp(FloatCC::Lt, a, b),
                };
                let mask =
                    (self.api.LLVMVectorType)(self.int(lane.ty().bits()), lane.count().into());
                self.cast(op::SEXT, pred, mask)
            }
        };
        self.cast(op::BITCAST, result, self.ty(Type::V128))
    }
}
