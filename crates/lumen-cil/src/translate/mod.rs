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
//! Types are exact. `int64` and `float64` `+ - *` and every comparison use the core ops (the JIT's
//! `Int` / `Num` kinds); `int32` and `native int` arithmetic, unsigned and checked forms,
//! shifts, bit operations and conversions use the typed extension ops of `extops`.

mod stack;
mod valuetypes;

use std::collections::HashMap;

use cildec::{Instruction, OpCode, Operand, TableId};
use lumen_vm::bytecode::{Builder, Label, Op};

use crate::extops::{self, conv, AOp, Cond};
use crate::metadata::assembly::Result;
use crate::metadata::{AsmId, IlBody, SigType};
use crate::runtime::Runtime;
use crate::types::CallTarget;
use crate::types::{FieldId, MethodId};
use crate::value::Value;
use stack::{promote, Ent, Kind, Loc};
use valuetypes::Home;

pub use stack::Kind as StackKind;

/// Language data on every prototype.
pub struct CilProto {
    pub method: MethodId,
}

/// Registers are 8-bit operands; frames this crate builds stay below this.
const MAX_FRAME: usize = 250;

pub fn translate(rt: &mut Runtime, method: MethodId) -> Result<lumen_vm::bytecode::Proto<Runtime>> {
    let md = rt.ts.method(method);
    let (asm_id, rid, name) = (md.asm, md.rid, format!("{}::{}", rt.ts.ty(md.owner).name, md.name));
    let asm = rt.ts.universe.get(asm_id).clone();
    let body = IlBody::decode(&asm, rid)?.ok_or_else(|| format!("{name} has no IL body"))?;
    if !body.handlers.is_empty() {
        return Err(format!("{name}: exception handling is not supported yet (P1-3)"));
    }
    let mut force_frame = false;
    loop {
        let body = IlBody::decode(&asm, rid)?.ok_or_else(|| format!("{name} has no IL body"))?;
        let mut t = Translator::new(rt, method, asm_id, body, &name, force_frame)?;
        match t.run() {
            Err(e) if e.contains(valuetypes::NEEDS_FRAME) && !force_frame => force_frame = true,
            Err(e) => return Err(e),
            Ok(()) => return t.finish(&name),
        }
    }
}

struct Translator<'a> {
    rt: &'a mut Runtime,
    mid: MethodId,
    asm: AsmId,
    b: Builder<Runtime>,
    body: IlBody,
    nargs: usize,
    arg_kinds: Vec<Kind>,
    local_kinds: Vec<Kind>,
    locals: Vec<SigType>,
    s: usize,
    w: usize,
    stack: Vec<Ent>,
    consts: HashMap<String, u32>,
    leaders: Vec<bool>,
    pc_of: Vec<usize>,
    emitted: Vec<bool>,
    pending: Vec<(Label, usize)>,
    label_state: HashMap<usize, Vec<Kind>>,
    reachable: bool,
    last_def: Option<(usize, u8, usize)>,
    max_window: usize,
    returns: bool,
    ret_kind: Option<Kind>,
    async_body: bool,
    unhoisted: Vec<u8>,
    skip: usize,
    homes: Vec<Home>,
    has_frame: bool,
    anchor: u8,
    block_size: u32,
    block_refs: Vec<u32>,
    frame_pc: Option<usize>,
    frame_end_pcs: Vec<usize>,
    ret_ty: Option<crate::types::TypeId>,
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
            match rt.ts.prim_of_type(t) {
                Some(p) => valuetypes::kind_of_prim(p),
                None => Kind::Val,
            }
        }
        SigType::Var(_) | SigType::MVar(_) | SigType::GenericInst { .. } => return Err("generics are not supported yet (P1-4)".into()),
        SigType::Void | SigType::TypedRef => return Err(format!("{t:?} is not a value type of the stack")),
    })
}

impl<'a> Translator<'a> {
    fn new(rt: &'a mut Runtime, mid: MethodId, asm: AsmId, body: IlBody, name: &str, force_frame: bool) -> Result<Self> {
        let md = rt.ts.method(mid);
        let sig = md.sig.clone();
        let mut arg_kinds = Vec::new();
        if sig.has_this {
            let owner = rt.ts.method(mid).owner;
            arg_kinds.push(if rt.ts.ty(owner).kind == crate::types::TypeKind::Struct { Kind::Ptr } else { Kind::Ref });
        }
        for p in &sig.params {
            arg_kinds.push(kind_of(rt, asm, p)?);
        }
        let mut local_kinds = Vec::new();
        for l in &body.locals {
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
        let anchor = nargs + local_kinds.len();
        let s = anchor + 1;
        let w = s + body.max_stack as usize + 2;
        if w + 8 > MAX_FRAME {
            return Err(format!("{name}: frame too large ({w} registers); wide frames are not supported yet"));
        }
        let leaders = Self::find_leaders(&body);
        let unhoisted = if async_body {
            body.locals.iter().enumerate().filter(|(_, t)| matches!(t, SigType::ByRef(_))).map(|(i, _)| (nargs + i) as u8).collect()
        } else {
            Vec::new()
        };
        let n = body.insns.len();
        let mut t = Translator {
            rt,
            mid,
            asm,
            b: Builder::new(name, nargs as u8, false),
            nargs,
            arg_kinds,
            locals: body.locals.clone(),
            local_kinds,
            s,
            w,
            stack: Vec::new(),
            consts: HashMap::new(),
            leaders,
            pc_of: vec![0; n + 1],
            emitted: vec![false; n + 1],
            pending: Vec::new(),
            label_state: HashMap::new(),
            reachable: true,
            last_def: None,
            max_window: 0,
            returns: ret_kind.is_some(),
            ret_kind,
            async_body,
            unhoisted,
            skip: 0,
            homes: Vec::new(),
            has_frame: false,
            anchor: anchor as u8,
            block_size: 0,
            block_refs: Vec::new(),
            frame_pc: None,
            frame_end_pcs: Vec::new(),
            ret_ty: None,
            body,
        };
        t.setup_homes(&scan, force_frame)?;
        if !t.async_body && t.ret_kind == Some(Kind::Val) {
            let asm = t.asm;
            let ret = t.rt.ts.method(mid).sig.ret.clone();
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
        self.stack.push(Ent { kind, loc: Loc::Slot });
        Ok(r)
    }

    fn push_alias(&mut self, kind: Kind, reg: u8) {
        self.stack.push(Ent { kind, loc: Loc::Reg(reg) });
    }

    fn pop(&mut self) -> Result<(Ent, u8)> {
        let depth = self.stack.len().checked_sub(1).ok_or("evaluation stack underflow")?;
        let e = self.stack.pop().unwrap_or(Ent { kind: Kind::I4, loc: Loc::Slot });
        let r = match e.loc {
            Loc::Slot => self.slot(depth)?,
            Loc::Reg(r) => r,
        };
        Ok((e, r))
    }

    fn flush(&mut self) -> Result<()> {
        for d in 0..self.stack.len() {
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

    fn konst(&mut self, key: String, v: Value) -> u32 {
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

    fn load_const(&mut self, dst: u8, key: String, v: Value) {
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
        if target < self.pc_of.len() && self.label_known(target) {
            let pc = self.pc_of[target];
            self.b.patch(l, pc).map_err(|e| e.to_string())
        } else {
            self.pending.push((l, target));
            Ok(())
        }
    }

    fn label_known(&self, target: usize) -> bool {
        self.emitted.get(target).copied().unwrap_or(false)
    }
}

mod objects;
mod ops;
mod p15;
