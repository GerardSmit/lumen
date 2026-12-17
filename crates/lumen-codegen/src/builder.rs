//! Building IR: an insertion cursor plus SSA construction for mutable variables.
//!
//! Front ends describe locals as [`Variable`]s and call [`FunctionBuilder::def_var`] /
//! [`FunctionBuilder::use_var`]; the builder turns them into SSA values and block parameters
//! with the algorithm of Braun et al., "Simple and Efficient Construction of Static Single
//! Assignment Form" (CC 2013). A block must be *sealed* once all its predecessors are known;
//! reads in unsealed blocks create provisional parameters that are completed on sealing.
//! Parameters that turn out to be trivial (every incoming argument is the same value) are left
//! in place and removed by [`crate::opt::simplify_params`].

use crate::ir::*;

/// A front-end mutable variable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Variable(pub u32);

const NO_DEF: u32 = u32::MAX;

struct BlockState {
    sealed: bool,
    /// Whether the block is in the layout yet (`switch_to_block` appends it once).
    laid_out: bool,
    /// Predecessor edges as (block, terminator); one entry per terminator even if it targets
    /// this block twice.
    preds: Vec<(Block, Inst)>,
    /// Current definition of each variable at the end of the block (as far as built).
    defs: Vec<u32>,
    /// Parameters created while unsealed, completed by `seal_block`.
    incomplete: Vec<(Variable, Value)>,
    /// Parameters the front end declared itself (these come first).
    explicit_params: usize,
}

impl BlockState {
    fn new() -> BlockState {
        BlockState {
            sealed: false,
            laid_out: false,
            preds: Vec::new(),
            defs: Vec::new(),
            incomplete: Vec::new(),
            explicit_params: 0,
        }
    }
}

pub struct FunctionBuilder<'a> {
    pub func: &'a mut Function,
    cur: Option<Block>,
    var_types: Vec<Type>,
    blocks: Vec<BlockState>,
    /// Constants defined so far, each once at the top of the entry block (which dominates every
    /// use). The backends rematerialize constants at their uses, so sharing one definition
    /// costs no register pressure and keeps large functions' IR small.
    consts: lumen_common::fasthash::FastMap<(Type, u64), Value>,
    /// Blocks `read` walked through, reused between calls.
    walked: Vec<Block>,
    /// How many of the entry block's first instructions are pooled constants.
    n_consts: usize,
    source: SourcePosition,
}

impl<'a> FunctionBuilder<'a> {
    pub fn new(func: &'a mut Function) -> FunctionBuilder<'a> {
        let mut blocks = Vec::new();
        blocks.resize_with(func.blocks.len(), BlockState::new);
        FunctionBuilder {
            func,
            cur: None,
            var_types: Vec::new(),
            blocks,
            consts: Default::default(),
            walked: Vec::new(),
            n_consts: 0,
            source: SourcePosition::default(),
        }
    }

    // ----- blocks ----------------------------------------------------------------------------

    pub fn create_block(&mut self) -> Block {
        let b = self.func.create_block();
        self.blocks.push(BlockState::new());
        b
    }

    /// Create the entry block with the signature's parameters and switch to it.
    pub fn create_entry_block(&mut self) -> Block {
        let b = self.create_block();
        for ty in self.func.sig.params.clone() {
            self.append_block_param(b, ty);
        }
        self.switch_to_block(b);
        self.seal_block(b);
        b
    }

    /// Declare a parameter on `block`. All explicit parameters must be declared before any
    /// branch to the block is emitted.
    pub fn append_block_param(&mut self, block: Block, ty: Type) -> Value {
        let st = &mut self.blocks[block.index()];
        debug_assert!(
            st.preds.is_empty(),
            "explicit parameter added after a branch"
        );
        debug_assert_eq!(
            st.explicit_params,
            self.func.blocks[block.index()].params.len(),
            "explicit parameter added after an SSA parameter"
        );
        st.explicit_params += 1;
        self.func.append_block_param(block, ty)
    }

    pub fn block_params(&self, block: Block) -> &[Value] {
        &self.func.blocks[block.index()].params
    }

    /// Continue emitting into `block` (appended to the layout on first use).
    pub fn switch_to_block(&mut self, block: Block) {
        let st = &mut self.blocks[block.index()];
        if !st.laid_out {
            st.laid_out = true;
            self.func.layout.push(block);
        }
        self.cur = Some(block);
    }

    pub fn current_block(&self) -> Option<Block> {
        self.cur
    }

    /// Mark the current block rarely executed.
    pub fn mark_cold(&mut self) {
        if let Some(b) = self.cur {
            self.func.blocks[b.index()].cold = true;
        }
    }

    /// Whether the current block already ends in a terminator.
    pub fn is_filled(&self) -> bool {
        match self.cur {
            Some(b) => self.func.terminator(b).is_some(),
            None => true,
        }
    }

    /// Declare that every predecessor of `block` has been emitted.
    pub fn seal_block(&mut self, block: Block) {
        if self.blocks[block.index()].sealed {
            return;
        }
        let incomplete = std::mem::take(&mut self.blocks[block.index()].incomplete);
        for (var, param) in incomplete {
            self.add_param_args(block, var, param);
        }
        self.blocks[block.index()].sealed = true;
    }

    pub fn seal_all_blocks(&mut self) {
        for i in 0..self.blocks.len() {
            self.seal_block(Block(i as u32));
        }
    }

    // ----- variables -------------------------------------------------------------------------

    pub fn declare_var(&mut self, ty: Type) -> Variable {
        self.var_types.push(ty);
        Variable(self.var_types.len() as u32 - 1)
    }

    pub fn var_type(&self, var: Variable) -> Type {
        self.var_types[var.0 as usize]
    }

    pub fn def_var(&mut self, var: Variable, val: Value) {
        let block = self.cur.expect("no current block");
        debug_assert_eq!(
            self.func.value_type(val),
            self.var_type(var),
            "{var:?} type"
        );
        self.set_def(block, var, val);
    }

    pub fn use_var(&mut self, var: Variable) -> Value {
        let block = self.cur.expect("no current block");
        self.read(block, var)
    }

    fn set_def(&mut self, block: Block, var: Variable, val: Value) {
        let defs = &mut self.blocks[block.index()].defs;
        let i = var.0 as usize;
        if defs.len() <= i {
            defs.resize(self.var_types.len().max(i + 1), NO_DEF);
        }
        defs[i] = val.0;
    }

    fn local_def(&self, block: Block, var: Variable) -> Option<Value> {
        match self.blocks[block.index()].defs.get(var.0 as usize) {
            Some(&d) if d != NO_DEF => Some(Value(d)),
            _ => None,
        }
    }

    fn read(&mut self, mut block: Block, var: Variable) -> Value {
        // Walk single-predecessor chains iteratively; record the result on every block visited.
        let base = self.walked.len();
        let val = loop {
            if let Some(v) = self.local_def(block, var) {
                break v;
            }
            let st = &self.blocks[block.index()];
            if !st.sealed {
                let p = self.func.append_block_param(block, self.var_type(var));
                self.blocks[block.index()].incomplete.push((var, p));
                self.set_def(block, var, p);
                break p;
            }
            match st.preds.len() {
                0 => {
                    // Unreachable (or the entry without a definition): any value will do.
                    let v = self.zero_at_entry(self.var_type(var));
                    self.set_def(block, var, v);
                    break v;
                }
                1 => {
                    self.walked.push(block);
                    block = st.preds[0].0;
                }
                _ => {
                    let p = self.func.append_block_param(block, self.var_type(var));
                    self.set_def(block, var, p);
                    self.add_param_args(block, var, p);
                    break p;
                }
            }
        };
        for k in base..self.walked.len() {
            self.set_def(self.walked[k], var, val);
        }
        self.walked.truncate(base);
        val
    }

    /// A zero constant placed at the start of the entry block (dominating every use).
    fn zero_at_entry(&mut self, ty: Type) -> Value {
        let data = match ty {
            Type::I32 | Type::I64 => InstData::Iconst { ty, imm: 0 },
            Type::F32 => InstData::F32const { bits: 0 },
            Type::F64 => InstData::F64const { bits: 0 },
            Type::V128 => InstData::Vzero,
        };
        let inst = self.func.make_inst(data);
        self.func.set_position(inst, self.source);
        let entry = self.func.entry();
        self.func.blocks[entry.index()].insts.insert(0, inst);
        self.func.results(inst)[0]
    }

    /// Append the argument for SSA parameter `param` (for `var`) to every predecessor's branch.
    fn add_param_args(&mut self, block: Block, var: Variable, param: Value) {
        for k in 0..self.blocks[block.index()].preds.len() {
            let (pred, term) = self.blocks[block.index()].preds[k];
            let arg = self.read(pred, var);
            self.func.insts[term.index()].for_each_successor_mut(|call| {
                if call.block == block {
                    call.args.push(arg);
                }
            });
        }
        let _ = param;
    }

    // ----- instructions ----------------------------------------------------------------------

    /// Apply to new instructions only. A shared constant retains its original site.
    pub fn set_source(&mut self, line: u32, column: u16) {
        self.source = SourcePosition { line, column };
    }

    fn push(&mut self, data: InstData) -> Inst {
        let block = self.cur.expect("no current block");
        debug_assert!(
            self.func.terminator(block).is_none(),
            "emitting into a filled block {block}"
        );
        let term = data.is_terminator();
        let inst = self.func.make_inst(data);
        self.func.set_position(inst, self.source);
        self.func.blocks[block.index()].insts.push(inst);
        if term {
            let succs = self.func.insts[inst.index()].successors();
            for (k, c) in succs.iter().enumerate() {
                let s = c.block;
                if succs.iter().take(k).any(|p| p.block == s) {
                    continue;
                }
                debug_assert!(!self.blocks[s.index()].sealed, "branch to sealed {s}");
                self.blocks[s.index()].preds.push((block, inst));
            }
        }
        inst
    }

    fn push1(&mut self, data: InstData) -> Value {
        let inst = self.push(data);
        self.func.results(inst)[0]
    }

    /// Branch arguments for `block`'s explicit parameters; SSA parameters are appended later.
    fn call(&self, block: Block, args: &[Value]) -> BlockCall {
        let st = &self.blocks[block.index()];
        debug_assert_eq!(args.len(), st.explicit_params, "argument count for {block}");
        // SSA parameters already created on an unsealed block are completed on sealing, which
        // also covers this new edge; on a sealed block no new edges may appear.
        BlockCall {
            block,
            args: args.to_vec(),
        }
    }

    /// The pooled constant `data` (of type `ty`, bits `bits`): defined once in the entry block.
    fn konst(&mut self, ty: Type, bits: u64, data: InstData) -> Value {
        if let Some(&v) = self.consts.get(&(ty, bits)) {
            return v;
        }
        let Some(&entry) = self.func.layout.first() else {
            return self.push1(data);
        };
        let inst = self.func.make_inst(data);
        self.func.set_position(inst, self.source);
        self.func.blocks[entry.index()]
            .insts
            .insert(self.n_consts, inst);
        self.n_consts += 1;
        let v = self.func.results(inst)[0];
        self.consts.insert((ty, bits), v);
        v
    }
    pub fn iconst(&mut self, ty: Type, imm: i64) -> Value {
        debug_assert!(ty.is_int());
        let imm = if ty == Type::I32 {
            imm as i32 as i64
        } else {
            imm
        };
        self.konst(ty, imm as u64, InstData::Iconst { ty, imm })
    }
    /// An integer constant of its own (not pooled): for a placeholder patched after building.
    pub fn iconst_unique(&mut self, ty: Type, imm: i64) -> Value {
        debug_assert!(ty.is_int());
        let imm = if ty == Type::I32 {
            imm as i32 as i64
        } else {
            imm
        };
        self.push1(InstData::Iconst { ty, imm })
    }
    /// Load a relocatable address from a native AOT image's GOT.
    pub fn symbol_addr(&mut self, id: u32) -> Value {
        self.push1(InstData::SymbolAddr { id })
    }
    pub fn f32const(&mut self, v: f32) -> Value {
        self.f32const_bits(v.to_bits())
    }
    pub fn f64const(&mut self, v: f64) -> Value {
        self.f64const_bits(v.to_bits())
    }
    pub fn f32const_bits(&mut self, bits: u32) -> Value {
        self.konst(Type::F32, bits as u64, InstData::F32const { bits })
    }
    pub fn f64const_bits(&mut self, bits: u64) -> Value {
        self.konst(Type::F64, bits, InstData::F64const { bits })
    }
    pub fn unary(&mut self, op: UnaryOp, arg: Value) -> Value {
        self.push1(InstData::Unary { op, arg })
    }
    pub fn binary(&mut self, op: BinaryOp, a: Value, b: Value) -> Value {
        debug_assert_eq!(self.func.value_type(a), self.func.value_type(b), "{op:?}");
        self.push1(InstData::Binary { op, args: [a, b] })
    }
    /// Address of element `index` in a fixed-stride array. The caller establishes
    /// bounds and converts the index to the base pointer's width.
    pub fn scaled_addr(&mut self, base: Value, index: Value, stride: i64) -> Value {
        let ty = self.func.value_type(base);
        debug_assert!(ty.is_int() && self.func.value_type(index) == ty);
        let stride = if ty == Type::I32 {
            stride as u32 as i64
        } else {
            stride
        };
        let offset = match stride {
            0 => return base,
            1 => index,
            n if (n as u64).is_power_of_two() => {
                let shift = self.iconst(ty, n.trailing_zeros() as i64);
                self.binary(BinaryOp::Ishl, index, shift)
            }
            n => {
                let size = self.iconst(ty, n);
                self.binary(BinaryOp::Imul, index, size)
            }
        };
        self.binary(BinaryOp::Iadd, base, offset)
    }

    /// Continue on a nonzero condition. The continuation has one predecessor,
    /// so sealing it immediately avoids intermediate SSA parameters for locals.
    pub fn guard(&mut self, ok: Value, miss: Block) {
        let next = self.create_block();
        self.brif(ok, next, &[], miss, &[]);
        self.seal_block(next);
        self.switch_to_block(next);
    }

    /// Unsigned bounds check. Negative signed indices also miss for lengths
    /// within the signed range. Keep the comparison visible to range analysis.
    pub fn guard_in_bounds(&mut self, index: Value, len: Value, miss: Block) {
        let ok = self.icmp(IntCC::Ult, index, len);
        self.guard(ok, miss);
    }

    /// Convert a numeric array key to a signed integer, branching to `miss`
    /// on fractions, NaNs or overflow. The caller still checks array bounds.
    pub fn index_from_f64(&mut self, index: Value, ty: Type, miss: Block) -> Value {
        debug_assert_eq!(self.func.value_type(index), Type::F64);
        debug_assert!(ty.is_int());
        // Every signed I32 is exactly representable. This shortcut would lose
        // the rounding of an I64 outside the F64 significand's range.
        if let Some(arg) = self.func.exact_i32_source(index) {
            return if ty == Type::I32 {
                arg
            } else {
                self.convert(ConvOp::Sext, ty, arg)
            };
        }
        let i = self.convert(ConvOp::ToSintSat, ty, index);
        let back = self.convert(ConvOp::FromSint, Type::F64, i);
        let mut exact = self.fcmp(FloatCC::Eq, back, index);
        if ty == Type::I64 {
            // i64::MAX rounds up to 2^63 when converted back to F64.
            let max = self.iconst(ty, i64::MAX);
            let unsaturated = self.icmp(IntCC::Ne, i, max);
            exact = self.binary(BinaryOp::Band, exact, unsaturated);
        }
        self.guard(exact, miss);
        i
    }

    pub fn vector_binary(&mut self, op: VectorOp, a: Value, b: Value) -> Value {
        self.push1(InstData::VectorBinary { op, args: [a, b] })
    }
    /// A 128-bit constant from its little-endian bytes.
    pub fn vconst(&mut self, bits: u128) -> Value {
        if bits == 0 {
            return self.push1(InstData::Vzero);
        }
        self.push1(InstData::Vconst {
            lo: bits as u64,
            hi: (bits >> 64) as u64,
        })
    }
    pub fn vsplat(&mut self, lane: Lane, arg: Value) -> Value {
        debug_assert_eq!(self.func.value_type(arg), lane.ty());
        self.push1(InstData::Vsplat { lane, arg })
    }
    pub fn vextract(&mut self, lane: Lane, idx: u8, arg: Value) -> Value {
        self.push1(InstData::Vextract { lane, idx, arg })
    }
    pub fn prefetch(&mut self, addr: Value, offset: i32) {
        self.push(InstData::Prefetch { addr, offset });
    }
    pub fn vector_select(&mut self, mask: Value, a: Value, b: Value) -> Value {
        let yes = self.vector_binary(VectorOp::And, mask, a);
        let no = self.vector_binary(VectorOp::AndNot, b, mask);
        self.vector_binary(VectorOp::Or, yes, no)
    }
    /// Signed I32 (or I64 add / sub) arithmetic returning `(wrapped_result, overflow)`.
    pub fn checked_binary(&mut self, op: CheckedOp, a: Value, b: Value) -> (Value, Value) {
        let inst = self.push(InstData::CheckedBinary { op, args: [a, b] });
        let results = self.func.results(inst);
        (results[0], results[1])
    }
    pub fn icmp(&mut self, cc: IntCC, a: Value, b: Value) -> Value {
        self.push1(InstData::IntCmp { cc, args: [a, b] })
    }
    pub fn fcmp(&mut self, cc: FloatCC, a: Value, b: Value) -> Value {
        self.push1(InstData::FloatCmp { cc, args: [a, b] })
    }
    pub fn select(&mut self, cond: Value, if_true: Value, if_false: Value) -> Value {
        self.push1(InstData::Select {
            cond,
            if_true,
            if_false,
        })
    }
    pub fn convert(&mut self, op: ConvOp, to: Type, arg: Value) -> Value {
        self.push1(InstData::Convert { op, to, arg })
    }
    /// Copy an already guarded, plain-memory value in four-byte units,
    /// or zero it when no source is supplied. Snapshot before writing to
    /// preserve memmove semantics for overlapping ranges. See MemFlags::packable.
    pub fn copy_words(&mut self, dst: Value, offset: i32, src: Option<(Value, i32)>, bytes: u8) {
        assert_eq!(bytes % 4, 0);
        let flags = MemFlags::DEFAULT.packable();
        let mut chunks = Vec::with_capacity((bytes as usize).div_ceil(8));
        for i in (0..bytes as i32).step_by(8) {
            let kind = if bytes as i32 - i >= 8 {
                MemKind::I64
            } else {
                MemKind::I32
            };
            let value = match src {
                Some((p, off)) => self.load_with(kind, p, off + i, flags),
                None => self.iconst(kind.ty(), 0),
            };
            chunks.push((kind, value, i));
        }
        for (kind, value, i) in chunks {
            self.store_with(kind, dst, value, offset + i, flags);
        }
    }

    pub fn load(&mut self, kind: MemKind, addr: Value, offset: i32) -> Value {
        self.push1(InstData::Load { kind, addr, offset })
    }
    pub fn store(&mut self, kind: MemKind, addr: Value, value: Value, offset: i32) {
        self.push(InstData::Store {
            kind,
            addr,
            value,
            offset,
        });
    }
    /// [`FunctionBuilder::load`] with alias class and speculation flags.
    pub fn load_with(&mut self, kind: MemKind, addr: Value, offset: i32, flags: MemFlags) -> Value {
        let inst = self.push(InstData::Load { kind, addr, offset });
        self.func.set_mem_flags(inst, flags);
        self.func.results(inst)[0]
    }
    pub fn store_with(
        &mut self,
        kind: MemKind,
        addr: Value,
        value: Value,
        offset: i32,
        flags: MemFlags,
    ) {
        let inst = self.push(InstData::Store {
            kind,
            addr,
            value,
            offset,
        });
        self.func.set_mem_flags(inst, flags);
    }
    /// A call with its own effects, overriding the callee's (see [`Function::set_func_effects`]).
    pub fn call_fn_with(
        &mut self,
        func: FuncRef,
        args: &[Value],
        effects: CallEffects,
    ) -> Vec<Value> {
        let inst = self.push(InstData::Call {
            func,
            args: args.to_vec(),
        });
        self.func.set_call_effects(inst, effects);
        self.func.results(inst).to_vec()
    }
    pub fn call_indirect_with(
        &mut self,
        sig: SigRef,
        callee: Value,
        args: &[Value],
        effects: CallEffects,
    ) -> Vec<Value> {
        let inst = self.push(InstData::CallIndirect {
            sig,
            callee,
            args: args.to_vec(),
        });
        self.func.set_call_effects(inst, effects);
        self.func.results(inst).to_vec()
    }
    pub fn call_fn(&mut self, func: FuncRef, args: &[Value]) -> Vec<Value> {
        let inst = self.push(InstData::Call {
            func,
            args: args.to_vec(),
        });
        self.func.results(inst).to_vec()
    }
    pub fn call_indirect(&mut self, sig: SigRef, callee: Value, args: &[Value]) -> Vec<Value> {
        let inst = self.push(InstData::CallIndirect {
            sig,
            callee,
            args: args.to_vec(),
        });
        self.func.results(inst).to_vec()
    }
    pub fn trap(&mut self, code: u32) {
        self.push(InstData::Trap { code });
    }
    pub fn trap_if(&mut self, cond: Value, code: u32) {
        self.push(InstData::TrapIf { cond, code });
    }
    pub fn jump(&mut self, block: Block, args: &[Value]) {
        let dest = self.call(block, args);
        self.push(InstData::Jump { dest });
    }
    pub fn brif(
        &mut self,
        cond: Value,
        then: Block,
        then_args: &[Value],
        else_: Block,
        else_args: &[Value],
    ) {
        let then = self.call(then, then_args);
        let else_ = self.call(else_, else_args);
        self.push(InstData::Brif { cond, then, else_ });
    }
    pub fn br_table(
        &mut self,
        index: Value,
        targets: &[(Block, Vec<Value>)],
        default: (Block, &[Value]),
    ) {
        let targets = targets.iter().map(|(b, a)| self.call(*b, a)).collect();
        let default = self.call(default.0, default.1);
        self.push(InstData::BrTable {
            index,
            targets,
            default,
        });
    }
    pub fn ret(&mut self, args: &[Value]) {
        self.push(InstData::Return {
            args: args.to_vec(),
        });
    }

    /// Seal every block and check that every block in the layout is terminated.
    pub fn finish(mut self) {
        self.seal_all_blocks();
        for &b in &self.func.layout {
            assert!(
                self.func.terminator(b).is_some(),
                "{} ends without a terminator",
                b
            );
        }
    }
}
