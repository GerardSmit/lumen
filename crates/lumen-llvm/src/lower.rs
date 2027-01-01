//! SSA to LLVM. Build in dominance order, then connect phi nodes (including
//! backedges). No bytecode op, language value representation or host ABI here.
use super::{abi::Abi, api::*, Module};
use lumen_codegen::ir::*;
use std::ffi::{c_char, CString};

#[cfg(feature = "loop-simd")]
mod loops;
mod math;
mod vector;

const ANON: *const c_char = c"".as_ptr();

pub(super) fn define(
    module: &mut Module,
    symbol: CString,
    mut f: Function,
    abi: &Abi,
    frame: u32,
    local: Option<bool>,
) -> Result<(), String> {
    let mut sig = f.sig.clone();
    if frame != 0 && sig.params.pop() != Some(Type::I64) {
        return Err("LLVM: a private frame requires a trailing I64 address".into());
    }
    for &i in &abi.pointers {
        if sig.params.get(i) != Some(&Type::I64) {
            return Err(format!("LLVM: expected an I64 address at parameter {i}"));
        }
    }
    f.resolve_aliases();
    lumen_codegen::verify::verify(&f)?;
    module.words.adapt(&mut f)?;
    #[cfg(feature = "loop-simd")]
    let loop_simd = module.loop_vectors();
    #[cfg(not(feature = "loop-simd"))]
    let loop_simd = false;
    // Eliminate pass-through parameters once, before choosing phi types.
    // This preserves frame pointer identity and exposes loop recurrences.
    if frame != 0 || !abi.pointers.is_empty() || loop_simd {
        lumen_codegen::opt::simplify_params(&mut f);
    }
    // LLVM requires one phi input per predecessor, even when two edges with
    // different arguments start at the very same switch or branch.
    lumen_codegen::legalize::split_parallel_edges(&mut f);
    lumen_codegen::legalize::expand_remainders(&mut f);
    let cfg = lumen_codegen::cfg::Cfg::new(&f);
    // Keep an exact integral trip counter in the integer register file.
    // This changes parameter types, never the control-flow graph.
    lumen_codegen::opt::narrow_float_counters(&mut f, &cfg);
    lumen_codegen::opt::narrow_params(&mut f);
    let cfg = lumen_codegen::opt::lower_word_uses(&mut f, cfg);
    // The verifier checks operands. The instruction array can also be edited
    // in place, so validate its result slots before calling the C builders.
    let mut words = vec![false; f.values.len()];
    let mut flags = vec![false; f.values.len()];
    for &block in &cfg.rpo {
        for &i in &f.blocks[block.index()].insts {
            let data = f.inst(i);
            let (fixed, sig) = f.result_types(data);
            let expected = fixed.into_iter().flatten().chain(
                sig.into_iter()
                    .flat_map(|idx| f.sigs[idx].results.iter().copied()),
            );
            if !expected.eq(f.results(i).iter().map(|&v| f.value_type(v))) {
                return Err(format!("LLVM: inconsistent result types at {i}"));
            }
            // Only 0/1 values can combine as bits. In dominance order both
            // inputs are known, including the result of an earlier bit op.
            match data {
                InstData::IntCmp { .. } | InstData::FloatCmp { .. }
                | InstData::Unary { op: UnaryOp::Eqz, .. } => flags[f.results(i)[0].index()] = true,
                InstData::CheckedBinary { .. } => flags[f.results(i)[1].index()] = true,
                InstData::Binary { op: BinaryOp::Band | BinaryOp::Bor | BinaryOp::Bxor, args: [a, b] }
                    if flags[a.index()] && flags[b.index()] =>
                {
                    flags[f.results(i)[0].index()] = true;
                    continue;
                }
                _ => {}
            }
            // A comparison feeding only conditions stays in i1. An I64
            // address used only by memory operations may stay a pointer.
            // Branch arguments, select arms and stored data need full words
            // even when a value has another use in the same instruction.
            match data {
                InstData::TrapIf { .. } => {}
                InstData::Load { addr, .. } | InstData::Store { addr, .. } => {
                    if f.value_type(*addr) != Type::I64 { words[addr.index()] = true; }
                    if let InstData::Store { value, .. } = data { words[value.index()] = true; }
                }
                InstData::Select { if_true, if_false, .. } => {
                    words[if_true.index()] = true;
                    words[if_false.index()] = true;
                }
                InstData::Brif { then, else_, .. } => {
                    for v in then.args.iter().chain(&else_.args) { words[v.index()] = true; }
                }
                _ => data.for_each_arg(|v| words[v.index()] = true),
            }
        }
    }
    let api = module.api;
    // SAFETY: all handles below are private to the same live LLVM context.
    // The verified graph fixes the types and arities of every builder call.
    unsafe {
        let declared = (api.LLVMGetNamedFunction)(module.raw, symbol.as_ptr());
        if module.contract.reserved(&symbol)
            || declared != Val::NULL && (local.is_none() || (api.LLVMIsDeclaration)(declared) == 0)
            || (api.LLVMGetNamedGlobal)(module.raw, symbol.as_ptr()) != Val::NULL
        {
            return Err(format!("duplicate LLVM symbol {symbol:?}"));
        }
        let mut cx = Lower {
            api,
            f: &f,
            cfg: &cfg,
            block: f.entry(),
            offsets: vec![None; f.values.len().clamp(1, 2048).next_power_of_two()],
            arguments: Vec::new(),
            context: module.context,
            raw: module.raw,
            b: (api.LLVMCreateBuilderInContext)(module.context),
            fun: Val::NULL,
            scope: Metadata::NULL,
            blocks: vec![Bb::NULL; f.blocks.len()],
            values: vec![Val::NULL; f.values.len()],
            words,
            flags,
            contract: &module.contract,
            alignments: vec![1; f.values.len()],
            aligned: module.contract.aligned,
            addresses: if abi.pointers.is_empty() && frame == 0
                && module.contract.functions.is_empty() && module.contract.data.is_empty()
                && module.contract.callbacks.is_empty() {
                Vec::new()
            } else {
                vec![Val::NULL; f.values.len()]
            },
            abi,
            regions: Regions::of(api, module.context),
            weights: Weights::of(api, module.context),
            little: module.target().map(|_| module.little_endian()),
            arm: module.target().is_some_and(|triple| super::target::architecture(&triple) == "aarch64"),
            locals: &module.locals,
        };
        cx.fun = if declared != Val::NULL { declared } else {
            (api.LLVMAddFunction)(cx.raw, symbol.as_ptr(), cx.signature(&sig, abi))
        };
        if module.source.is_some() {
            let first = f.layout.iter().flat_map(|b| &f.blocks[b.index()].insts)
                .map(|&i| f.position(i).line).filter(|&line| line != 0).min().unwrap_or(0);
            cx.scope = module.debug_scope(cx.fun, &symbol, local.is_some(), first);
        }
        if module.contract.elf {
            let name = CString::new(format!(".text.{}", symbol.to_string_lossy())).unwrap();
            (api.LLVMSetSection)(cx.fun, name.as_ptr());
        }
        if let Some(no_inline) = local {
            (api.LLVMSetLinkage)(cx.fun, 8); // LLVMInternalLinkage
            if !abi.packs.is_empty() || abi.vector_return {
                (api.LLVMSetFunctionCallConv)(cx.fun, 8); // LLVMFastCallConv
            }
            if no_inline {
                let kind = (api.LLVMGetEnumAttributeKindForName)(c"noinline".as_ptr(), 8);
                let attr = (api.LLVMCreateEnumAttribute)(cx.context, kind, 0);
                (api.LLVMAddAttributeAtIndex)(cx.fun, u32::MAX, attr);
            }
        }
        if let Some(tuning) = &module.tuning {
            tuning.apply(api, cx.fun);
        }
        if let Err(why) = cx.emit(&cfg, frame, loop_simd) {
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

unsafe fn type_in(api: &Api, context: Context, t: Type) -> Ty {
    match t {
        Type::I32 | Type::I64 => (api.LLVMIntTypeInContext)(context, t.bits()),
        Type::F32 => (api.LLVMFloatTypeInContext)(context),
        Type::F64 => (api.LLVMDoubleTypeInContext)(context),
        Type::V128 => (api.LLVMVectorType)((api.LLVMIntTypeInContext)(context, 32), 4),
    }
}

unsafe fn signature_in(api: &Api, context: Context, sig: &Signature, abi: &Abi) -> Ty {
    let mut params: Vec<_> = sig.params.iter().map(|&t| type_in(api, context, t)).collect();
    for &i in &abi.pointers {
        params[i] = (api.LLVMPointerTypeInContext)(context, 0);
    }
    for &(start, len) in abi.packs.iter().rev() {
        params[start] = (api.LLVMVectorType)(params[start], len as u32);
        params.drain(start + 1..start + len);
    }
    let ret = match sig.results.as_slice() {
        [] => (api.LLVMVoidTypeInContext)(context),
        [_] if abi.pointer_result.is_some() => (api.LLVMPointerTypeInContext)(context, 0),
        [t] => type_in(api, context, *t),
        ts if abi.vector_return => (api.LLVMVectorType)(type_in(api, context, ts[0]), ts.len() as u32),
        ts => {
            let mut fields: Vec<_> = ts.iter().map(|&t| type_in(api, context, t)).collect();
            (api.LLVMStructTypeInContext)(
                context,
                fields.as_mut_ptr(),
                fields.len() as u32,
                0,
            )
        }
    };
    (api.LLVMFunctionType)(ret, params.as_mut_ptr(), params.len() as u32, 0)
}

/// Add a local function whose body follows later.
pub(super) fn declare(module: &Module, symbol: &CString, sig: &Signature, abi: &Abi) {
    // SAFETY: the handles belong to this live module, which copies the name.
    unsafe {
        (module.api.LLVMAddFunction)(module.raw, symbol.as_ptr(), signature_in(module.api, module.context, sig, abi));
    }
}

/// Branch hints for the two possible positions of a cold successor.
struct Weights {
    kind: u32,
    cold: [Val; 2],
}

impl Weights {
    // SAFETY: the module's context is alive.
    unsafe fn of(api: &Api, context: Context) -> Self {
        let kind = (api.LLVMGetMDKindIDInContext)(context, c"prof".as_ptr(), 4);
        let tag = (api.LLVMMDStringInContext2)(context, c"branch_weights".as_ptr(), 14);
        let weight = |n| (api.LLVMValueAsMetadata)((api.LLVMConstInt)((api.LLVMIntTypeInContext)(context, 32), n, 0));
        let (rare, usual) = (weight(1), weight(100));
        let cold = [[tag, rare, usual], [tag, usual, rare]].map(|mut operands| {
            let node = (api.LLVMMDNodeInContext2)(context, operands.as_mut_ptr(), operands.len());
            (api.LLVMMetadataAsValue)(context, node)
        });
        Self { kind, cold }
    }
}

/// Memory metadata shared by the accesses in one function.
struct Regions {
    kind: u32,
    /// `!invariant.load` and its empty node.
    fixed: (u32, Val),
    /// `!range` for 32- and 64-bit length loads, built on first use.
    lengths: [Option<(u32, Val)>; 2],
    tags: [(AliasClass, Val); 5],
}

impl Regions {
    // SAFETY: `context` is alive.
    unsafe fn of(api: &Api, context: Context) -> Self {
        let text = |s: &str| (api.LLVMMDStringInContext2)(context, s.as_ptr().cast(), s.len());
        let node = |parts: &mut [Metadata]| (api.LLVMMDNodeInContext2)(context, parts.as_mut_ptr(), parts.len());
        let zero = (api.LLVMValueAsMetadata)((api.LLVMConstInt)((api.LLVMIntTypeInContext)(context, 64), 0, 0));
        let root = node(&mut [text("lumen")]);
        let tag = |class, name, above| {
            let ty = node(&mut [text(name), above, zero]);
            (ty, (class, (api.LLVMMetadataAsValue)(context, node(&mut [ty, ty, zero]))))
        };
        let (heap, all) = tag(AliasClass::HEAP, "heap", root);
        // Each of these overlaps the heap as a whole, and not the other one.
        let parts = [(AliasClass::OBJECTS, "objects"), (AliasClass::BYTES, "bytes")].map(|(class, name)| tag(class, name, heap).1);
        let tags = [tag(AliasClass::FRAME, "frame", root).1, all, tag(AliasClass::OTHER, "other", root).1, parts[0], parts[1]];
        let fixed = ((api.LLVMGetMDKindIDInContext)(context, c"invariant.load".as_ptr(), 14), (api.LLVMMetadataAsValue)(context, node(&mut [])));
        Self { kind: (api.LLVMGetMDKindIDInContext)(context, c"tbaa".as_ptr(), 4), fixed, lengths: [None; 2], tags }
    }

    // SAFETY: `access` is a load or store of the context.
    unsafe fn mark(&self, api: &Api, access: Val, class: AliasClass) {
        if let Some((_, tag)) = self.tags.iter().find(|(c, _)| *c == class) { (api.LLVMSetMetadata)(access, self.kind, *tag); }
    }

    // SAFETY: `load` is the unextended load of `kind` in this context.
    unsafe fn mark_load(&mut self, api: &Api, context: Context, load: Val, kind: MemKind, flags: MemFlags) {
        self.mark(api, load, flags.class);
        if flags.readonly {
            (api.LLVMSetMetadata)(load, self.fixed.0, self.fixed.1);
        }
        if let Some(max) = flags.length_max(kind) {
            let slot = &mut self.lengths[usize::from(kind.bytes() == 8)];
            let (id, range) = *slot.get_or_insert_with(|| {
                // LLVM wants a half-open interval of the type in memory, even
                // when the result is widened to a pointer-sized integer.
                let ty = (api.LLVMTypeOf)(load);
                let mut ends = [0, max + 1].map(|n| (api.LLVMValueAsMetadata)((api.LLVMConstInt)(ty, n, 0)));
                let node = (api.LLVMMDNodeInContext2)(context, ends.as_mut_ptr(), ends.len());
                ((api.LLVMGetMDKindIDInContext)(context, c"range".as_ptr(), 5), (api.LLVMMetadataAsValue)(context, node))
            });
            (api.LLVMSetMetadata)(load, id, range);
        }
    }
}

struct Lower<'a> {
    api: &'static Api,
    f: &'a Function,
    cfg: &'a lumen_codegen::cfg::Cfg,
    block: Block,
    /// A bounded cache of pure address computations, never loaded values.
    offsets: Vec<Option<(Value, i32, Block, Val)>>,
    arguments: Vec<Val>,
    context: Context,
    raw: Mod,
    b: Builder,
    fun: Val,
    scope: Metadata,
    blocks: Vec<Bb>,
    values: Vec<Val>,
    /// Any use requiring the integer representation.
    words: Vec<bool>,
    /// True for results whose only possible values are 0 and 1.
    flags: Vec<bool>,
    // Keep an equivalent pointer for addresses based on a frame or native
    // parameter. GEPs preserve the allocation for LLVM scalar replacement.
    addresses: Vec<Val>,
    alignments: Vec<u32>,
    /// See [`Module::aligned_memory`].
    aligned: bool,
    contract: &'a super::contract::Contract,
    abi: &'a Abi,
    regions: Regions,
    weights: Weights,
    /// See [`Module::little_endian`]. A module without a target can get any later, so it only has code that does not
    /// depend on the order.
    little: Option<bool>,
    /// The target is a 64-bit ARM.
    arm: bool,
    locals: &'a std::collections::BTreeMap<u32, (Signature, Abi)>,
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

    /// The number that this comparison tests for being neither zero nor NaN: its size is above zero.
    fn tested(&self, cc: FloatCC, a: Value, c: Value) -> Option<Value> {
        let made_by = |v: Value| match self.f.values[self.f.resolve(v).index()].def {
            ValueDef::Result(inst, _) => Some(self.f.inst(inst)),
            _ => None,
        };
        match (cc, made_by(a)?, made_by(c)?) {
            (FloatCC::Gt, InstData::Unary { op: UnaryOp::Fabs, arg }, InstData::F64const { bits: 0 } | InstData::F32const { bits: 0 }) => Some(*arg),
            _ => None,
        }
    }

    unsafe fn int(&self, bits: u32) -> Ty {
        (self.api.LLVMIntTypeInContext)(self.context, bits)
    }

    unsafe fn ty(&self, t: Type) -> Ty { type_in(self.api, self.context, t) }
    unsafe fn signature(&self, sig: &Signature, abi: &Abi) -> Ty { signature_in(self.api, self.context, sig, abi) }

    // Build exactly the logical lanes. In particular a three-float argument
    // must not use a four-float load from the original twelve-byte object.
    unsafe fn pack(&self, lanes: &[Val]) -> Val {
        let ty = (self.api.LLVMVectorType)((self.api.LLVMTypeOf)(lanes[0]), lanes.len() as u32);
        let mut v = (self.api.LLVMConstNull)(ty);
        for (i, &lane) in lanes.iter().enumerate() {
            v = (self.api.LLVMBuildInsertElement)(self.b, v, lane, self.iconst(32, i as u64), ANON);
        }
        v
    }

    unsafe fn extract(&self, packed: Val, lane: u64) -> Val {
        (self.api.LLVMBuildExtractElement)(self.b, packed, self.iconst(32, lane), ANON)
    }

    unsafe fn add_incoming(&self, phi: Val, mut arg: Val, mut pred: Bb) {
        (self.api.LLVMAddIncoming)(phi, &mut arg, &mut pred, 1);
    }

    unsafe fn emit(&mut self, cfg: &lumen_codegen::cfg::Cfg, frame: u32, _loop_simd: bool) -> Result<(), String> {
        let api = self.api;
        let f = self.f;
        #[cfg(feature = "loop-simd")]
        let mut plan = if _loop_simd { loops::Plan::find(f, cfg) } else { loops::Plan::default() };
        for &block in &cfg.rpo {
            self.blocks[block.index()] =
                (api.LLVMAppendBasicBlockInContext)(self.context, self.fun, ANON);
        }
        let mut ends = vec![Bb::NULL; f.blocks.len()];
        for &block in &cfg.rpo {
            self.block = block;
            (api.LLVMPositionBuilderAtEnd)(self.b, self.blocks[block.index()]);
            let data = &f.blocks[block.index()];
            for (i, &v) in data.params.iter().enumerate() {
                #[cfg(feature = "loop-simd")]
                if plan.grouped(v) {
                    continue;
                }
                self.values[v.index()] = if block == f.entry() {
                    if frame != 0 && i + 1 == data.params.len() {
                        let bytes = self.iconst(32, u64::from(frame));
                        let p = (api.LLVMBuildArrayAlloca)(self.b, self.int(8), bytes, ANON);
                        (api.LLVMSetAlignment)(p, 8);
                        self.addresses[v.index()] = p;
                        self.alignments[v.index()] = 8;
                        self.pointer_word(v, p)
                    } else {
                        let (physical, lane) = self.abi.argument(i);
                        let arg = (api.LLVMGetParam)(self.fun, physical);
                        if let Some(idx) = lane {
                            self.extract(arg, idx)
                        } else if self.abi.pointers.contains(&i) {
                            self.addresses[v.index()] = arg;
                            self.alignments[v.index()] = self.abi.align.get(&i).copied().unwrap_or(1);
                            self.pointer_word(v, arg)
                        } else {
                            arg
                        }
                    }
                } else {
                    (api.LLVMBuildPhi)(self.b, self.ty(f.value_type(v)), ANON)
                };
            }
            #[cfg(feature = "loop-simd")]
            plan.begin(self, block);
            let mut skipped = None;
            for (at, &inst) in data.insts.iter().enumerate() {
                if self.scope != Metadata::NULL {
                    let site = f.position(inst);
                    // An inlinable call in a scoped function needs a location even
                    // when lowering introduced the call. Line zero describes generated
                    // code without attributing it to a neighbouring source statement.
                    let call = matches!(f.inst(inst), InstData::Call { .. } | InstData::CallIndirect { .. });
                    let location = if site.line == 0 && !call {
                        Metadata::NULL
                    } else {
                        (api.LLVMDIBuilderCreateDebugLocation)(self.context, site.line,
                            site.column.into(), self.scope, Metadata::NULL)
                    };
                    (api.LLVMSetCurrentDebugLocation2)(self.b, location);
                }
                #[cfg(feature = "loop-simd")]
                if plan.emit(self, block, inst) {
                    continue;
                }
                if skipped == Some(inst) { continue; }
                skipped = self.pair(f, block, at)?;
                if skipped.is_some() { continue; }
                self.instruction(inst, f.inst(inst), f.results(inst))?;
            }
            // TrapIf can split a block, so use the actual terminator's block.
            ends[block.index()] = (api.LLVMGetInsertBlock)(self.b);
        }
        for &block in &cfg.rpo {
            for edge in f.inst(f.terminator(block).unwrap()).successors() {
                for (&param, &arg) in f.blocks[edge.block.index()].params.iter().zip(&edge.args) {
                    #[cfg(feature = "loop-simd")]
                    if plan.grouped(param) {
                        continue;
                    }
                    self.add_incoming(self.v(param), self.v(arg), ends[block.index()]);
                }
            }
        }
        #[cfg(feature = "loop-simd")]
        plan.finish(self, &ends);
        Ok(())
    }

    unsafe fn f32_const(&self, bits: u32) -> Val {
        (self.api.LLVMConstBitCast)(self.iconst(32, bits.into()), self.ty(Type::F32))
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

    unsafe fn gep(&self, base: Val, mut bytes: Val) -> Val {
        (self.api.LLVMBuildGEP2)(self.b, self.int(8), base, &mut bytes, 1, ANON)
    }

    unsafe fn pointer_word(&self, result: Value, pointer: Val) -> Val {
        if self.words[result.index()] { self.cast(op::PTRTOINT, pointer, self.int(64)) } else { Val::NULL }
    }

    unsafe fn address(&mut self, addr: Value, offset: i32) -> Val {
        let pointer = self.addresses.get(addr.index()).copied().unwrap_or(Val::NULL);
        if offset == 0 && pointer != Val::NULL { return pointer; }
        // Frame and record offsets recur throughout a body. Reuse an
        // existing computation only if every path here passes through it.
        // A collision merely replaces one candidate for future reuse.
        let slot = (addr.index().wrapping_mul(31) ^ (offset as u32 >> 2) as usize) & (self.offsets.len() - 1);
        if let Some((base, displacement, block, value)) = self.offsets[slot] {
            if base == addr && displacement == offset && self.cfg.dominates(block, self.block) {
                return value;
            }
        }
        let value = if pointer != Val::NULL {
            self.gep(pointer, self.iconst(64, offset as u64))
        } else {
            let mut a = self.v(addr);
            if offset != 0 {
                a = self.cast(op::ZEXT, a, self.int(64));
                a = self.bin(op::ADD, a, self.iconst(64, offset as u64));
            }
            self.ptr(a)
        };
        self.offsets[slot] = Some((addr, offset, self.block, value));
        value
    }

    // gcd(base, offset) for a power-of-two base, including zero and
    // negative displacements. A dynamic displacement loses the guarantee.
    fn alignment(&self, addr: Value, offset: i64) -> u32 {
        let base = self.alignments[addr.index()];
        1 << base.trailing_zeros().min(offset.trailing_zeros())
    }

    /// The alignment of what an access of `kind` reads or writes.
    fn access_alignment(&self, kind: MemKind, addr: Value, offset: i32, holds: Holds) -> u32 {
        let known = self.alignment(addr, i64::from(offset));
        if !self.aligned || kind.bytes() > 8 || matches!(holds, Holds::Bytes | Holds::Loose) { return known; }
        known.max(kind.bytes().min(4))
    }

    unsafe fn mem_type(&self, kind: MemKind) -> Ty {
        if kind.ty().is_int() {
            self.int(8 * kind.bytes())
        } else {
            self.ty(kind.ty())
        }
    }

    unsafe fn flag(&self, result: Value, bit: Val) -> Val {
        if self.words[result.index()] { self.cast(op::ZEXT, bit, self.int(32)) } else { bit }
    }

    unsafe fn condition(&self, cond: Value) -> Val {
        let value = self.v(cond);
        if (self.api.LLVMTypeOf)(value) == self.int(1) { return value; }
        self.icmp(IntCC::Ne, value, self.iconst(32, 0))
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

    unsafe fn attribute(&self, fun: Val, name: &std::ffi::CStr) {
        let kind = (self.api.LLVMGetEnumAttributeKindForName)(name.as_ptr(), name.to_bytes().len());
        let attr = (self.api.LLVMCreateEnumAttribute)(self.context, kind, 0);
        (self.api.LLVMAddAttributeAtIndex)(fun, u32::MAX, attr);
    }

    unsafe fn external(&self, name: &str, sig: &Signature, abi: &Abi) -> Result<Val, String> {
        let symbol = CString::new(name).unwrap();
        let decl = (self.api.LLVMGetNamedFunction)(self.raw, symbol.as_ptr());
        let ty = self.signature(sig, abi);
        if decl == Val::NULL {
            Ok((self.api.LLVMAddFunction)(self.raw, symbol.as_ptr(), ty))
        } else if (self.api.LLVMGlobalGetValueType)(decl) == ty {
            Ok(decl)
        } else {
            Err(format!("inconsistent signatures for {name}"))
        }
    }

    unsafe fn trap(&self, code: u32) -> Result<(), String> {
        let mut args = vec![self.iconst(32, code.into())];
        let fun = if self.contract.elf && self.scope != Metadata::NULL {
            // An address-taken label survives tail calls and section placement.
            // Always create a separate block. LLVM forbids taking the address
            // of a function's entry block, even for an unconditional trap.
            let api = self.api;
            let site = (api.LLVMAppendBasicBlockInContext)(self.context, self.fun, ANON);
            (api.LLVMBuildBr)(self.b, site);
            (api.LLVMPositionBuilderAtEnd)(self.b, site);
            args.push((api.LLVMBlockAddress)(self.fun, site));
            args.push(self.intrinsic("llvm.returnaddress", &mut [], &mut [self.iconst(32, 0)]));
            let sig = Signature::new(vec![Type::I32, Type::I64, Type::I64], vec![]);
            self.external("lumen_trap_at", &sig, &Abi {
                pointers: vec![1, 2],
                ..Abi::default()
            })?
        } else {
            self.external("lumen_trap", &Signature::new(vec![Type::I32], vec![]), &Abi::default())?
        };
        if self.contract.elf {
            self.attribute(fun, c"noreturn");
            self.attribute(fun, c"nounwind");
        }
        self.call(
            (self.api.LLVMGlobalGetValueType)(fun),
            fun,
            &mut args,
        );
        (self.api.LLVMBuildUnreachable)(self.b);
        Ok(())
    }

    unsafe fn call_results(
        &mut self,
        callee: Val,
        ty: Ty,
        args: &[Value],
        out: &[Value],
        abi: &Abi,
    ) {
        let mut av = std::mem::take(&mut self.arguments);
        av.clear();
        av.extend(args.iter().map(|&a| self.v(a)));
        for &i in &abi.pointers {
            av[i] = self.address(args[i], 0);
        }
        for &(start, len) in abi.packs.iter().rev() {
            av[start] = self.pack(&av[start..start + len]);
            av.drain(start + 1..start + len);
        }
        let result = self.call(ty, callee, &mut av);
        self.arguments = av;
        if !abi.packs.is_empty() || abi.vector_return {
            (self.api.LLVMSetInstructionCallConv)(result, 8);
        }
        for (i, &r) in out.iter().enumerate() {
            self.values[r.index()] = if let Some(align) = abi.pointer_result {
                self.addresses[r.index()] = result;
                self.alignments[r.index()] = align;
                self.pointer_word(r, result)
            } else if out.len() == 1 {
                result
            } else if abi.vector_return {
                self.extract(result, i as u64)
            } else {
                (self.api.LLVMBuildExtractValue)(self.b, result, i as u32, ANON)
            };
        }
    }

    /// Store the halves of 8 bytes that instruction `at` of `block` and the next one write as one. A later load
    /// of all 8 gets them from that store at once, which it does not from two. Returns the second.
    unsafe fn pair(&mut self, f: &Function, block: Block, at: usize) -> Result<Option<Inst>, String> {
        if self.little.is_none() { return Ok(None); }
        let insts = &f.blocks[block.index()].insts;
        let [Some(&first), Some(&second)] = [insts.get(at), insts.get(at + 1)] else { return Ok(None) };
        let half = |i: Inst| match *f.inst(i) {
            InstData::Store { kind: MemKind::I32, addr, value, offset } => Some((addr, value, offset)),
            _ => None,
        };
        let (Some((addr, low, offset)), Some((same, high, next))) = (half(first), half(second)) else { return Ok(None) };
        let flags = (f.mem_flags(first), f.mem_flags(second));
        if addr != same || offset.checked_add(4) != Some(next) || flags.0 != flags.1 { return Ok(None); }
        let wide = |v| self.cast(op::ZEXT, self.v(v), self.int(64));
        let high = self.bin(op::SHL, wide(high), self.iconst(64, 32));
        let both = self.ordered(self.bin(op::OR, wide(low), high), MemKind::I64, Holds::Halves);
        let store = (self.api.LLVMBuildStore)(self.b, both, self.address(addr, offset));
        (self.api.LLVMSetAlignment)(store, self.access_alignment(MemKind::I32, addr, offset, flags.0.holds));
        self.regions.mark(self.api, store, flags.0.class);
        Ok(Some(second))
    }

    /// What is in memory of `kind`, between the order that the target has its bytes in and the one that `holds` says. The
    /// change is the same both ways.
    unsafe fn ordered(&self, v: Val, kind: MemKind, holds: Holds) -> Val {
        if self.little != Some(false) { return v; }
        match holds {
            Holds::Any | Holds::Length | Holds::Loose => v,
            Holds::Halves => self.intrinsic("llvm.fshl", &mut [self.int(64)], &mut [v, v, self.iconst(64, 32)]),
            Holds::Bytes if kind.bytes() == 1 => v,
            Holds::Bytes => self.intrinsic("llvm.bswap", &mut [self.mem_type(kind)], &mut [v]),
        }
    }

    /// The parts that code for every order takes the memory of an access in, from the lowest one of the value on.
    fn parts(&self, kind: MemKind, holds: Holds) -> Option<MemKind> {
        match holds {
            _ if self.little.is_some() => None,
            Holds::Halves => Some(MemKind::I32),
            Holds::Bytes if kind.bytes() > 1 => Some(MemKind::I32U8),
            _ => None,
        }
    }

    unsafe fn instruction(&mut self, i: Inst, inst: &InstData, out: &[Value]) -> Result<(), String> {
        use InstData::*;
        let api = self.api;
        let b = self.b;
        let result = match *inst {
            Prefetch { .. } => return Ok(()), // optional hint, no memory access
            Iconst { ty, imm } => self.iconst(ty.bits(), imm as u64),
            F32const { bits } => self.f32_const(bits),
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
                self.extract(v, idx.into())
            }
            VectorBinary { op, args: [a, c] } => self.vector(op, self.v(a), self.v(c)),
            Unary { op, arg } => self.unary(op, arg, out[0]),
            Binary { op, args: [a, c] } if self.flags[out[0].index()] => {
                let bit = self.binary(op, Type::I32, self.condition(a), self.condition(c));
                self.flag(out[0], bit)
            }
            Binary { op, args: [a, c] } => {
                if op == BinaryOp::Iadd && !self.addresses.is_empty() {
                    for (base, offset) in [(a, c), (c, a)] {
                        let p = self.addresses[base.index()];
                        if p != Val::NULL {
                            self.addresses[out[0].index()] = self.gep(p, self.v(offset));
                            if let ValueDef::Result(i, _) = self.f.values[offset.index()].def {
                                if let Iconst { imm, .. } = *self.f.inst(i) {
                                    self.alignments[out[0].index()] = self.alignment(base, imm);
                                }
                            }
                            if !self.words[out[0].index()] { return Ok(()); }
                            break;
                        }
                    }
                }
                match self.bounded(op, a, c) {
                    Some(v) => v,
                    None => self.binary(op, self.f.value_type(a), self.v(a), self.v(c)),
                }
            }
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
                self.values[out[1].index()] = self.flag(out[1], flag);
                (api.LLVMBuildExtractValue)(b, pair, 0, ANON)
            }
            IntCmp { cc, args: [a, c] } => self.flag(out[0], self.icmp(cc, self.v(a), self.v(c))),
            FloatCmp { cc, args: [a, c] } => {
                let flag = match self.tested(cc, a, c) {
                    // LLVM tests a number for being neither zero nor NaN by its sign first, which is hard to predict. It
                    // does not look into this difference from zero, so one test decides.
                    Some(x) if self.arm => {
                        let mut ty = [self.ty(self.f.value_type(x))];
                        let zero = (api.LLVMConstNull)(ty[0]);
                        let size = self.intrinsic("llvm.aarch64.sisd.fabd", &mut ty, &mut [self.v(x), zero]);
                        self.fcmp(cc, size, zero)
                    }
                    _ => self.fcmp(cc, self.v(a), self.v(c)),
                };
                self.flag(out[0], flag)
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
                let flags = self.f.mem_flags(i);
                let whole = self.mem_type(kind);
                let part = self.parts(kind, flags.holds).unwrap_or(kind);
                let mut value = Val::NULL;
                for at in (0..kind.bytes()).step_by(part.bytes() as usize) {
                    let offset = offset + at as i32;
                    let load = (api.LLVMBuildLoad2)(b, self.mem_type(part), self.address(addr, offset), ANON);
                    (api.LLVMSetAlignment)(load, self.access_alignment(part, addr, offset, flags.holds));
                    self.regions.mark_load(api, self.context, load, part, flags);
                    value = if at == 0 { self.cast(op::ZEXT, load, whole) } else {
                        let up = self.iconst(8 * kind.bytes(), u64::from(8 * at));
                        self.bin(op::OR, value, self.bin(op::SHL, self.cast(op::ZEXT, load, whole), up))
                    };
                }
                self.cast(
                    if kind.is_signed() { op::SEXT } else { op::ZEXT },
                    self.ordered(value, kind, flags.holds),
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
                let flags = self.f.mem_flags(i);
                let v = self.ordered(v, kind, flags.holds);
                let part = self.parts(kind, flags.holds).unwrap_or(kind);
                for at in (0..kind.bytes()).step_by(part.bytes() as usize) {
                    let offset = offset + at as i32;
                    let v = if at == 0 { v } else { self.bin(op::LSHR, v, self.iconst(8 * kind.bytes(), u64::from(8 * at))) };
                    let store = (api.LLVMBuildStore)(b, self.cast(op::TRUNC, v, self.mem_type(part)), self.address(addr, offset));
                    (api.LLVMSetAlignment)(store, self.access_alignment(part, addr, offset, flags.holds));
                    self.regions.mark(api, store, flags.class);
                }
                return Ok(());
            }
            SymbolAddr { id } if self.contract.callbacks.contains_key(&id) => {
                let (_, name) = &self.contract.callbacks[&id];
                let ptr = (api.LLVMGetNamedFunction)(self.raw, name.as_ptr());
                if ptr == Val::NULL { return Err("local callback body disappeared".into()); }
                self.addresses[out[0].index()] = ptr;
                self.pointer_word(out[0], ptr)
            }
            SymbolAddr { id } if self.contract.data.contains_key(&id) => {
                let (name, align) = &self.contract.data[&id];
                let mut ptr = (api.LLVMGetNamedGlobal)(self.raw, name.as_ptr());
                if ptr == Val::NULL {
                    ptr = (api.LLVMAddGlobal)(self.raw, self.int(8), name.as_ptr());
                    (api.LLVMSetAlignment)(ptr, *align);
                }
                self.addresses[out[0].index()] = ptr;
                self.alignments[out[0].index()] = *align;
                self.pointer_word(out[0], ptr)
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
                    lumen_codegen::atomics::ADD32 => (api.LLVMBuildAtomicRMW)(
                        b,
                        1,
                        self.ptr(self.v(args[0])),
                        self.v(args[1]),
                        7,
                        0,
                    ),
                    lumen_codegen::atomics::COMPARE_EXCHANGE32 => {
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
                        let locals = self.locals;
                        if let Some((decl, abi)) = locals.get(&id) {
                            if decl != sig {
                                return Err(format!("inconsistent signatures for lumen_local_{id}"));
                            }
                            let name = CString::new(format!("lumen_local_{id}")).unwrap();
                            let fun = (api.LLVMGetNamedFunction)(self.raw, name.as_ptr());
                            if fun == Val::NULL || (api.LLVMGlobalGetValueType)(fun) != self.signature(sig, abi) {
                                return Err(format!("missing or changed local LLVM function {id}"));
                            }
                            self.call_results(fun, (api.LLVMGlobalGetValueType)(fun), args, out, abi);
                        } else if let Some(h) = self.contract.functions.get(&id) {
                            if h.sig != *sig {
                                return Err(format!("inconsistent signatures for {}", h.name));
                            }
                            let fun = self.external(&h.name, sig, &h.abi)?;
                            if h.unwind == super::Unwind::Never {
                                self.attribute(fun, c"nounwind");
                            }
                            self.call_results(fun, (api.LLVMGlobalGetValueType)(fun), args, out, &h.abi);
                        } else {
                            let fun = self.external(&format!("lumen_import_{id}"), sig, &Abi::default())?;
                            self.call_results(fun, (api.LLVMGlobalGetValueType)(fun), args, out, &Abi::default());
                        }
                        return Ok(());
                    }
                }
            }
            CallIndirect {
                sig,
                callee,
                ref args,
            } => {
                let sig = &self.f.sigs[sig.index()];
                let known = self.contract.indirect.iter().find(|(s, _)| s == sig);
                let plain = Abi::default();
                let abi = known.map_or(&plain, |(_, abi)| abi);
                self.call_results(self.ptr(self.v(callee)), self.signature(sig, abi), args, out, abi);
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
                ..
            } => {
                let branch = (api.LLVMBuildCondBr)(
                    b,
                    self.condition(cond),
                    self.blocks[then.block.index()],
                    self.blocks[else_.block.index()],
                );
                let first = self.f.blocks[then.block.index()].cold;
                let second = self.f.blocks[else_.block.index()].cold;
                if first != second {
                    (api.LLVMSetMetadata)(branch, self.weights.kind, self.weights.cold[usize::from(second)]);
                }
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
                match &args[..] {
                    [] => (api.LLVMBuildRetVoid)(b),
                    [v] => (api.LLVMBuildRet)(b, self.v(*v)),
                    _ => {
                        let mut vals: Vec<_> = args.iter().map(|&a| self.v(a)).collect();
                        if self.abi.vector_return {
                            (api.LLVMBuildRet)(b, self.pack(&vals))
                        } else {
                            (api.LLVMBuildAggregateRet)(b, vals.as_mut_ptr(), vals.len() as u32)
                        }
                    }
                };
                return Ok(());
            }
        };
        self.values[out[0].index()] = result;
        Ok(())
    }
}
