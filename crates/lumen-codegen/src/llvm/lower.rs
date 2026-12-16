//! SSA to LLVM. Build in dominance order, then connect phi nodes (including
//! backedges). No bytecode op, language value representation or host ABI here.
use super::{api::*, Module};
use crate::ir::*;
use std::ffi::{c_char, CString};

mod math;
mod vector;

const ANON: *const c_char = c"".as_ptr();

pub(super) fn define(
    module: &mut Module,
    symbol: &str,
    function: &Function,
    pointers: &[usize],
) -> Result<(), String> {
    let symbol = super::public_symbol(symbol)?;
    for &i in pointers {
        if function.sig.params.get(i) != Some(&Type::I64) {
            return Err(format!("LLVM: expected an I64 address at parameter {i}"));
        }
    }
    let mut f = function.clone();
    f.resolve_aliases();
    crate::verify::verify(&f)?;
    // LLVM requires one phi input per predecessor, even when two edges with
    // different arguments start at the very same switch or branch.
    crate::legalize::split_critical_edges(&mut f);
    let cfg = crate::cfg::Cfg::new(&f);
    // The verifier checks operands. The instruction array can also be edited
    // in place, so validate its result slots before calling the C builders.
    for &block in &cfg.rpo {
        for &i in &f.blocks[block.index()].insts {
            let (fixed, sig) = f.result_types(f.inst(i));
            let expected = fixed.into_iter().flatten().chain(
                sig.into_iter()
                    .flat_map(|idx| f.sigs[idx].results.iter().copied()),
            );
            if !expected.eq(f.results(i).iter().map(|&v| f.value_type(v))) {
                return Err(format!("LLVM: inconsistent result types at {i}"));
            }
        }
    }
    let api = module.api;
    // SAFETY: all handles below are private to the same live LLVM context.
    // The verified graph fixes the types and arities of every builder call.
    unsafe {
        if (api.LLVMGetNamedFunction)(module.raw, symbol.as_ptr()) != Val::NULL
            || (api.LLVMGetNamedGlobal)(module.raw, symbol.as_ptr()) != Val::NULL
        {
            return Err(format!("duplicate LLVM symbol {symbol:?}"));
        }
        let mut cx = Lower {
            api,
            f: &f,
            context: module.context,
            raw: module.raw,
            b: (api.LLVMCreateBuilderInContext)(module.context),
            fun: Val::NULL,
            blocks: vec![Bb::NULL; f.blocks.len()],
            values: vec![Val::NULL; f.values.len()],
        };
        cx.fun = (api.LLVMAddFunction)(cx.raw, symbol.as_ptr(), cx.signature(&f.sig, pointers));
        if let Some(tuning) = &module.tuning {
            tuning.apply(api, cx.fun);
        }
        if let Err(why) = cx.emit(&cfg, pointers) {
            // A conflicting external signature must not leave the caller
            // with an unterminated function in an otherwise valid module.
            let fun = cx.fun;
            drop(cx);
            (api.LLVMDeleteFunction)(fun);
            return Err(why);
        }
        Ok(())
    }
}

struct Lower<'a> {
    api: &'static Api,
    f: &'a Function,
    context: Context,
    raw: Mod,
    b: Builder,
    fun: Val,
    blocks: Vec<Bb>,
    values: Vec<Val>,
}

impl Drop for Lower<'_> {
    fn drop(&mut self) {
        // SAFETY: the module's context outlives this builder.
        unsafe { (self.api.LLVMDisposeBuilder)(self.b) }
    }
}

impl Lower<'_> {
    fn v(&self, v: Value) -> Val {
        let value = self.values[v.index()];
        assert!(value != Val::NULL, "missing LLVM definition of {v}");
        value
    }

    unsafe fn int(&self, bits: u32) -> Ty {
        (self.api.LLVMIntTypeInContext)(self.context, bits)
    }

    unsafe fn ty(&self, t: Type) -> Ty {
        match t {
            Type::I32 | Type::I64 => self.int(t.bits()),
            Type::F32 => (self.api.LLVMFloatTypeInContext)(self.context),
            Type::F64 => (self.api.LLVMDoubleTypeInContext)(self.context),
            Type::V128 => (self.api.LLVMVectorType)(self.int(32), 4),
        }
    }

    unsafe fn signature(&self, sig: &Signature, pointers: &[usize]) -> Ty {
        let mut params: Vec<_> = sig.params.iter().map(|&t| self.ty(t)).collect();
        for &i in pointers {
            params[i] = (self.api.LLVMPointerTypeInContext)(self.context, 0);
        }
        let ret = match sig.results.as_slice() {
            [] => (self.api.LLVMVoidTypeInContext)(self.context),
            [t] => self.ty(*t),
            ts => {
                let mut fields: Vec<_> = ts.iter().map(|&t| self.ty(t)).collect();
                (self.api.LLVMStructTypeInContext)(
                    self.context,
                    fields.as_mut_ptr(),
                    fields.len() as u32,
                    0,
                )
            }
        };
        (self.api.LLVMFunctionType)(ret, params.as_mut_ptr(), params.len() as u32, 0)
    }

    unsafe fn emit(&mut self, cfg: &crate::cfg::Cfg, pointers: &[usize]) -> Result<(), String> {
        let api = self.api;
        let f = self.f;
        for &block in &cfg.rpo {
            self.blocks[block.index()] =
                (api.LLVMAppendBasicBlockInContext)(self.context, self.fun, ANON);
        }
        let mut ends = vec![Bb::NULL; f.blocks.len()];
        for &block in &cfg.rpo {
            (api.LLVMPositionBuilderAtEnd)(self.b, self.blocks[block.index()]);
            let data = &f.blocks[block.index()];
            for (i, &v) in data.params.iter().enumerate() {
                self.values[v.index()] = if block == f.entry() {
                    let arg = (api.LLVMGetParam)(self.fun, i as u32);
                    if pointers.contains(&i) {
                        self.cast(op::PTRTOINT, arg, self.int(64))
                    } else {
                        arg
                    }
                } else {
                    (api.LLVMBuildPhi)(self.b, self.ty(f.value_type(v)), ANON)
                };
            }
            for &inst in &data.insts {
                self.instruction(f.inst(inst), f.results(inst))?;
            }
            // TrapIf can split a block, so use the actual terminator's block.
            ends[block.index()] = (api.LLVMGetInsertBlock)(self.b);
        }
        for &block in &cfg.rpo {
            for edge in f.inst(f.terminator(block).unwrap()).successors() {
                for (&param, &arg) in f.blocks[edge.block.index()].params.iter().zip(&edge.args) {
                    (api.LLVMAddIncoming)(
                        self.v(param),
                        &mut self.v(arg),
                        &mut ends[block.index()],
                        1,
                    );
                }
            }
        }
        Ok(())
    }

    unsafe fn iconst(&self, bits: u32, n: u64) -> Val {
        (self.api.LLVMConstInt)(self.int(bits), n, 0)
    }

    unsafe fn cast(&self, op: u32, v: Val, ty: Ty) -> Val {
        if (self.api.LLVMTypeOf)(v) == ty {
            v
        } else {
            (self.api.LLVMBuildCast)(self.b, op, v, ty, ANON)
        }
    }

    unsafe fn ptr(&self, addr: Val) -> Val {
        self.cast(
            op::INTTOPTR,
            addr,
            (self.api.LLVMPointerTypeInContext)(self.context, 0),
        )
    }

    unsafe fn address(&self, addr: Value, offset: i32) -> Val {
        let mut a = self.v(addr);
        if offset != 0 {
            a = self.cast(op::ZEXT, a, self.int(64));
            a = self.bin(op::ADD, a, self.iconst(64, offset as u64));
        }
        self.ptr(a)
    }

    unsafe fn mem_type(&self, kind: MemKind) -> Ty {
        if kind.ty().is_int() {
            self.int(8 * kind.bytes())
        } else {
            self.ty(kind.ty())
        }
    }

    unsafe fn condition(&self, cond: Value) -> Val {
        self.icmp(IntCC::Ne, self.v(cond), self.iconst(32, 0))
    }

    unsafe fn call(&self, ty: Ty, callee: Val, args: &mut [Val]) -> Val {
        (self.api.LLVMBuildCall2)(
            self.b,
            ty,
            callee,
            args.as_mut_ptr(),
            args.len() as u32,
            ANON,
        )
    }

    unsafe fn intrinsic(&self, name: &str, overload: &mut [Ty], args: &mut [Val]) -> Val {
        let id = (self.api.LLVMLookupIntrinsicID)(name.as_ptr().cast(), name.len());
        assert_ne!(id, 0, "missing intrinsic {name}");
        let fun = (self.api.LLVMGetIntrinsicDeclaration)(
            self.raw,
            id,
            overload.as_mut_ptr(),
            overload.len(),
        );
        self.call((self.api.LLVMGlobalGetValueType)(fun), fun, args)
    }

    unsafe fn external(&self, name: &str, sig: &Signature) -> Result<Val, String> {
        let symbol = CString::new(name).unwrap();
        let decl = (self.api.LLVMGetNamedFunction)(self.raw, symbol.as_ptr());
        let ty = self.signature(sig, &[]);
        if decl == Val::NULL {
            Ok((self.api.LLVMAddFunction)(self.raw, symbol.as_ptr(), ty))
        } else if (self.api.LLVMGlobalGetValueType)(decl) == ty {
            Ok(decl)
        } else {
            Err(format!("inconsistent signatures for {name}"))
        }
    }

    unsafe fn trap(&self, code: u32) -> Result<(), String> {
        let fun = self.external("lumen_trap", &Signature::new(vec![Type::I32], vec![]))?;
        self.call(
            (self.api.LLVMGlobalGetValueType)(fun),
            fun,
            &mut [self.iconst(32, code.into())],
        );
        (self.api.LLVMBuildUnreachable)(self.b);
        Ok(())
    }

    unsafe fn call_results(&mut self, callee: Val, sig: &Signature, args: &[Value], out: &[Value]) {
        let mut av: Vec<_> = args.iter().map(|&a| self.v(a)).collect();
        let result = self.call(self.signature(sig, &[]), callee, &mut av);
        for (i, &r) in out.iter().enumerate() {
            self.values[r.index()] = if out.len() == 1 {
                result
            } else {
                (self.api.LLVMBuildExtractValue)(self.b, result, i as u32, ANON)
            };
        }
    }

    unsafe fn instruction(&mut self, inst: &InstData, out: &[Value]) -> Result<(), String> {
        use InstData::*;
        let api = self.api;
        let b = self.b;
        let result = match *inst {
            Prefetch { .. } => return Ok(()), // optional hint, no memory access
            Iconst { ty, imm } => self.iconst(ty.bits(), imm as u64),
            F32const { bits } => {
                (api.LLVMConstBitCast)(self.iconst(32, bits.into()), self.ty(Type::F32))
            }
            F64const { bits } => (api.LLVMConstBitCast)(self.iconst(64, bits), self.ty(Type::F64)),
            Vzero => (api.LLVMConstNull)(self.ty(Type::V128)),
            Vconst { lo, hi } => {
                let mut lanes = [self.iconst(64, lo), self.iconst(64, hi)];
                (api.LLVMConstBitCast)(
                    (api.LLVMConstVector)(lanes.as_mut_ptr(), 2),
                    self.ty(Type::V128),
                )
            }
            Vsplat { lane, arg } => self.splat(lane, self.v(arg)),
            Vextract { lane, idx, arg } => {
                let v = self.cast(op::BITCAST, self.v(arg), self.lanes(lane));
                (api.LLVMBuildExtractElement)(b, v, self.iconst(32, idx.into()), ANON)
            }
            VectorBinary { op, args: [a, c] } => self.vector(op, self.v(a), self.v(c)),
            Unary { op, arg } => self.unary(op, arg),
            Binary { op, args: [a, c] } => self.binary(op, a, c),
            CheckedBinary { op, args: [a, c] } => {
                let name = match op {
                    CheckedOp::IaddOv => "llvm.sadd.with.overflow",
                    CheckedOp::IsubOv => "llvm.ssub.with.overflow",
                    CheckedOp::ImulOv => "llvm.smul.with.overflow",
                };
                let pair = self.intrinsic(
                    name,
                    &mut [self.ty(self.f.value_type(a))],
                    &mut [self.v(a), self.v(c)],
                );
                let flag = (api.LLVMBuildExtractValue)(b, pair, 1, ANON);
                self.values[out[1].index()] = self.cast(op::ZEXT, flag, self.int(32));
                (api.LLVMBuildExtractValue)(b, pair, 0, ANON)
            }
            IntCmp { cc, args: [a, c] } => {
                self.cast(op::ZEXT, self.icmp(cc, self.v(a), self.v(c)), self.int(32))
            }
            FloatCmp { cc, args: [a, c] } => {
                self.cast(op::ZEXT, self.fcmp(cc, self.v(a), self.v(c)), self.int(32))
            }
            Select {
                cond,
                if_true,
                if_false,
            } => (api.LLVMBuildSelect)(
                b,
                self.condition(cond),
                self.v(if_true),
                self.v(if_false),
                ANON,
            ),
            Convert { op, to, arg } => self.convert(op, arg, to),
            Load { kind, addr, offset } => {
                let load =
                    (api.LLVMBuildLoad2)(b, self.mem_type(kind), self.address(addr, offset), ANON);
                (api.LLVMSetAlignment)(load, 1);
                self.cast(
                    if kind.is_signed() { op::SEXT } else { op::ZEXT },
                    load,
                    self.ty(kind.ty()),
                )
            }
            Store {
                kind,
                addr,
                value,
                offset,
            } => {
                let v = self.cast(op::TRUNC, self.v(value), self.mem_type(kind));
                let store = (api.LLVMBuildStore)(b, v, self.address(addr, offset));
                (api.LLVMSetAlignment)(store, 1);
                return Ok(());
            }
            SymbolAddr { id } => {
                let name = CString::new(format!("lumen_symbol_{id}")).unwrap();
                let mut slot = (api.LLVMGetNamedGlobal)(self.raw, name.as_ptr());
                if slot == Val::NULL {
                    slot = (api.LLVMAddGlobal)(self.raw, self.int(64), name.as_ptr());
                }
                (api.LLVMBuildLoad2)(b, self.int(64), slot, ANON)
            }
            Call { func, ref args } => {
                let ext = &self.f.funcs[func.index()];
                let sig = &self.f.sigs[ext.sig.index()];
                // LLVMAtomicOrderingSequentiallyConsistent = 7; LLVMAtomicRMWBinOpAdd = 1.
                match ext.id {
                    crate::atomics::ADD32 => (api.LLVMBuildAtomicRMW)(
                        b,
                        1,
                        self.ptr(self.v(args[0])),
                        self.v(args[1]),
                        7,
                        0,
                    ),
                    crate::atomics::COMPARE_EXCHANGE32 => {
                        let pair = (api.LLVMBuildAtomicCmpXchg)(
                            b,
                            self.ptr(self.v(args[0])),
                            self.v(args[1]),
                            self.v(args[2]),
                            7,
                            7,
                            0,
                        );
                        (api.LLVMBuildExtractValue)(b, pair, 0, ANON)
                    }
                    id => {
                        let fun = self.external(&format!("lumen_import_{id}"), sig)?;
                        self.call_results(fun, sig, args, out);
                        return Ok(());
                    }
                }
            }
            CallIndirect {
                sig,
                callee,
                ref args,
            } => {
                self.call_results(
                    self.ptr(self.v(callee)),
                    &self.f.sigs[sig.index()],
                    args,
                    out,
                );
                return Ok(());
            }
            Trap { code } => return self.trap(code),
            TrapIf { cond, code } => {
                let trap = (api.LLVMAppendBasicBlockInContext)(self.context, self.fun, ANON);
                let resume = (api.LLVMAppendBasicBlockInContext)(self.context, self.fun, ANON);
                (api.LLVMBuildCondBr)(b, self.condition(cond), trap, resume);
                (api.LLVMPositionBuilderAtEnd)(b, trap);
                self.trap(code)?;
                (api.LLVMPositionBuilderAtEnd)(b, resume);
                return Ok(());
            }
            Jump { ref dest } => {
                (api.LLVMBuildBr)(b, self.blocks[dest.block.index()]);
                return Ok(());
            }
            Brif {
                cond,
                ref then,
                ref else_,
            } => {
                (api.LLVMBuildCondBr)(
                    b,
                    self.condition(cond),
                    self.blocks[then.block.index()],
                    self.blocks[else_.block.index()],
                );
                return Ok(());
            }
            BrTable {
                index,
                ref targets,
                ref default,
            } => {
                let switch = (api.LLVMBuildSwitch)(
                    b,
                    self.v(index),
                    self.blocks[default.block.index()],
                    targets.len() as u32,
                );
                for (i, dest) in targets.iter().enumerate() {
                    (api.LLVMAddCase)(
                        switch,
                        self.iconst(32, i as u64),
                        self.blocks[dest.block.index()],
                    );
                }
                return Ok(());
            }
            Return { ref args } => {
                match args.as_slice() {
                    [] => (api.LLVMBuildRetVoid)(b),
                    [v] => (api.LLVMBuildRet)(b, self.v(*v)),
                    _ => {
                        let mut vals: Vec<_> = args.iter().map(|&a| self.v(a)).collect();
                        (api.LLVMBuildAggregateRet)(b, vals.as_mut_ptr(), vals.len() as u32)
                    }
                };
                return Ok(());
            }
        };
        self.values[out[0].index()] = result;
        Ok(())
    }
}
