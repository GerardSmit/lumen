use super::*;

/// LLVMPreserveAllCallConv.
const PRESERVE_ALL: u32 = 15;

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
            UmulHigh => {
                let (twice, half) = (self.int(2 * bits), self.iconst(2 * bits, u64::from(bits)));
                let product = self.bin(op::MUL, self.cast(op::ZEXT, a, twice), self.cast(op::ZEXT, b, twice));
                return self.cast(op::TRUNC, self.bin(op::LSHR, product, half), self.ty(t));
            }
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
            Fmin | Fmax => return self.extreme(op == Fmin, self.ty(t), a, b),
            Fcopysign => return self.intrinsic("llvm.copysign", &mut [self.ty(t)], &mut [a, b]),
            Frem => unreachable!("expanded before"),
        };
        self.bin(opcode, a, b)
    }

    /// Whether the module is for a target whose triple starts with one of `archs`.
    unsafe fn targets(&self, archs: &[&str]) -> bool {
        let target = (self.api.LLVMGetTarget)(self.raw);
        !target.is_null() && archs.iter().any(|arch| std::ffi::CStr::from_ptr(target).to_bytes().starts_with(arch.as_bytes()))
    }

    /// The minimum or maximum of two numbers, or of two vectors of them: a NaN when either is, and -0 below 0.
    pub(super) unsafe fn extreme(&self, min: bool, ty: Ty, a: Val, b: Val) -> Val {
        if self.targets(&["x86_64", "aarch64", "arm64", "wasm"]) { return self.intrinsic(if min { "llvm.minimum" } else { "llvm.maximum" }, &mut [ty], &mut [a, b]); }
        // LLVM before 23 looks for -0 in the bits of a double as one integer after it has split all such integers
        // for a target with 32-bit registers. A module without a target can end up on one.
        let zero = (self.api.LLVMConstNull)(ty);
        let beyond = self.fcmp(if min { FloatCC::Lt } else { FloatCC::Gt }, a, b);
        let picked = (self.api.LLVMBuildSelect)(self.b, beyond, a, b, ANON);
        // What is left is two zeros or a NaN in `a`, and a sum gives the right one of either.
        let sum = if min {
            let negated = (self.api.LLVMBuildFNeg)(self.b, a, ANON);
            (self.api.LLVMBuildFNeg)(self.b, self.bin(op::FSUB, negated, b), ANON)
        } else {
            self.bin(op::FADD, a, b)
        };
        // LLVMRealPredicate: ordered and not equal.
        const ONE: std::ffi::c_uint = 6;
        let apart = (self.api.LLVMBuildFCmp)(self.b, ONE, a, b, ANON);
        let filled = (self.api.LLVMBuildFCmp)(self.b, ONE, a, zero, ANON);
        (self.api.LLVMBuildSelect)(self.b, self.bin(op::OR, apart, filled), picked, sum, ANON)
    }

    /// The minimum or maximum of a number and a constant that is neither a NaN nor a zero, as one comparison
    /// that keeps the number unless the constant is beyond it: a NaN is unordered and stays, and zeros of
    /// different signs cannot meet. A target with an instruction for the whole operation needs no such form.
    pub(super) unsafe fn bounded(&self, op: BinaryOp, a: Value, b: Value) -> Option<Val> {
        if !matches!(op, BinaryOp::Fmin | BinaryOp::Fmax) || self.f.value_type(a) != Type::F64 { return None; }
        let limit = |v| self.f.const_bits(v).map(f64::from_bits).is_some_and(|n| !n.is_nan() && n != 0.0);
        let (x, k) = if limit(b) { (a, b) } else if limit(a) { (b, a) } else { return None };
        if self.targets(&["aarch64", "arm64", "wasm"]) { return None; }
        let (x, k) = (self.v(x), self.v(k));
        let beyond = self.fcmp(if op == BinaryOp::Fmin { FloatCC::Lt } else { FloatCC::Gt }, k, x);
        Some((self.api.LLVMBuildSelect)(self.b, beyond, k, x, ANON))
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

    /// A double modulo 2^32, by a function that [`Module::optimize`] inlines last: until then the conversions
    /// of one number are one. Each half of its test of the usual range is one LLVM knows the answer of where an
    /// integer was converted, also after it inlined what did.
    unsafe fn js_int32(&self, a: Val) -> Val {
        let name = super::super::TO_INT32;
        let mut f = (self.api.LLVMGetNamedFunction)(self.raw, name.as_ptr());
        if f == Val::NULL { f = self.define_js_int32(name); }
        self.call((self.api.LLVMGlobalGetValueType)(f), f, &mut [a])
    }

    unsafe fn define_js_int32(&self, name: &std::ffi::CStr) -> Val {
        let api = self.api;
        let (double, int, wide) = (self.ty(Type::F64), self.int(32), self.int(64));
        let make = |name: &std::ffi::CStr, attributes: &[&std::ffi::CStr]| {
            let f = (api.LLVMAddFunction)(self.raw, name.as_ptr(), (api.LLVMFunctionType)(int, [double].as_mut_ptr(), 1, 0));
            (api.LLVMSetLinkage)(f, 8); // LLVMInternalLinkage
            // With the value 0, `memory` says that none is accessed.
            for attribute in [c"memory", c"nounwind", c"willreturn"].iter().chain(attributes) { self.attribute(f, attribute); }
            f
        };
        let slow = make(c"lumen_reduce_int32", &[c"noinline", c"cold"]);
        // The rare way leaves the registers of the usual one alone.
        let keeps = self.targets(&["x86_64"]);
        if keeps { (api.LLVMSetFunctionCallConv)(slow, PRESERVE_ALL); }
        let f = make(name, &[]);
        let b = (api.LLVMCreateBuilderInContext)(self.context);
        let block = |f: Val| (api.LLVMAppendBasicBlockInContext)(self.context, f, ANON);

        (api.LLVMPositionBuilderAtEnd)(b, block(slow));
        let result = self.reduce_int32(b, (api.LLVMGetParam)(slow, 0));
        (api.LLVMBuildRet)(b, result);

        let [entry, usual, rare] = std::array::from_fn(|_| block(f));
        let a = (api.LLVMGetParam)(f, 0);
        (api.LLVMPositionBuilderAtEnd)(b, entry);
        let end = |n: u64| (api.LLVMConstBitCast)(self.iconst(64, n), double);
        let limit = 9_223_372_036_854_775_808.0f64;
        // LLVMRealOLT and LLVMRealOGT.
        let below = (api.LLVMBuildFCmp)(b, 4, a, end(limit.to_bits()), ANON);
        let above = (api.LLVMBuildFCmp)(b, 2, a, end((-limit).to_bits()), ANON);
        let fits = (api.LLVMBuildBinOp)(b, op::AND, below, above, ANON);
        (api.LLVMBuildCondBr)(b, fits, usual, rare);
        (api.LLVMPositionBuilderAtEnd)(b, usual);
        let whole = (api.LLVMBuildCast)(b, op::FPTOSI, a, wide, ANON);
        (api.LLVMBuildRet)(b, (api.LLVMBuildCast)(b, op::TRUNC, whole, int, ANON));
        (api.LLVMPositionBuilderAtEnd)(b, rare);
        let reduced = (api.LLVMBuildCall2)(b, (api.LLVMGlobalGetValueType)(slow), slow, [a].as_mut_ptr(), 1, ANON);
        if keeps { (api.LLVMSetInstructionCallConv)(reduced, PRESERVE_ALL); }
        (api.LLVMBuildRet)(b, reduced);
        (api.LLVMDisposeBuilder)(b);
        f
    }

    /// Truncate the significand modulo 2^32, without an out-of-range fptosi or
    /// a libm dependency. Only exponents 0..=83 can have nonzero low integer
    /// bits. The two selects discard any out-of-width (poison) shift results.
    unsafe fn reduce_int32(&self, b: Builder, a: Val) -> Val {
        let api = self.api;
        let c = |n| self.iconst(64, n);
        let bin = |op, x, y| (api.LLVMBuildBinOp)(b, op, x, y, ANON);
        // LLVMIntULT and LLVMIntSLT.
        let less = |x, y| (api.LLVMBuildICmp)(b, 36, x, y, ANON);
        let select = |cond, yes, no| (api.LLVMBuildSelect)(b, cond, yes, no, ANON);
        let bits = (api.LLVMBuildCast)(b, op::BITCAST, a, self.int(64), ANON);
        let exp = bin(op::AND, bin(op::LSHR, bits, c(52)), c(2047));
        let sig = bin(op::OR, bin(op::AND, bits, c((1 << 52) - 1)), c(1 << 52));
        let split = c(1023 + 52);
        let left = bin(op::SHL, sig, bin(op::SUB, exp, split));
        let right = bin(op::LSHR, sig, bin(op::SUB, split, exp));
        let abs = select(less(exp, split), right, left);
        let valid = less(bin(op::SUB, exp, c(1023)), c(84));
        let number = select(valid, abs, c(0));
        let negative = (api.LLVMBuildICmp)(b, 40, bits, c(0), ANON);
        let signed = select(negative, bin(op::SUB, c(0), number), number);
        (api.LLVMBuildCast)(b, op::TRUNC, signed, self.int(32), ANON)
    }
}
