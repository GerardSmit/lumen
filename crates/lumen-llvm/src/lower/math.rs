use super::*;

impl Lower<'_> {
    pub(super) unsafe fn bin(&self, opcode: u32, a: Val, b: Val) -> Val {
        (self.api.LLVMBuildBinOp)(self.b, opcode, a, b, ANON)
    }

    pub(super) unsafe fn icmp(&self, cc: IntCC, a: Val, b: Val) -> Val {
        // LLVMIntPredicate (llvm-c/Core.h).
        let predicate = match cc {
            IntCC::Eq => 32,
            IntCC::Ne => 33,
            IntCC::Ugt => 34,
            IntCC::Uge => 35,
            IntCC::Ult => 36,
            IntCC::Ule => 37,
            IntCC::Sgt => 38,
            IntCC::Sge => 39,
            IntCC::Slt => 40,
            IntCC::Sle => 41,
        };
        (self.api.LLVMBuildICmp)(self.b, predicate, a, b, ANON)
    }

    pub(super) unsafe fn fcmp(&self, cc: FloatCC, a: Val, b: Val) -> Val {
        // LLVMRealPredicate. Only Ne is true for unordered operands.
        let predicate = match cc {
            FloatCC::Eq => 1,
            FloatCC::Gt => 2,
            FloatCC::Ge => 3,
            FloatCC::Lt => 4,
            FloatCC::Le => 5,
            FloatCC::Ne => 14,
        };
        (self.api.LLVMBuildFCmp)(self.b, predicate, a, b, ANON)
    }

    pub(super) unsafe fn unary(&self, op: UnaryOp, arg: Value) -> Val {
        use UnaryOp::*;
        let a = self.v(arg);
        let ty = self.ty(self.f.value_type(arg));
        let name = match op {
            Clz | Ctz => {
                let name = if op == Clz { "llvm.ctlz" } else { "llvm.cttz" };
                return self.intrinsic(name, &mut [ty], &mut [a, self.iconst(1, 0)]);
            }
            Popcnt => "llvm.ctpop",
            Eqz => {
                let zero = (self.api.LLVMConstNull)(ty);
                return self.cast(op::ZEXT, self.icmp(IntCC::Eq, a, zero), self.int(32));
            }
            Sext8 | Sext16 | Sext32 => {
                let bits = if op == Sext8 {
                    8
                } else if op == Sext16 {
                    16
                } else {
                    32
                };
                return self.cast(op::SEXT, self.cast(op::TRUNC, a, self.int(bits)), ty);
            }
            Fneg => return (self.api.LLVMBuildFNeg)(self.b, a, ANON),
            Fabs => "llvm.fabs",
            Sqrt => "llvm.sqrt",
            Ceil => "llvm.ceil",
            Floor => "llvm.floor",
            Trunc => "llvm.trunc",
            Nearest => "llvm.roundeven",
        };
        self.intrinsic(name, &mut [ty], &mut [a])
    }

    pub(super) unsafe fn binary(&self, op: BinaryOp, t: Type, a: Val, b: Val) -> Val {
        use BinaryOp::*;
        let bits = t.bits();
        let opcode = match op {
            Iadd => op::ADD,
            Isub => op::SUB,
            Imul => op::MUL,
            Sdiv => op::SDIV,
            Udiv => op::UDIV,
            Urem => op::UREM,
            Srem => {
                // LLVM srem is poison for MIN % -1. Every remainder by -1 is 0.
                let minus_one = self.icmp(IntCC::Eq, b, self.iconst(bits, u64::MAX));
                let safe =
                    (self.api.LLVMBuildSelect)(self.b, minus_one, self.iconst(bits, 1), b, ANON);
                return self.bin(op::SREM, a, safe);
            }
            Band => op::AND,
            Bor => op::OR,
            Bxor => op::XOR,
            Ishl | Ushr | Sshr => {
                let shift = if op == Ishl {
                    op::SHL
                } else if op == Ushr {
                    op::LSHR
                } else {
                    op::ASHR
                };
                let n = self.bin(op::AND, b, self.iconst(bits, u64::from(bits - 1)));
                return self.bin(shift, a, n);
            }
            Rotl | Rotr => {
                let name = if op == Rotl { "llvm.fshl" } else { "llvm.fshr" };
                return self.intrinsic(name, &mut [self.ty(t)], &mut [a, a, b]);
            }
            Fadd => op::FADD,
            Fsub => op::FSUB,
            Fmul => op::FMUL,
            Fdiv => op::FDIV,
            Fmin | Fmax | Fcopysign => {
                let name = if op == Fmin {
                    "llvm.minimum"
                } else if op == Fmax {
                    "llvm.maximum"
                } else {
                    "llvm.copysign"
                };
                return self.intrinsic(name, &mut [self.ty(t)], &mut [a, b]);
            }
        };
        self.bin(opcode, a, b)
    }

    pub(super) unsafe fn convert(&self, op: ConvOp, arg: Value, to: Type) -> Val {
        use ConvOp::*;
        let a = self.v(arg);
        let dest = self.ty(to);
        let opcode = match op {
            Wrap => op::TRUNC,
            Sext => op::SEXT,
            Uext => op::ZEXT,
            FromSint => op::SITOFP,
            FromUint => op::UITOFP,
            ToSint => op::FPTOSI,
            ToUint => op::FPTOUI,
            ToSintSat | ToSintAny | ToSintWhole | ToUintSat => {
                let name = if op != ToUintSat {
                    "llvm.fptosi.sat"
                } else {
                    "llvm.fptoui.sat"
                };
                return self.intrinsic(
                    name,
                    &mut [dest, self.ty(self.f.value_type(arg))],
                    &mut [a],
                );
            }
            ToInt32Modulo => {
                if let Some(integer) = self.f.i32_roundtrip(arg, op) {
                    return self.v(integer);
                }
                return self.js_int32(a);
            }
            Promote => op::FPEXT,
            Demote => op::FPTRUNC,
            Bitcast => op::BITCAST,
        };
        self.cast(opcode, a, dest)
    }

    // Truncate the significand modulo 2^32, without an out-of-range fptosi or
    // a libm dependency. Only exponents 0..=83 can have nonzero low integer
    // bits. The two selects discard any out-of-width (poison) shift results.
    unsafe fn js_int32(&self, a: Val) -> Val {
        let c = |n| self.iconst(64, n);
        let select = |cond, yes, no| (self.api.LLVMBuildSelect)(self.b, cond, yes, no, ANON);
        let bits = self.cast(op::BITCAST, a, self.int(64));
        let exp = self.bin(op::AND, self.bin(op::LSHR, bits, c(52)), c(2047));
        let sig = self.bin(
            op::OR,
            self.bin(op::AND, bits, c((1 << 52) - 1)),
            c(1 << 52),
        );
        let split = c(1023 + 52);
        let left = self.bin(op::SHL, sig, self.bin(op::SUB, exp, split));
        let right = self.bin(op::LSHR, sig, self.bin(op::SUB, split, exp));
        let abs = select(self.icmp(IntCC::Ult, exp, split), right, left);
        let valid = self.icmp(IntCC::Ult, self.bin(op::SUB, exp, c(1023)), c(84));
        let number = select(valid, abs, c(0));
        let signed = select(
            self.icmp(IntCC::Slt, bits, c(0)),
            self.bin(op::SUB, c(0), number),
            number,
        );
        self.cast(op::TRUNC, signed, self.int(32))
    }
}
