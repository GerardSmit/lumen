//! IL to shared register bytecode.
//!
//! One method at a time, on its first call. The translator walks the instruction stream once,
//! tracking the types of the evaluation stack (`stack`), which IL guarantees are the same on every
//! path into a join point (ECMA-335 III.1.7.5: the stack is empty at the target of a backward
//! branch that follows an unconditional transfer). Registers:
//!
//! ```text
//! 0 .. nargs               arguments (the callee's frame starts at its first argument)
//! nargs .. nargs+nlocals   locals
//! S = nargs+nlocals        evaluation stack: depth d is register S+d
//! W = S+max_stack+2        call window: callee at W, arguments at W+1.., results from W
//! ```
//!
//! Types are exact. `int64` and `float64` `+ - *` and the signed compare-and-branches use the core
//! ops (the JIT's `Int` / `Num` kinds); `int32` and `native int` arithmetic, unsigned and checked
//! forms, shifts, bit operations, conversions and the compares that produce a value (`ceq`,
//! `clt`, `cgt`: an `int32` 0 / 1, not the VM's boolean) use the typed extension ops of `extops`.
//! A conditional branch backwards is a forward branch over a `JumpBack`, so every loop has the
//! header the tier counters and the JIT's loop entries key on.

mod accessor;
mod boxed;
pub(crate) mod record;
mod dynamic;
mod eh;
mod generic;
mod local_array;
pub use generic::NEEDS_EXACT;
mod stack;
pub(crate) mod facts;
mod promote;
mod valuetypes;
mod wide;

use std::collections::HashMap;
use std::rc::Rc;

use cildec::{Instruction, OpCode, Operand, TableId};
use lumen_vm::bytecode::{Builder, Closure, Label, Lang, Op};

use crate::exceptions::EhTables;
use crate::extops::{self, conv, AOp, Cond};
use crate::generics::GenericArgs;
use crate::metadata::assembly::Result;
use crate::metadata::{AsmId, IlBody, SigType};
use crate::runtime::Runtime;
use crate::types::CallTarget;
use crate::types::{FieldId, MethodId, TokenHandle, TypeId};
use crate::value::{Value, W};
use stack::{promote, Ent, Kind, Loc};
use valuetypes::Home;

pub use stack::Kind as StackKind;
#[cfg(feature = "llvm")]
pub(crate) use accessor::accessor_candidate;
pub(crate) use accessor::managed_error;

/// Language data on every prototype.
pub struct CilProto {
    pub method: MethodId,
    /// `(constant index, lookup index)` of the operands that depend on a shared generic
    /// parameter: the constant holds the lookup until a code variant replaces it with the
    /// resolved value (`crate::generics::proto_for`).
    pub lookups: Vec<(u32, u32)>,
    pub eh: EhTables,
}

/// What a constant of a method stands for. Equal constants share a table entry.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Const {
    Null,
    I4(i32),
    I8(i64),
    NInt(i64),
    Ptr(usize),
    R4(u32),
    R8(u64),
    /// The managed descriptor stored in a runtime handle.
    Handle(TokenHandle),
    /// The number of a type.
    TypeId(TypeId),
    Method(MethodId),
    /// The code of an async method behind its thunk.
    Body(MethodId),
    Icall(Box<str>),
    /// The address of an `[UnmanagedCallersOnly]` method.
    #[cfg(feature = "interop")]
    Entry(MethodId),
    /// The address of the initial data of a field, `len` bytes or more.
    Data { field: FieldId, len: usize, addr: usize },
    Lookup(u32),
}

impl Const {
    fn number(v: &Value) -> Const {
        match *v {
            Value::I4(W(x)) => Const::I4(x),
            Value::R4(W(x)) => Const::R4(x.to_bits()),
            Value::I8(x) => Const::I8(x),
            Value::NInt(x) => Const::NInt(x),
            Value::Ptr(x) => Const::Ptr(x),
            Value::R8(x) => Const::R8(x.to_bits()),
            Value::Null => Const::Null,
            _ => unreachable!("not a number: {v:?}"),
        }
    }
}

/// Registers are 8-bit operands; frames this crate builds stay below this.
const MAX_FRAME: usize = 250;

pub fn translate(rt: &mut Runtime, method: MethodId) -> Result<lumen_vm::bytecode::Proto<Runtime>> {
    translate_in(rt, method, GenericArgs::default())
}

/// Translate the IL of `method` for the generic context `args` (the canonical instantiation
/// when code is shared, see `crate::generics`).
pub fn translate_in(rt: &mut Runtime, method: MethodId, args: GenericArgs) -> Result<lumen_vm::bytecode::Proto<Runtime>> {
    // A monitor call must enter the managed Lock on this VM stack.
    // Reconstruct that adapter instead of caching a raw object-header IL body.
    if let Some(p) = rt.monitor_thunk(method)? {
        return Ok(p);
    }
    if !rt.image_wanted() || rt.debug.attached() {
        return translate_fresh(rt, method, &args, &mut Vec::new());
    }
    if let Some(r) = rt.translated(method, &args) {
        return r;
    }
    let mut consts = Vec::new();
    let r = translate_fresh(rt, method, &args, &mut consts);
    rt.record_translation(method, &args, &r, &consts);
    r
}

/// Translate the IL; `consts` receives the index and meaning of the prototype's constants.
fn translate_fresh(rt: &mut Runtime, method: MethodId, args: &GenericArgs, consts: &mut Vec<(u32, Const)>) -> Result<lumen_vm::bytecode::Proto<Runtime>> {
    let (asm_id, rid, name) = method_source(rt, method);
    let asm = rt.ts.universe.get(asm_id).clone();
    let (body, bindings) = match IlBody::decode(&asm, rid)? {
        Some(body) => (body, Vec::new()),
        None => accessor::generate(rt, method, args)?.ok_or_else(|| format!("{name} has no IL body"))?,
    };
    let body = Rc::new(body);
    let mut force_frame = false;
    let mut far_branches = false;
    let mut pin_hint = 0usize;
    let mut joins = HashMap::new();
    loop {
        let body = body.clone();
        let mut t = Translator::new(rt, method, asm_id, body, &name, args.clone(), None, force_frame, pin_hint)?;
        t.far_branches = far_branches;
        t.joins = joins;
        let result = t.run_bound(&bindings);
        joins = std::mem::take(&mut t.joins);
        match result {
            Err(e) if e == ops::NEEDS_JOIN => continue,
            Err(e) if e.contains(ops::NEEDS_FAR) && !far_branches => {
                far_branches = true;
                continue;
            }
            Err(e) if e.contains(valuetypes::NEEDS_FRAME) && !force_frame => {
                force_frame = true;
                continue;
            }
            Err(e) => return Err(e),
            Ok(()) => {}
        }
        if t.pins_needed > pin_hint {
            pin_hint = t.pins_needed;
            continue;
        }
        let filters = t.build_filters(&name)?;
        t.frame_patches()?;
        t.promote_structs();
        if t.rt.image_wanted() {
            *consts = t.named_consts();
        }
        let p = t.finish(&name, filters)?;
        // Preserve the signature in recorded images even when this build
        // only interprets. Skip the masks on a normal interpreter call.
        if cfg!(feature = "jit") || rt.image_wanted() {
            facts::prepare(rt, method, &p);
        }
        return Ok(p);
    }
}

fn method_source(rt: &Runtime, method: MethodId) -> (AsmId, u32, String) {
    let md = rt.ts.method(method);
    (md.asm, md.rid, format!("{}::{}", rt.ts.ty(md.owner).name, md.name))}

struct Translator<'a> {
    rt: &'a mut Runtime,
    mid: MethodId,
    asm: AsmId,
    b: Builder<Runtime>,
    body: Rc<IlBody>,
    nargs: usize,
    arg_kinds: Vec<Kind>,
    local_kinds: Vec<Kind>,
    locals: Vec<SigType>,
    s: usize,
    w: usize,
    stack: Vec<Ent>,
    consts: HashMap<Const, u32>,
    /// The constants copied in with inlined bodies.
    inlined: Vec<(u32, Const)>,
    leaders: Vec<bool>,
    pc_of: Vec<usize>,
    emitted: Vec<bool>,
    pending: Vec<(Label, usize)>,
    far_branches: bool,
    label_state: HashMap<usize, Vec<Kind>>,
    /// Numeric stack slots that arrive with two different physical tags.
    joins: HashMap<usize, Vec<(usize, Kind)>>,
    retry_join: bool,
    reachable: bool,
    last_def: Option<(usize, u8, usize)>,
    max_window: usize,
    returns: bool,
    ret_kind: Option<Kind>,
    g: generic::GState,
    eh: eh::Eh,
    filter: Option<(usize, usize)>,
    async_body: bool,
    unhoisted: Vec<u8>,
    skip: usize,
    /// The callvirt EqualityComparer<T>.Equals (instruction index) a preceding get_Default call was folded into.
    devirt_equals: Option<usize>,
    homes: Vec<Home>,
    /// Private value-type temporaries, including results of inlined constructors.
    struct_temps: Vec<(u32, TypeId)>,
    /// Replacements for private records and boxes, in IL index order.
    private_values: Vec<(usize, boxed::Replacement)>,
    /// Proven nonescaping arrays and their direct element accesses.
    local_arrays: Vec<(usize, local_array::Replacement)>,
    /// Compact numeric buffers eligible for ordinary frame promotion.
    numeric_arrays: Vec<(u32, TypeId, usize)>,
    /// Struct locals a load copies instead of aliasing: the ones written more than once or through an address.
    copy_locals: Vec<bool>,
    has_frame: bool,
    /// Registers that keep the base objects of interior pointers alive (see `pin`).
    pin_base: usize,
    pin_hint: usize,
    pin_total: usize,
    pins_used: usize,
    pins_needed: usize,
    /// Whether a pointer into one of this method's objects can leave it (a `ref` or `ref struct`
    /// result or `this`).
    transfers: bool,
    anchor: u8,
    block_size: u32,
    block_refs: Vec<u32>,
    frame_pc: Option<usize>,
    frame_end_pcs: Vec<usize>,
    frame_trim_pcs: Vec<usize>,
    ret_ty: Option<crate::types::TypeId>,
    constrained: Option<crate::types::TypeId>,
    cur_insn: usize,
    /// Suppress recursive speculation while translating an inline candidate.
    in_candidate: bool,
}

impl Translator<'_> {
    /// A straight-line escape proof must know exactly which operands an
    /// instruction consumes, including the receiver of an instance call.
    fn private_effect(
        rt: &mut Runtime,
        asm: AsmId,
        args: &GenericArgs,
        ins: &Instruction,
    ) -> Option<(usize, usize, Option<MethodId>)> {
        use cildec::FlowControl;
        let info = ins.info();
        let op = ins.opcode.canonical();
        let mut method = None;
        let (pops, pushes) = match info.flow {
            FlowControl::Next => (info.pop.count()? as usize, info.push.count()? as usize),
            FlowControl::Call if matches!(op, OpCode::Call | OpCode::Callvirt | OpCode::Newobj) => {
                let Operand::Method(m) = ins.operand else { return None };
                let target = rt.ts.resolve_callee_in(asm, m, args).ok()?;
                let sig = match &target {
                    CallTarget::Method(m) => {
                        method = Some(*m);
                        let md = rt.ts.method(*m);
                        md.check_sig().ok()?;
                        md.sig()
                    }
                    CallTarget::Icall { sig, .. } | CallTarget::ArrayMethod { sig, .. } => sig,
                };
                if sig.vararg {
                    return None;
                }
                if op == OpCode::Newobj {
                    (sig.params.len(), 1)
                } else {
                    (sig.arg_count(), usize::from(sig.returns_value()))
                }
            }
            _ => return None,
        };
        Some((pops, pushes, method))
    }
}

fn kind_of(rt: &mut Runtime, asm: AsmId, t: &SigType) -> Result<Kind> {
    Ok(match t {
        SigType::Bool | SigType::Char | SigType::I1 | SigType::U1 | SigType::I2 | SigType::U2 | SigType::I4 | SigType::U4 => Kind::I4,
        SigType::I8 | SigType::U8 => Kind::I8,
        SigType::R4 => Kind::R4,
        SigType::R8 => Kind::R8,
        SigType::IntPtr | SigType::UIntPtr => Kind::NI,
        SigType::String | SigType::Object | SigType::Class(_) | SigType::Array(..) | SigType::SzArray(_) => Kind::Ref,
        SigType::GenericInst { value_type: false, .. } => Kind::Ref,
        SigType::ByRef(_) | SigType::Ptr(_) | SigType::FnPtr(_) => Kind::Ptr,
        SigType::ValueType(tok) => {
            let t = rt.ts.type_of_token(asm, *tok)?;
            generic::kind_of_type(rt, t)?
        }
        SigType::Type(t) => generic::kind_of_type(rt, *t)?,
        SigType::GenericInst { .. } => {
            let t = rt.ts.type_of_sig_in(asm, t, &GenericArgs::default())?;
            generic::kind_of_type(rt, t)?
        }
        SigType::Var(_) | SigType::MVar(_) => return Err("unbound generic parameter".into()),
        SigType::TypedRef => Kind::Val,
        SigType::Void => return Err(format!("{t:?} is not a value type of the stack")),
    })
}

impl<'a> Translator<'a> {
    /// `filter`: translate only the instructions `[start, end)` of a filter block, as a proto
    /// taking the frame's arguments and locals and then the exception.
    fn new(rt: &'a mut Runtime, mid: MethodId, asm: AsmId, body: Rc<IlBody>, name: &str, args: GenericArgs, filter: Option<(usize, usize)>, force_frame: bool, pin_hint: usize) -> Result<Self> {
        let md = rt.ts.method(mid);
        let sig = std::rc::Rc::new(crate::generics::subst_method_sig(md.sig(), &args));
        let locals: Vec<SigType> = body.locals.iter().map(|l| crate::generics::subst(l, &args)).collect();
        let mut arg_kinds = Vec::new();
        if sig.has_this {
            let owner = rt.ts.method(mid).owner;
            arg_kinds.push(if rt.ts.ty(owner).kind == crate::types::TypeKind::Struct { Kind::Ptr } else { Kind::Ref });
        }
        for p in &sig.params {
            arg_kinds.push(kind_of(rt, asm, p)?);
        }
        let mut local_kinds = Vec::new();
        for l in &locals {
            local_kinds.push(kind_of(rt, asm, l)?);
        }
        let async_body = crate::async_rt::is_async(rt, mid);
        let ret_kind = if async_body {
            match crate::async_rt::body_result(&sig.ret) {
                Some(t) => Some(kind_of(rt, asm, &t.clone())?),
                None => None,
            }
        } else if sig.returns_value() {
            Some(kind_of(rt, asm, &sig.ret)?)
        } else {
            None
        };
        let nargs = arg_kinds.len();
        let scan = valuetypes::scan(&body, nargs);
        let pin_total = pin_hint;
        let pin_hint = pin_total.min(pins::MAX_PINS);
        // Filters, debug and suspended frames depend on fixed local indices.
        // A wide call streams arguments into the call window as they are
        // evaluated, without a second copy occupying the evaluation stack.
        let spillable = body.handlers.is_empty() && !async_body && filter.is_none() && !rt.debug.attached();
        let declared = body.max_stack as usize;
        let eval = if spillable && declared + pin_hint + 11 > MAX_FRAME { MAX_FRAME / 2 } else { declared };
        let mut anchor = nargs + local_kinds.len();
        let limit = MAX_FRAME.saturating_sub(pin_hint + eval + 11);
        if anchor > limit && spillable {
            // A whole argument list that won't fit uses the VM's variable
            // argument area. Copy into typed homes (including i1/i2 narrowing)
            // before reusing the call window. Otherwise spill just the excess locals.
            anchor = if nargs > limit && arg_kinds.iter().all(|k| k.is_int() || k.is_float()) {
                0
            } else {
                limit.max(nargs)
            };
        }
        let pin_base = anchor + 1;
        let s = pin_base + pin_hint;
        let eh = if filter.is_some() { eh::Eh::default() } else { eh::Eh::analyze(rt, asm, &body, &args, s + eval + 2)? };
        let w = s + eval + 2 + eh.reg_count();
        if w + 8 > MAX_FRAME {
            return Err(format!("{name}: frame too large ({w} registers); wide frames are not supported yet"));
        }
        let leaders = Self::find_leaders(&body);
        let g = generic::GState::new(rt, asm, &body, args, &leaders);
        let unhoisted = if async_body {
            locals.iter().enumerate().filter(|(_, t)| matches!(t, SigType::ByRef(_))).map(|(i, _)| (nargs + i) as u8).collect()
        } else {
            Vec::new()
        };
        let n = body.insns.len();
        let nparams = if filter.is_some() { s + 1 } else { nargs.min(anchor) };
        let mut label_state = HashMap::new();
        for (i, kinds) in eh.entry_states() {
            if i < n {
                label_state.insert(i, kinds);
            }
        }
        let mut leaders = leaders;
        for &i in label_state.keys() {
            leaders[i] = true;
        }
        let stack = if filter.is_some() { vec![Ent::new(Kind::Ref, Loc::Slot)] } else { Vec::new() };
        let mut t = Translator {
            rt,
            mid,
            asm,
            // Keep any optional managed varargs below the callee's register
            // window. They remain roots until the call returns.
            b: Builder::new(name, nparams as u8, nargs > anchor || (sig.vararg && filter.is_none())),
            nargs,
            arg_kinds,
            locals,
            local_kinds,
            s,
            w,
            stack,
            consts: HashMap::new(),
            inlined: Vec::new(),
            leaders,
            pc_of: vec![0; n + 1],
            emitted: vec![false; n + 1],
            pending: Vec::new(),
            far_branches: false,
            label_state,
            joins: HashMap::new(),
            retry_join: false,
            reachable: true,
            last_def: None,
            max_window: 0,
            returns: ret_kind.is_some(),
            ret_kind,
            g,
            eh,
            filter,
            async_body,
            unhoisted,
            skip: 0,
            devirt_equals: None,
            homes: Vec::new(),
            struct_temps: Vec::new(),
            private_values: Vec::new(),
            local_arrays: Vec::new(),
            numeric_arrays: Vec::new(),
            copy_locals: Vec::new(),
            has_frame: false,
            anchor: anchor as u8,
            pin_base,
            pin_hint,
            pin_total,
            pins_used: 0,
            pins_needed: 0,
            transfers: false,
            block_size: 0,
            block_refs: Vec::new(),
            frame_pc: None,
            frame_end_pcs: Vec::new(),
            frame_trim_pcs: Vec::new(),
            ret_ty: None,
            constrained: None,
            cur_insn: 0,
            in_candidate: false,
            body,
        };
        t.plan_private_values(&scan);
        t.plan_local_arrays(&scan);
        let frame = force_frame || !t.local_arrays.is_empty() || !t.private_values.is_empty();
        t.setup_homes(&scan, frame)?;
        t.transfers = t.filter.is_none() && t.rt.sig_transfers(mid);
        if !t.async_body && t.ret_kind == Some(Kind::Val) {
            let asm = t.asm;
            let ret = t.rt.ts.method(mid).sig().ret.clone();
            t.ret_ty = Some(t.struct_type_of(asm, &ret)?);
        }
        Ok(t)
    }

    fn find_leaders(body: &IlBody) -> Vec<bool> {
        let mut leaders = vec![false; body.insns.len() + 1];
        for f in &body.insns {
            let targets: Vec<u32> = match &f.instruction.operand {
                Operand::BranchTarget(t) => vec![*t],
                Operand::Switch(ts) => ts.clone(),
                _ => continue,
            };
            for t in targets {
                if let Some(&i) = body.index_of.get(&t) {
                    leaders[i] = true;
                }
            }
        }
        leaders
    }

    // ---- registers and the abstract stack ----------------------------------------------------

    fn reg(&self, n: usize) -> Result<u8> {
        if n >= MAX_FRAME {
            return Err("register out of range".into());
        }
        Ok(n as u8)
    }

    fn slot(&self, depth: usize) -> Result<u8> {
        if self.s + depth >= self.w && self.w < self.s + self.body.max_stack as usize + 2 {
            return Err("evaluation stack exceeds the reduced register window".into());
        }
        self.reg(self.s + depth)
    }

    fn arg_reg(&self, i: usize) -> Result<u8> {
        self.reg(i)
    }

    fn local_reg(&self, i: usize) -> Result<u8> {
        self.reg(self.nargs + i)
    }

    fn push_slot(&mut self, kind: Kind) -> Result<u8> {
        let r = self.slot(self.stack.len())?;
        self.stack.push(Ent::new(kind, Loc::Slot));
        Ok(r)
    }

    fn push_alias(&mut self, kind: Kind, reg: u8) {
        self.stack.push(Ent::new(kind, Loc::Reg(reg)));
    }

    fn pop(&mut self) -> Result<(Ent, u8)> {
        let depth = self.stack.len().checked_sub(1).ok_or("evaluation stack underflow")?;
        self.box_now(depth)?;
        self.pop_plain()
    }

    /// [`Self::pop`], but the plain value of a box that does not exist yet.
    fn pop_plain(&mut self) -> Result<(Ent, u8)> {
        let mut e = self.stack.pop().ok_or("evaluation stack underflow")?;
        if let Some((_, kind)) = e.boxed.take() {
            e.kind = kind;
        }
        let r = match e.loc {
            Loc::Slot => self.slot(self.stack.len())?,
            Loc::Reg(r) => r,
        };
        Ok((e, r))
    }

    /// Contiguous inputs for an extension, starting `offset` slots above
    /// the remaining stack. Reuse an existing range when possible. Otherwise
    /// materialize only aliases into their own (now popped) stack slots.
    /// Locals and arguments are below S and cannot overlap these writes.
    fn operand_range(&mut self, offset: usize, values: &mut [(Ent, u8)]) -> Result<u8> {
        let &(_, first) = values.first().ok_or("empty operand range")?;
        if values.iter().enumerate().all(|(i, &(_, r))| usize::from(r) == usize::from(first) + i) {
            return Ok(first);
        }
        let depth = self.stack.len() + offset;
        for (i, (e, r)) in values.iter_mut().enumerate() {
            let dst = self.slot(depth + i)?;
            self.mov(dst, *r);
            e.loc = Loc::Slot;
            *r = dst;
        }
        self.slot(depth)
    }

    /// Release a consumed evaluation-stack reference after its last read.
    /// Aliases are still owned by the source local/argument. Interior
    /// pointers keep their independent owners below S in the pin area.
    fn release_popped(&mut self, (e, r): (Ent, u8)) {
        if e.kind == Kind::Ref && e.loc == Loc::Slot && (self.s + self.stack.len()..self.w).contains(&usize::from(r)) {
            self.b.abc(Op::LoadNil, r, 0, 0);
            self.last_def = None;
        }
    }

    /// Allocate the box at `depth` if that has not happened yet.
    fn box_now(&mut self, depth: usize) -> Result<()> {
        let e = self.stack[depth];
        if let Some((t, _)) = e.boxed {
            let dst = self.slot(depth)?;
            let src = match e.loc {
                Loc::Slot => dst,
                Loc::Reg(r) => r,
            };
            self.ext2(extops::BOX, dst, src, 0, t.0);
            self.stack[depth] = Ent::new(Kind::Ref, Loc::Slot);
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        for d in 0..self.stack.len() {
            self.box_now(d)?;
            if let Loc::Reg(r) = self.stack[d].loc {
                let dst = self.slot(d)?;
                self.b.abc(Op::Move, dst, r, 0);
                self.stack[d].loc = Loc::Slot;
            }
        }
        Ok(())
    }

    fn spill_aliases_of(&mut self, reg: u8) -> Result<bool> {
        let mut any = false;
        for d in 0..self.stack.len() {
            if self.stack[d].loc == Loc::Reg(reg) {
                let dst = self.slot(d)?;
                self.b.abc(Op::Move, dst, reg, 0);
                self.stack[d].loc = Loc::Slot;
                any = true;
            }
        }
        Ok(any)
    }

    fn kinds(&self) -> Vec<Kind> {
        self.stack.iter().map(|e| e.kind).collect()
    }

    // ---- emission helpers --------------------------------------------------------------------

    /// The constants of the pool by index.
    fn named_consts(&mut self) -> Vec<(u32, Const)> {
        let mut out = std::mem::take(&mut self.inlined);
        out.extend(self.consts.drain().map(|(c, k)| (k, c)));
        out
    }

    fn konst(&mut self, key: Const, v: Value) -> u32 {
        if let Some(&k) = self.consts.get(&key) {
            return k;
        }
        let k = self.b.konst(v);
        self.consts.insert(key, k);
        k
    }

    fn def_start(&self) -> usize {
        self.b.pc()
    }

    fn def_end(&mut self, start: usize, dst: u8) {
        self.last_def = Some((start, dst, self.b.pc()));
    }

    /// Load a number or null: a constant that is its own identity.
    fn load_number(&mut self, dst: u8, v: Value) {
        self.load_const(dst, Const::number(&v), v);
    }

    fn load_const(&mut self, dst: u8, key: Const, v: Value) {
        let k = self.konst(key, v);
        let s = self.def_start();
        self.b.load_k(dst, k);
        self.def_end(s, dst);
    }

    fn mov(&mut self, dst: u8, src: u8) {
        if dst != src {
            let s = self.def_start();
            self.b.abc(Op::Move, dst, src, 0);
            self.def_end(s, dst);
        }
    }

    fn abc(&mut self, op: Op, dst: u8, x: u8, y: u8) {
        let s = self.def_start();
        self.b.abc(op, dst, x, y);
        self.def_end(s, dst);
    }

    fn ext2(&mut self, op: u8, dst: u8, x: u8, y: u8, aux: u32) {
        let s = self.def_start();
        // A fixed-size copy can carry its byte count in the unused C operand.
        // Leave bulk copies and layouts containing managed references to the helper.
        let y = if matches!(op, extops::COPY | extops::TAKE | extops::ZERO) && aux & (extops::BLOCK | extops::ELEMS) == 0 {
            let td = self.rt.ts.ty(crate::types::TypeId(aux));
            if td.obj.layout.get() == 2 && td.mt.ref_offsets().is_empty() {
                u8::try_from(td.obj.size.get()).unwrap_or(0)
            } else {
                0
            }
        } else {
            y
        };
        self.b.ext(op, dst, x, y);
        self.b.aux(aux);
        self.def_end(s, dst);
    }

    fn ext1(&mut self, op: u8, dst: u8, x: u8, y: u8) {
        let s = self.def_start();
        self.b.ext(op, dst, x, y);
        self.def_end(s, dst);
    }

    fn jump_to_index(&mut self, l: Label, target: usize) -> Result<()> {
        if self.filter.is_none() {
            if let Some(ri) = self.reentered_region(self.eh.cur, target) {
                let pc = self.eh.regions[ri].after_push;
                return self.patch_branch(l, pc);
            }
        }
        if target < self.pc_of.len() && self.label_known(target) {
            let pc = self.pc_of[target];
            self.patch_branch(l, pc)
        } else {
            self.pending.push((l, target));
            Ok(())
        }
    }

    fn label_known(&self, target: usize) -> bool {
        self.emitted.get(target).copied().unwrap_or(false)
    }
}

mod inline;
mod intrinsics;
mod vector;
mod objects;
mod pins;
mod ops;
mod p15;
