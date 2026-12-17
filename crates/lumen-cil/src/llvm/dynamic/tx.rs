//! The state of one method being translated, and what every opcode uses to write its operations.
use super::Gen;
use crate::generics::GenericArgs;
use crate::metadata::{AsmId, IlBody, MethodSignature, SigType};
use crate::types::{FieldId, MethodId, Prim, TypeId, TypeKind};
use lumen_vm::aot_abi::dynamic as abi;
use lumen_vm::aot_abi::dynamic::Intrinsic;
use lumen_vm::ir::{Args, Arith, Builder, Const, Narrow, Op, Results};
use std::collections::{BTreeMap, BTreeSet};
use std::ops::{Deref, DerefMut};
use std::rc::Rc;

pub(super) const NULL_REFERENCE: u32 = 0x4c00_0c01;
pub(super) const INVALID_CAST: u32 = lumen_vm::aot_abi::TYPE;

/// Stack kinds the unsigned and conversion opcodes need.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum K { I4, I8, N, R4, R8, O }

/// How a value of a type is held.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Rep { Bool, Char, I1, U1, I2, U2, I4, U4, I8, U8, N, R4, R8, Ref, Struct(TypeId), Lib, Addr }

impl Rep {
    pub fn kind(self) -> K {
        match self {
            Rep::Bool | Rep::Char | Rep::I1 | Rep::U1 | Rep::I2 | Rep::U2 | Rep::I4 | Rep::U4 => K::I4,
            Rep::I8 | Rep::U8 => K::I8,
            Rep::N => K::N,
            Rep::R4 => K::R4,
            Rep::R8 => K::R8,
            _ => K::O,
        }
    }
    pub fn is_struct(self) -> bool { matches!(self, Rep::Struct(_)) }
}

pub(super) struct Tx<'g, 'r> {
    pub g: &'g mut Gen<'r>,
    pub name: String,
    pub mid: Option<MethodId>,
    pub asm: AsmId,
    pub gargs: GenericArgs,
    pub body: Option<Rc<IlBody>>,
    pub sig: Rc<MethodSignature>,
    pub code: Builder,
    pub nargs: usize,
    pub s0: usize,
    pub t0: usize,
    pub tp: usize,
    pub stack: Vec<K>,
    pub arg_rep: Vec<Rep>,
    pub loc_rep: Vec<Rep>,
    pub cells: BTreeSet<usize>,
    pub cur_enum: Option<TypeId>,
    pub lits: BTreeMap<usize, Rc<str>>,
    pub field_handles: BTreeMap<usize, FieldId>,
    pub last_elem: Option<TypeId>,
    /// Stack registers with the address of a variable that holds a library value: the variable.
    pub variables: BTreeMap<usize, usize>,
    /// Stack registers with the address of an element of a list: the element representation.
    pub elems: BTreeMap<usize, Rep>,
    /// Variables last assigned such an address, by register.
    pub var_elems: BTreeMap<usize, Rep>,
    /// The element representation of the address a framework call is about to return.
    pub pending_elem: Option<Rep>,
    /// Variables that hold their value in memory so that pointers into them can reinterpret it.
    pub memory_vars: BTreeSet<usize>,
}

impl Deref for Tx<'_, '_> {
    type Target = Builder;
    fn deref(&self) -> &Builder { &self.code }
}
impl DerefMut for Tx<'_, '_> {
    fn deref_mut(&mut self) -> &mut Builder { &mut self.code }
}

impl<'g, 'r> Tx<'g, 'r> {
    pub fn synthetic(g: &'g mut Gen<'r>, name: &str, nparams: usize) -> Self {
        Tx {
            g, name: name.into(), mid: None, asm: AsmId(0), gargs: GenericArgs::default(), body: None,
            sig: Rc::new(MethodSignature::empty()), code: Builder::new(name, nparams), nargs: nparams, s0: nparams, t0: nparams, tp: nparams,
            stack: Vec::new(), arg_rep: Vec::new(), loc_rep: Vec::new(), cells: BTreeSet::new(), cur_enum: None, lits: BTreeMap::new(), field_handles: BTreeMap::new(), last_elem: None, variables: BTreeMap::new(), elems: BTreeMap::new(), var_elems: BTreeMap::new(), pending_elem: None, memory_vars: BTreeSet::new(),
        }
    }

    pub fn tmp(&mut self, n: usize) -> usize {
        let r = self.tp;
        self.tp += n;
        r
    }

    pub fn reset_tmp(&mut self) { self.tp = self.t0; }

    pub fn in_async_body(&self) -> bool {
        self.mid.is_some_and(|m| crate::async_rt::is_async(&*self.g.rt, m))
    }

    pub fn depth(&self) -> usize { self.stack.len() }
    pub fn slot(&self, d: usize) -> usize { self.s0 + d }

    pub fn push(&mut self, k: K) -> usize {
        self.lits.remove(&(self.s0 + self.stack.len()));
        self.field_handles.remove(&(self.s0 + self.stack.len()));
        self.variables.remove(&(self.s0 + self.stack.len()));
        self.elems.remove(&(self.s0 + self.stack.len()));
        self.stack.push(k);
        self.s0 + self.stack.len() - 1
    }

    pub fn pop(&mut self) -> Result<(usize, K), String> {
        let k = self.stack.pop().ok_or("evaluation stack underflow")?;
        Ok((self.s0 + self.stack.len(), k))
    }

    pub fn err<T>(&self, off: u32, what: impl std::fmt::Display) -> Result<T, String> {
        Err(format!("{} at IL offset {off:#x}: {what}", self.name))
    }

    // ---- operations ------------------------------------------------------------------------

    /// A global that may be unset: nil instead of an error.
    pub fn get_global_or_nil(&mut self, dst: usize, name: &str) {
        self.emit(Op::GetGlobal { dst, name: name.into(), optional: true });
    }

    /// Run `w` with the arguments behind it. The result, if wanted, replaces it.
    pub fn call_at(&mut self, w: usize, nargs: usize, result: bool) {
        let results = if result { Results::one(w) } else { Results::NONE };
        self.emit(Op::Call { callee: w, receiver: None, args: Args::run(w + 1, nargs), results });
    }

    pub fn null_check(&mut self, reg: usize) {
        let ok = self.label();
        self.branch_nil(reg, false, ok);
        self.fail(NULL_REFERENCE);
        self.bind(ok);
    }

    pub fn int32(&mut self, dst: usize, n: i32) { self.constant(dst, Const::Int32(n)); }

    /// `R(dst) = INT32 0 or 1` from a BOOL.
    pub fn bool_to_int(&mut self, dst: usize, src: usize) {
        self.convert(dst, src, abi::INT32, Narrow::Wrap);
    }

    // ---- types ----------------------------------------------------------------------------

    pub fn ty_of(&mut self, sig: &SigType, asm: AsmId) -> Result<TypeId, String> {
        let args = self.gargs.clone();
        self.g.rt.ts.type_of_sig_in(asm, sig, &args)
    }

    pub fn rep_of_type(&mut self, t: TypeId) -> Result<Rep, String> {
        let ts = &mut self.g.rt.ts;
        if let Some(p) = ts.prim_of_type(t) {
            return Ok(match p {
                Prim::Bool => Rep::Bool,
                Prim::Char => Rep::Char,
                Prim::I1 => Rep::I1,
                Prim::U1 => Rep::U1,
                Prim::I2 => Rep::I2,
                Prim::U2 => Rep::U2,
                Prim::I4 => Rep::I4,
                Prim::U4 => Rep::U4,
                Prim::I8 => Rep::I8,
                Prim::U8 => Rep::U8,
                Prim::R4 => Rep::R4,
                Prim::R8 => Rep::R8,
                Prim::IntPtr | Prim::UIntPtr => Rep::N,
            });
        }
        let kind = ts.ty(t).kind;
        if kind == TypeKind::Struct {
            if let Some(r) = self.framework_struct_rep(t) { return Ok(r); }
        }
        Ok(match kind {
            TypeKind::Struct => Rep::Struct(t),
            TypeKind::ByRef | TypeKind::Pointer | TypeKind::FunctionPointer(_) => Rep::Addr,
            _ => Rep::Ref,
        })
    }

    /// Framework value types the library holds as one shared handle (`Lib`), or as a
    /// single value in a cell (`Ref`).
    fn framework_struct_rep(&mut self, t: TypeId) -> Option<Rep> {
        let ts = &self.g.rt.ts;
        let asm = ts.ty(t).def.map(|d| d.asm)?;
        if !ts.is_framework(asm) { return None; }
        let name = open_name(&ts.ty(t).name);
        if super::span::is_span(name) { return Some(Rep::Lib); }
        if name == "System.Nullable`1" || name.ends_with("DefaultInterpolatedStringHandler") { return Some(Rep::Ref); }
        if matches!(name, "System.Threading.CancellationToken" | "System.Threading.CancellationTokenRegistration" | "System.Threading.SpinWait" | "System.Runtime.InteropServices.GCHandle") { return Some(Rep::Lib); }
        let lib = name.starts_with("System.Runtime.CompilerServices.") && (name.contains("Awaiter") || name.contains("Builder") || name.contains("Awaitable"))
            || name.starts_with("System.Threading.Tasks.ValueTask")
            || name.starts_with("System.Collections.Generic.") && (name.contains("KeyValuePair") || name.contains("Enumerator"));
        lib.then_some(Rep::Lib)
    }

    /// The type a `Nullable<T>` holds.
    pub fn nullable_inner(&self, t: TypeId) -> Option<TypeId> {
        let ts = &self.g.rt.ts;
        (open_name(&ts.ty(t).name) == "System.Nullable`1").then(|| ts.ty(t).generic_args.first().copied()).flatten()
    }

    /// Whether boxing needs a wrapper object, because the value would lose its type as a bare scalar.
    pub fn boxes_wrapped(&mut self, t: TypeId) -> bool {
        let ts = &mut self.g.rt.ts;
        if ts.ty(t).kind == TypeKind::Enum { return true; }
        matches!(ts.prim_of_type(t), Some(Prim::Char | Prim::I1 | Prim::U1 | Prim::I2 | Prim::U2 | Prim::U4 | Prim::U8 | Prim::IntPtr | Prim::UIntPtr))
    }

    pub fn rep_of(&mut self, sig: &SigType, asm: AsmId) -> Result<Rep, String> {
        if matches!(sig, SigType::ByRef(_) | SigType::Ptr(_) | SigType::FnPtr(_)) { return Ok(Rep::Addr); }
        let t = self.ty_of(sig, asm)?;
        self.rep_of_type(t)
    }

    pub fn instance_fields(&mut self, t: TypeId) -> Vec<FieldId> {
        let mut chain = vec![t];
        while let Some(b) = self.g.rt.ts.base_of(*chain.last().unwrap()) { chain.push(b); }
        let mut out = Vec::new();
        for &c in chain.iter().rev() {
            let framework_class = self.g.rt.ts.ty(c).kind == TypeKind::Class
                && self.g.rt.ts.ty(c).def.is_some_and(|d| self.g.rt.ts.is_framework(d.asm))
                && self.is_exception(c);
            if framework_class { continue; }
            for &f in &self.g.rt.ts.ty(c).fields {
                if !self.g.rt.ts.field(f).is_static() { out.push(f); }
            }
        }
        out
    }

    pub fn field_name(&self, f: FieldId) -> String {
        let fd = self.g.rt.ts.field(f);
        format!("{}::{}", self.g.rt.ts.ty(fd.owner).name, fd.name)
    }

    pub fn field_rep(&mut self, f: FieldId) -> Result<Rep, String> {
        let (ty, asm) = { let fd = self.g.rt.ts.field(f); (fd.ty.clone(), fd.asm) };
        let saved = std::mem::take(&mut self.gargs);
        let r = self.rep_of(&ty, asm);
        self.gargs = saved;
        r
    }

    pub fn default_const(rep: Rep) -> Const {
        match rep {
            Rep::Bool | Rep::Char | Rep::I1 | Rep::U1 | Rep::I2 | Rep::U2 | Rep::I4 | Rep::U4 => Const::Int32(0),
            Rep::I8 | Rep::U8 | Rep::N => Const::Int(0),
            Rep::R4 => Const::Float32(0.0),
            Rep::R8 => Const::Num(0.0),
            _ => Const::Nil,
        }
    }

    /// `R(dst) =` the zero value of a representation.
    pub fn default(&mut self, dst: usize, rep: Rep) -> Result<(), String> {
        match rep {
            Rep::Struct(t) => self.new_struct(dst, t),
            _ => { self.constant(dst, Self::default_const(rep)); Ok(()) }
        }
    }

    pub fn class_of(&mut self, dst: usize, t: TypeId) {
        if self.boxes_wrapped(t) { self.g.boxes.insert(t); } else { self.g.class(t); }
        let name = self.g.rt.ts.ty(t).name.to_string();
        self.get_global(dst, &name);
    }

    /// The element count of an `[InlineArray(n)]` struct.
    pub fn inline_len(&self, t: TypeId) -> Option<u32> {
        let def = self.g.rt.ts.ty(t).def?;
        self.g.rt.ts.universe.get(def.asm).inline_array_len(def.rid)
    }

    /// An inline array holds its elements as a list in its one field.
    fn inline_fill(&mut self, obj: usize, t: TypeId, fields: &[FieldId]) -> Result<(), String> {
        let (Some(n), [f]) = (self.inline_len(t), fields) else { return Ok(()) };
        let rep = self.field_rep(*f)?;
        let (len, list) = (self.tmp(1), self.tmp(1));
        self.int32(len, n as i32);
        let fill = if rep.is_struct() { Const::Nil } else { Self::default_const(rep) };
        self.emit(Op::NewFilled { dst: list, count: len, fill });
        let name = self.field_name(*f);
        self.set_field(obj, &name, list);
        Ok(())
    }

    /// A new instance with every field zeroed, before its constructor.
    pub fn new_instance(&mut self, dst: usize, t: TypeId, kind: u32) -> Result<(), String> {
        let c = self.tmp(1);
        self.class_of(c, t);
        self.emit(Op::NewObject { dst, kind, proto: c });
        let fields = self.instance_fields(t);
        for &f in &fields {
            let rep = self.field_rep(f)?;
            let v = self.tmp(1);
            self.default(v, rep)?;
            let n = self.field_name(f);
            self.set_field(dst, &n, v);
        }
        self.inline_fill(dst, t, &fields)
    }

    pub fn new_struct(&mut self, dst: usize, t: TypeId) -> Result<(), String> {
        self.new_instance(dst, t, abi::VALUE)
    }

    /// Reset the fields of a struct in place.
    pub fn zero_struct(&mut self, at: usize, t: TypeId) -> Result<(), String> {
        let fields = self.instance_fields(t);
        for &f in &fields {
            let rep = self.field_rep(f)?;
            let v = self.tmp(1);
            self.default(v, rep)?;
            let n = self.field_name(f);
            self.set_field(at, &n, v);
        }
        self.inline_fill(at, t, &fields)
    }

    /// Wrap to the width of a stored representation.
    pub fn narrow(&mut self, reg: usize, rep: Rep) {
        match rep {
            Rep::I1 => { self.convert(reg, reg, abi::INT32, Narrow::Wrap); self.binary(reg, Arith::Shl, reg, Const::Int32(24)); self.binary(reg, Arith::Shr, reg, Const::Int32(24)); }
            Rep::I2 => { self.convert(reg, reg, abi::INT32, Narrow::Wrap); self.binary(reg, Arith::Shl, reg, Const::Int32(16)); self.binary(reg, Arith::Shr, reg, Const::Int32(16)); }
            Rep::U1 => { self.convert(reg, reg, abi::INT32, Narrow::Wrap); self.binary(reg, Arith::And, reg, Const::Int32(0xff)); }
            Rep::U2 | Rep::Char => { self.convert(reg, reg, abi::INT32, Narrow::Wrap); self.binary(reg, Arith::And, reg, Const::Int32(0xffff)); }
            _ => {}
        }
    }

    /// Convert a library result to the representation of the .NET type.
    pub fn normalize(&mut self, reg: usize, rep: Rep) {
        match rep {
            Rep::Bool => { self.convert(reg, reg, abi::INT32, Narrow::Wrap); }
            Rep::Char | Rep::I1 | Rep::U1 | Rep::I2 | Rep::U2 | Rep::I4 | Rep::U4 => self.convert(reg, reg, abi::INT32, Narrow::Wrap),
            Rep::I8 | Rep::U8 | Rep::N => self.convert(reg, reg, abi::INT, Narrow::Wrap),
            Rep::R4 => self.convert(reg, reg, abi::FLOAT32, Narrow::Wrap),
            Rep::R8 => self.convert(reg, reg, abi::NUM, Narrow::Wrap),
            _ => {}
        }
    }

    /// `R(dst) = *R(addr)` for a byref that is a cell or a `[table, key]` pair.
    pub fn deref(&mut self, dst: usize, addr: usize) {
        if let Some(&r) = self.variables.get(&addr) { return self.copy(dst, r); }
        let (pair, end) = (self.label(), self.label());
        let flag = self.tmp(1);
        self.library(flag, Intrinsic::IsList, [addr]);
        self.branch(flag, true, pair);
        self.emit(Op::GetCell { dst, cell: addr, unset: false });
        self.jump(end);
        self.bind(pair);
        let (k, t, key) = (self.tmp(1), self.tmp(1), self.tmp(1));
        self.int32(k, 0);
        self.emit(Op::GetIndex { dst: t, on: addr, key: k });
        self.int32(k, 1);
        self.emit(Op::GetIndex { dst: key, on: addr, key: k });
        self.emit(Op::GetIndex { dst, on: t, key });
        self.bind(end);
    }

    /// `*R(addr) = R(src)`.
    pub fn store_through(&mut self, addr: usize, src: usize) {
        if let Some(&r) = self.variables.get(&addr) { return self.copy(r, src); }
        let (pair, end) = (self.label(), self.label());
        let flag = self.tmp(1);
        self.library(flag, Intrinsic::IsList, [addr]);
        self.branch(flag, true, pair);
        self.emit(Op::SetCell { cell: addr, src });
        self.jump(end);
        self.bind(pair);
        let (k, t, key) = (self.tmp(1), self.tmp(1), self.tmp(1));
        self.int32(k, 0);
        self.emit(Op::GetIndex { dst: t, on: addr, key: k });
        self.int32(k, 1);
        self.emit(Op::GetIndex { dst: key, on: addr, key: k });
        self.emit(Op::SetIndex { on: t, key, src });
        self.bind(end);
    }

    /// `R(dst) = [R(table), R(key)]`.
    pub fn pair(&mut self, dst: usize, table: usize, key: usize) {
        let p = self.tmp(2);
        self.copy(p, table);
        self.copy(p + 1, key);
        self.emit(Op::New { dst, kind: abi::LIST, items: vec![p, p + 1] });
    }

    /// Run the type's static constructor once, unless this code already runs inside it.
    pub fn ensure_cctor(&mut self, t: TypeId, for_field: bool) -> Result<(), String> {
        let Some(cctor) = self.g.rt.ts.ty(t).cctor else { return Ok(()) };
        let lazy = self.g.rt.ts.initialises_lazily(t);
        if lazy && !for_field { return Ok(()) }
        if !lazy {
            if let Some(m) = self.mid {
                if self.g.rt.ts.method(m).owner == t { return Ok(()) }
            }
        }
        let flag = format!("{}::$cctor", self.g.rt.ts.ty(t).name);
        self.g.inits.insert(t);
        let key = self.g.cctor_runner(t, cctor)?;
        let (done, f) = (self.label(), self.tmp(1));
        self.get_global(f, &flag);
        self.branch(f, true, done);
        self.constant(f, Const::Bool(true));
        self.set_global(&flag, f);
        let w = self.tmp(1);
        self.emit(Op::Closure { dst: w, function: key, captures: vec![] });
        self.emit(Op::Call { callee: w, receiver: None, args: Args::none(), results: Results::NONE });
        self.bind(done);
        Ok(())
    }
}

/// A type's name without its generic arguments.
pub(super) fn open_name(full: &str) -> &str {
    full.split('<').next().unwrap_or(full)
}

/// The text of a type's name as `Type.ToString` shows it: generic arguments in square brackets.
pub(super) fn display_type(name: &str) -> String {
    name.replace('<', "[").replace('>', "]")
}
pub(super) const DELEGATES_GLOBAL: &str = "$delegates";
