//! The type checker and code generator: one walk over the syntax tree. Script variables and
//! procedures live in global slots of the runtime; a procedure's own variables live in
//! registers, or in a cell when a nested procedure uses them or they are passed as a `var`
//! argument.

mod expr;
mod scan;
mod stmt;

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use lumen_vm::bytecode::{debug::UpvalName, Builder, Closure, Lang, Op, VerifyError, CAPTURE_REG, CAPTURE_UPVAL};

use crate::ast::{self, Decl, Expr, Ident, Pos, ProcBody, ProcDecl, Stmt, TypeExpr, TypeKind, Unit};
use crate::env::{Builtin, Env, HostProc, Symbol};
use crate::error::CompileError;
use crate::extops;
use crate::lang::PasProto;
use crate::obj::SetBits;
use crate::ops;
use crate::runtime::{ProcInfo, Program, Runtime};
use crate::source::{Files, Preprocessor};
use crate::types::{same, same_sig, EnumType, RealTy, RecordType, Sig, SigParam, Type, TypeRef};
use crate::value::Value;

type C<T> = Result<T, CompileError>;

fn fail<T>(pos: Pos, msg: impl Into<String>) -> C<T> {
    Err(CompileError::new(pos, msg))
}

/// Where a variable (or a nested procedure) is.
#[derive(Clone, Copy, Debug)]
enum Slot {
    Plain(u8),
    /// A register holding a cell.
    Cell(u8),
    /// A register holding the cell or reference of a `var` parameter.
    Ref(u8),
    UpCell(u8),
    UpRef(u8),
    Global(u32),
}

#[derive(Clone)]
enum Sym {
    Type(TypeRef),
    Const(TypeRef, Value),
    Var(TypeRef, Slot),
    Proc(Rc<Sig>, Slot),
    Host(Rc<HostProc>),
    Builtin(Builtin),
}

/// A try statement around the code being compiled.
#[derive(Clone, Copy)]
enum Try<'a> {
    Except,
    Finally(&'a [Stmt]),
}

#[derive(Default)]
struct Loop {
    breaks: Vec<lumen_vm::bytecode::Label>,
    continues: Vec<lumen_vm::bytecode::Label>,
    tries: usize,
}

struct GotoLabel {
    at: Option<(usize, usize)>,
    /// Jumps written before the label, with their depth of `try` statements.
    pending: Vec<(lumen_vm::bytecode::Label, usize, Pos)>,
}

struct Func<'a> {
    b: Builder<Runtime>,
    name: Rc<str>,
    /// First free register.
    top: usize,
    max: usize,
    syms: HashMap<String, Sym>,
    /// The variables that live in a cell (see `scan`).
    boxes: HashSet<String>,
    /// `(CAPTURE_*, index)` and the variable's name.
    upvals: Vec<(u8, u8, String)>,
    /// The result variable of a function, and the name that stands for it.
    result: Option<(TypeRef, Slot)>,
    key: String,
    loops: Vec<Loop>,
    tries: Vec<Try<'a>>,
    withs: Vec<(u8, TypeRef)>,
    exits: Vec<lumen_vm::bytecode::Label>,
    labels: HashMap<String, GotoLabel>,
    cols: Vec<(u32, u32)>,
}

impl Func<'_> {
    fn new(name: &str, nparams: u8) -> Self {
        Func {
            b: Builder::new(name, nparams, false),
            name: name.into(),
            top: nparams as usize,
            max: nparams as usize,
            syms: HashMap::new(),
            boxes: HashSet::new(),
            upvals: Vec::new(),
            result: None,
            key: name.to_ascii_lowercase(),
            loops: Vec::new(),
            tries: Vec::new(),
            withs: Vec::new(),
            exits: Vec::new(),
            labels: HashMap::new(),
            cols: Vec::new(),
        }
    }

    fn declare_labels(&mut self, names: &[Ident]) {
        for n in names {
            self.labels.entry(n.key()).or_insert(GotoLabel { at: None, pending: Vec::new() });
        }
    }
}

struct Compiler<'a, 'r> {
    rt: &'r mut Runtime,
    /// The program's own names by lower-case name.
    syms: HashMap<String, Sym>,
    funcs: Vec<Func<'a>>,
    procs: HashMap<String, ProcInfo>,
    proc_pos: HashMap<String, Pos>,
    /// Procedures declared `forward` and not yet defined.
    forwards: HashMap<String, (Ident, Rc<Sig>, Slot)>,
    first_global: u32,
    globals: u32,
}

/// Compile `src`; its procedures and variables are placed in the runtime's global slots.
pub fn compile(rt: &mut Runtime, name: &str, src: &str) -> Result<Program, CompileError> {
    compile_with_unit(rt, name, src).map(|(program, _)| program)
}

/// The proof of a closed export must see the same preprocessed source,
/// includes and conditional definitions as the translated program.
pub(crate) fn compile_with_unit(rt: &mut Runtime, name: &str, src: &str) -> Result<(Program, Unit), CompileError> {
    let mut files = Files::default();
    compile_files(rt, name, src, &mut files).map_err(|e| files.locate(e))
}

fn compile_files(rt: &mut Runtime, name: &str, src: &str, files: &mut Files) -> C<(Program, Unit)> {
    let main = parse_source(rt, src, 0, files)?;
    let mut units = Vec::new();
    load_units(rt, &main.uses, files, &mut HashSet::new(), &mut units)?;
    let first_global = rt.globals.len() as u32;
    let mut c = Compiler {
        rt,
        syms: HashMap::new(),
        funcs: Vec::new(),
        procs: HashMap::new(),
        proc_pos: HashMap::new(),
        forwards: HashMap::new(),
        first_global,
        globals: 0,
    };
    units.push(main);
    let r = c.program(name, &units);
    if r.is_err() {
        c.rt.globals.truncate(first_global as usize);
    }
    r.map(|program| (program, units.pop().expect("main unit")))
}

fn parse_source(rt: &mut Runtime, src: &str, file: u16, files: &mut Files) -> C<Unit> {
    let defines = rt.defines.iter().map(|d| d.to_ascii_uppercase()).collect();
    crate::parser::parse_file(src, file, &mut Preprocessor { files, include: rt.include_loader.as_mut(), defines })
}

fn load_units(rt: &mut Runtime, uses: &[Ident], files: &mut Files, seen: &mut HashSet<String>, out: &mut Vec<Unit>) -> C<()> {
    for u in uses {
        let key = u.key();
        if rt.env.units.contains(&key) || !seen.insert(key) {
            continue;
        }
        let src = rt.unit_loader.as_mut().and_then(|f| f(&u.name));
        let Some(src) = src else { return fail(u.pos, format!("unit '{}' not found", u.name)) };
        let file = files.add(format!("unit '{}'", u.name), u.pos)?;
        let unit = parse_source(rt, &src, file, files)?;
        load_units(rt, &unit.uses, files, seen, out)?;
        out.push(unit);
    }
    Ok(())
}

/// The types of a heading written by the embedder (an event).
pub fn resolve_sig(env: &mut Env, s: &ast::Signature) -> Result<Sig, CompileError> {
    let named = |t: &TypeExpr| match &t.kind {
        TypeKind::Name(n) => match env.type_named(n) {
            Some(t) => Ok(t),
            None => fail(t.pos, format!("Unknown type '{n}'")),
        },
        TypeKind::DynArray(e) => match &e.kind {
            TypeKind::Name(n) if env.type_named(n).is_some() => Ok(Rc::new(Type::Array(env.type_named(n).unwrap()))),
            _ => fail(e.pos, "expected a type name"),
        },
        _ => fail(t.pos, "expected a type name"),
    };
    let mut params = Vec::new();
    for p in &s.params {
        let ty = match &p.ty {
            Some(t) => Some(named(t)?),
            None => None,
        };
        params.push(SigParam { name: p.name.name.clone(), mode: p.mode, ty, optional: false });
    }
    let ret = match &s.ret {
        Some(t) => Some(named(t)?),
        None => None,
    };
    Ok(Sig { params, ret })
}

/// The value a variable starts with. A record or static array is a template to copy.
fn default_value(ty: &Type) -> Value {
    match ty {
        Type::Bool => Value::Bool(false),
        Type::Int(_) | Type::Enum(_) => Value::Int(0),
        Type::Real(_) => Value::Float(0.0),
        Type::Char => Value::Char(0),
        Type::Str => Value::str(""),
        Type::Set(_) => ops::new_set(SetBits::default()),
        Type::StaticArray { lo, hi, elem } => ops::new_array((*lo..=*hi).map(|_| default_value(elem)).collect()),
        Type::Record(r) => ops::new_record(r.fields.iter().map(|f| default_value(&f.1)).collect()),
        Type::Variant | Type::Array(_) | Type::ConstArray | Type::Class(_) | Type::Proc(_) | Type::Nil => Value::Nil,
    }
}

impl<'a> Compiler<'a, '_> {
    fn program(&mut self, name: &str, units: &'a [Unit]) -> C<Program> {
        for u in units {
            self.decls(&u.decls)?;
        }
        if let Some((id, _, _)) = self.forwards.values().next() {
            return fail(id.pos, format!("Unsatisfied forward '{}'", id.name));
        }
        self.check_events()?;
        let block = |u: &'a Unit, body: &'a [Stmt]| {
            let labels = u.decls.iter().filter_map(|d| match d {
                Decl::Label(names) => Some(&names[..]),
                _ => None,
            });
            (labels.collect(), body)
        };
        let finals: Vec<_> = units.iter().filter(|u| !u.finalization.is_empty()).map(|u| block(u, &u.finalization)).collect();
        if !finals.is_empty() {
            let f = self.block_func("finalization", &finals, units.last().map(|u| u.end).unwrap_or_default())?;
            let slot = self.global(Value::Nil);
            self.rt.globals[slot as usize] = f;
            let info = ProcInfo { name: "finalization".into(), sig: Rc::new(Sig::default()), slot };
            self.procs.insert("finalization".into(), info);
        }
        let bodies: Vec<_> = units.iter().map(|u| block(u, &u.main)).collect();
        let main = self.block_func("", &bodies, units.last().map(|u| u.end).unwrap_or_default())?;
        Ok(Program {
            name: name.into(),
            procs: std::mem::take(&mut self.procs),
            main,
            first_global: self.first_global,
            globals: self.globals,
        })
    }

    fn check_events(&self) -> C<()> {
        for (key, (name, want)) in &self.rt.env.events {
            let Some(p) = self.procs.get(key) else { continue };
            if !same_sig(&p.sig, want) {
                let pos = self.proc_pos.get(key).copied().unwrap_or_default();
                return fail(pos, format!("'{}' must be declared as: {}", p.name, self.rt.env.sig_text(name, want)));
            }
        }
        Ok(())
    }

    /// A parameterless function that runs statement lists outside any procedure.
    fn block_func(&mut self, name: &str, bodies: &[(Vec<&'a [Ident]>, &'a [Stmt])], end: Pos) -> C<Value> {
        self.funcs.push(Func::new(name, 0));
        for (labels, body) in bodies {
            self.f().labels.clear();
            labels.iter().for_each(|l| self.f().declare_labels(l));
            self.stmts(body)?;
            self.check_labels()?;
        }
        self.finish_body(end)?;
        let (proto, _) = self.finish_func(end)?;
        Ok(self.rt.new_closure(Closure { proto: Rc::new(proto), upvals: Box::default() }))
    }

    fn f(&mut self) -> &mut Func<'a> {
        self.funcs.last_mut().expect("inside a function")
    }

    fn global(&mut self, v: Value) -> u32 {
        let slot = self.rt.alloc_globals(1);
        self.globals = slot + 1 - self.first_global;
        self.rt.globals[slot as usize] = v;
        slot
    }

    // ---- registers and code ---------------------------------------------------------------------

    fn alloc(&mut self, pos: Pos) -> C<u8> {
        let f = self.f();
        if f.top >= 250 {
            return fail(pos, "procedure has too many variables or a too complex expression");
        }
        f.top += 1;
        f.max = f.max.max(f.top);
        Ok((f.top - 1) as u8)
    }

    /// The position of the code emitted from now on.
    fn at(&mut self, pos: Pos) {
        let f = self.f();
        f.b.line(pos.line);
        let pc = f.b.pc() as u32;
        if f.cols.last().is_none_or(|c| c.1 != pos.col) {
            f.cols.push((pc, pos.col));
        }
    }

    fn check_stack(&self, pos: Pos) -> C<()> {
        if lumen_common::stack::exhausted() {
            return fail(pos, "expression or statement is nested too deeply");
        }
        Ok(())
    }

    fn check(&self, r: Result<(), VerifyError>, pos: Pos) -> C<()> {
        r.map_err(|_| CompileError::new(pos, "procedure is too large"))
    }

    fn land(&mut self, l: lumen_vm::bytecode::Label, pos: Pos) -> C<()> {
        let r = self.f().b.here(l);
        self.check(r, pos)
    }

    fn ext(&mut self, op: u8, a: u8, b: u8, c: u8) {
        debug_assert!(!extops::has_aux(op));
        self.f().b.ext(op, a, b, c);
    }

    fn ext2(&mut self, op: u8, a: u8, b: u8, c: u8, aux: u32) {
        debug_assert!(extops::has_aux(op));
        let f = self.f();
        f.b.ext(op, a, b, c);
        f.b.aux(aux);
    }

    fn mov(&mut self, dst: u8, src: u8) {
        if dst != src {
            self.f().b.abc(Op::Move, dst, src, 0);
        }
    }

    fn load_const(&mut self, dst: u8, v: &Value) {
        let b = &mut self.f().b;
        match v {
            Value::Nil => {
                b.abc(Op::LoadNil, dst, 0, 0);
            }
            Value::Bool(x) => {
                b.abc(Op::LoadBool, dst, *x as u8, 0);
            }
            Value::Int(n) if b.load_int(dst, *n).is_some() => {}
            v => {
                let k = b.konst(v.clone());
                b.load_k(dst, k);
            }
        }
    }

    fn check_labels(&mut self) -> C<()> {
        match self.f().labels.iter().find(|(_, l)| !l.pending.is_empty()) {
            Some((name, l)) => fail(l.pending[0].2, format!("Unknown label '{name}'")),
            None => Ok(()),
        }
    }

    /// Finishes the current function: its prototype and what its closures capture.
    fn finish_func(&mut self, pos: Pos) -> C<(lumen_vm::bytecode::Proto<Runtime>, Vec<(u8, u8)>)> {
        self.check_labels()?;
        let mut f = self.funcs.pop().expect("inside a function");
        f.b.reserve((f.max + 1).min(255) as u8);
        f.b.upvals(f.upvals.len() as u8);
        f.b.upval_names(f.upvals.iter().map(|u| UpvalName { name: u.2.as_str().into(), cell: true }).collect());
        let caps = f.upvals.iter().map(|u| (u.0, u.1)).collect();
        let max = f.max + 1;
        let proto = f
            .b
            .finish_with_ext_regs(PasProto { name: f.name.clone(), cols: f.cols }, |_| max)
            .map_err(|e| CompileError::new(pos, e.to_string()))?;
        Ok((proto, caps))
    }

    // ---- names ----------------------------------------------------------------------------------

    fn lookup(&mut self, key: &str) -> Option<Sym> {
        for d in (0..self.funcs.len()).rev() {
            let Some(s) = self.funcs[d].syms.get(key) else { continue };
            let s = s.clone();
            return Some(match s {
                Sym::Var(t, slot) => Sym::Var(t, self.reach(d, slot, key)),
                Sym::Proc(sig, slot) => Sym::Proc(sig, self.reach(d, slot, key)),
                s => s,
            });
        }
        if let Some(s) = self.syms.get(key) {
            return Some(s.clone());
        }
        Some(match self.rt.env.symbols.get(key)? {
            Symbol::Type(t) => Sym::Type(t.clone()),
            Symbol::Const(t, v) => Sym::Const(t.clone(), v.clone()),
            Symbol::Proc(p) => Sym::Host(p.clone()),
            Symbol::Var(t, s) => Sym::Var(t.clone(), Slot::Global(*s)),
            Symbol::Builtin(b) => Sym::Builtin(*b),
        })
    }

    /// A variable of function `d` as the current function reaches it.
    fn reach(&mut self, d: usize, slot: Slot, key: &str) -> Slot {
        if d + 1 == self.funcs.len() {
            return slot;
        }
        let (reg, by_ref) = match slot {
            // The scan before a body puts every variable nested procedures name in a cell.
            Slot::Plain(r) | Slot::Cell(r) => (r, false),
            Slot::Ref(r) => (r, true),
            s => return s,
        };
        let mut cap = (CAPTURE_REG, reg);
        for f in &mut self.funcs[d + 1..] {
            let i = match f.upvals.iter().position(|u| (u.0, u.1) == cap) {
                Some(i) => i,
                None => {
                    f.upvals.push((cap.0, cap.1, key.to_string()));
                    f.upvals.len() - 1
                }
            };
            cap = (CAPTURE_UPVAL, i as u8);
        }
        if by_ref {
            Slot::UpRef(cap.1)
        } else {
            Slot::UpCell(cap.1)
        }
    }

    fn declare(&mut self, id: &Ident, s: Sym) -> C<()> {
        let key = id.key();
        let map = match self.funcs.last_mut() {
            Some(f) => &mut f.syms,
            None => &mut self.syms,
        };
        if map.contains_key(&key) {
            return fail(id.pos, format!("Duplicate identifier '{}'", id.name));
        }
        map.insert(key, s);
        Ok(())
    }

    // ---- types ----------------------------------------------------------------------------------

    /// `name`: the name the declaration gives the type (empty for one written in place).
    fn ty(&mut self, t: &TypeExpr, name: &str) -> C<TypeRef> {
        Ok(match &t.kind {
            TypeKind::Name(n) => match self.lookup(&n.to_ascii_lowercase()) {
                Some(Sym::Type(t)) => t,
                _ => return fail(t.pos, format!("Unknown type '{n}'")),
            },
            TypeKind::Enum(items) => {
                let mut next = 0;
                let mut values: Vec<(Rc<str>, i64)> = Vec::new();
                for (id, e) in items {
                    if let Some(e) = e {
                        next = self.const_ordinal(e)?.1;
                    }
                    values.push((id.name.clone(), next));
                    next += 1;
                }
                let ty = Rc::new(Type::Enum(Rc::new(EnumType { name: name.into(), values: values.clone() })));
                for ((id, _), (_, n)) in items.iter().zip(values) {
                    self.declare(id, Sym::Const(ty.clone(), Value::Int(n)))?;
                }
                ty
            }
            TypeKind::Set(e) => {
                let elem = self.ty(e, "")?;
                if !elem.ordinal_range().is_some_and(|(lo, hi)| lo == 0 && (hi < 256 || matches!(*elem, Type::Char))) {
                    return fail(e.pos, "a set holds an enumeration, Boolean, Char or Byte");
                }
                Rc::new(Type::Set(elem))
            }
            TypeKind::StaticArray { lo, hi, elem } => {
                let (l, h) = (self.const_ordinal(lo)?.1, self.const_ordinal(hi)?.1);
                if h < l || h - l >= 1 << 24 {
                    return fail(lo.pos, "invalid array bounds");
                }
                Rc::new(Type::StaticArray { lo: l, hi: h, elem: self.ty(elem, "")? })
            }
            TypeKind::DynArray(e) => Rc::new(Type::Array(self.ty(e, "")?)),
            TypeKind::ConstArray => Rc::new(Type::ConstArray),
            TypeKind::Record(groups) => {
                let mut fields: Vec<(Rc<str>, TypeRef)> = Vec::new();
                for (ids, t) in groups {
                    let ty = self.ty(t, "")?;
                    for id in ids {
                        if fields.iter().any(|f| f.0.eq_ignore_ascii_case(&id.name)) {
                            return fail(id.pos, format!("Duplicate identifier '{}'", id.name));
                        }
                        fields.push((id.name.clone(), ty.clone()));
                    }
                }
                Rc::new(Type::Record(Rc::new(RecordType { name: name.into(), fields })))
            }
            TypeKind::Proc { sig, .. } => Rc::new(Type::Proc(Rc::new(self.sig(sig)?))),
            TypeKind::Pointer(_) => return fail(t.pos, "pointer types are not supported"),
        })
    }

    fn sig(&mut self, s: &ast::Signature) -> C<Sig> {
        let mut params = Vec::with_capacity(s.params.len());
        for p in &s.params {
            let ty = match &p.ty {
                Some(t) => Some(self.ty(t, "")?),
                None => None,
            };
            params.push(SigParam { name: p.name.name.clone(), mode: p.mode, ty, optional: false });
        }
        let ret = match &s.ret {
            Some(t) => Some(self.ty(t, "")?),
            None => None,
        };
        Ok(Sig { params, ret })
    }

    /// Evaluates an expression that must be constant.
    fn const_value(&mut self, e: &Expr, want: Option<&TypeRef>) -> C<(TypeRef, Value)> {
        // Compiled into a function that is thrown away: whatever folds is constant.
        self.funcs.push(Func::new("", 0));
        let r = self.value(e, want);
        self.funcs.pop();
        let v = r?;
        match v.loc {
            expr::Loc::Const(x) => Ok((v.ty, x)),
            expr::Loc::Reg(_) => fail(e.pos, "constant expression expected"),
        }
    }

    /// The type and ordinal of a constant.
    fn const_ordinal(&mut self, e: &Expr) -> C<(TypeRef, i64)> {
        let (t, v) = self.const_value(e, None)?;
        match ordinal(&v) {
            Some(n) if t.is_ordinal() => Ok((t, n)),
            _ => fail(e.pos, "ordinal constant expected"),
        }
    }

    // ---- declarations ---------------------------------------------------------------------------

    fn decls(&mut self, decls: &'a [Decl]) -> C<()> {
        for d in decls {
            match d {
                Decl::Const { name, ty, value } => {
                    let want = match ty {
                        Some(t) => Some(self.ty(t, "")?),
                        None => None,
                    };
                    let (mut t, mut v) = self.const_value(value, want.as_ref())?;
                    if let Some(w) = want {
                        v = expr::convert_const(&v, &t, &w)
                            .ok_or_else(|| self.mismatch(value.pos, &t, &w))?;
                        t = w;
                    }
                    self.declare(name, Sym::Const(t, v))?;
                }
                Decl::Type { name, ty } => {
                    let t = self.ty(ty, &name.name)?;
                    self.declare(name, Sym::Type(t))?;
                }
                Decl::Var { names, ty } => {
                    let t = self.ty(ty, "")?;
                    for n in names {
                        self.var(n, &t)?;
                    }
                }
                // Those outside procedures belong to the main block.
                Decl::Label(names) => {
                    if let Some(f) = self.funcs.last_mut() {
                        f.declare_labels(names);
                    }
                }
                Decl::Proc(p) => self.proc(p)?,
            }
        }
        Ok(())
    }

    fn var(&mut self, id: &Ident, t: &TypeRef) -> C<()> {
        let init = default_value(t);
        if self.funcs.is_empty() {
            let slot = self.global(init);
            return self.declare(id, Sym::Var(t.clone(), Slot::Global(slot)));
        }
        let r = self.alloc(id.pos)?;
        self.at(id.pos);
        self.load_const(r, &init);
        if t.is_copied() {
            self.ext(extops::COPY, r, r, 0);
        }
        let slot = self.home(&id.key(), r);
        self.declare(id, Sym::Var(t.clone(), slot))
    }

    /// The slot of the variable whose value is in register `r`: boxed when the scan of the
    /// function found that it must be.
    fn home(&mut self, key: &str, r: u8) -> Slot {
        let f = self.f();
        if f.boxes.contains(key) {
            f.b.abc(Op::NewCell, r, r, 0);
            Slot::Cell(r)
        } else {
            Slot::Plain(r)
        }
    }

    fn proc(&mut self, p: &'a ProcDecl) -> C<()> {
        let key = p.name.key();
        let nested = !self.funcs.is_empty();
        let mut sig = Rc::new(self.sig(&p.sig)?);
        let forward = match self.forwards.get(&key) {
            Some(_) if matches!(p.body, ProcBody::Forward) => {
                return fail(p.name.pos, format!("Duplicate identifier '{}'", p.name.name));
            }
            Some((_, s, _)) => {
                // The second heading may leave out the parameters.
                if p.sig.params.is_empty() && p.sig.ret.is_none() {
                    sig = s.clone();
                } else if !same_sig(s, &sig) {
                    return fail(p.name.pos, format!("'{}' differs from its forward declaration", p.name.name));
                }
                self.forwards.remove(&key)
            }
            None => None,
        };
        let slot = match &forward {
            Some((_, _, slot)) => *slot,
            None => {
                let slot = if nested {
                    let r = self.alloc(p.name.pos)?;
                    self.at(p.name.pos);
                    self.f().b.abc(Op::LoadNil, r, 0, 0);
                    self.f().b.abc(Op::NewCell, r, r, 0);
                    Slot::Cell(r)
                } else {
                    Slot::Global(self.global(Value::Nil))
                };
                self.declare(&p.name, Sym::Proc(sig.clone(), slot))?;
                slot
            }
        };
        let (decls, body, end) = match &p.body {
            ProcBody::Forward => {
                self.forwards.insert(key, (p.name.clone(), sig, slot));
                return Ok(());
            }
            ProcBody::External(_) => return fail(p.name.pos, "external procedures are not supported"),
            ProcBody::Block { decls, body, end } => (decls, body, *end),
        };
        if let Slot::Global(slot) = slot {
            self.proc_pos.insert(key.clone(), p.name.pos);
            self.procs.insert(key.clone(), ProcInfo { name: p.name.name.clone(), sig: sig.clone(), slot });
        }
        // Parameter names come from the heading with the body, or the forward one.
        let names: Vec<Ident> = if p.sig.params.is_empty() {
            sig.params.iter().map(|q| Ident { name: q.name.clone(), pos: p.name.pos }).collect()
        } else {
            p.sig.params.iter().map(|q| q.name.clone()).collect()
        };
        let boxes = scan::boxes(self, decls, body);
        self.funcs.push(Func::new(&p.name.name, names.len().min(200) as u8));
        if names.len() > 200 {
            return fail(p.name.pos, "too many parameters");
        }
        self.f().boxes = boxes;
        self.at(p.name.pos);
        for (i, (id, q)) in names.iter().zip(&sig.params).enumerate() {
            let r = i as u8;
            let ty = q.ty.clone().unwrap_or_else(|| Rc::new(Type::Variant));
            let slot = if q.by_ref() { Slot::Ref(r) } else { self.home(&id.key(), r) };
            self.declare(id, Sym::Var(ty, slot))?;
        }
        if let Some(t) = &sig.ret {
            let r = self.alloc(p.name.pos)?;
            self.load_const(r, &default_value(t));
            if t.is_copied() {
                self.ext(extops::COPY, r, r, 0);
            }
            // Nested procedures may name the result by the function's name.
            if self.f().boxes.contains(&key) {
                self.f().boxes.insert("result".into());
            }
            let slot = self.home("result", r);
            self.f().result = Some((t.clone(), slot));
            self.f().syms.entry("result".into()).or_insert(Sym::Var(t.clone(), slot));
        }
        let outer_forwards = std::mem::take(&mut self.forwards);
        self.decls(decls)?;
        if let Some((id, _, _)) = self.forwards.values().next() {
            return fail(id.pos, format!("Unsatisfied forward '{}'", id.name));
        }
        self.forwards = outer_forwards;
        self.stmts(body)?;
        self.finish_body(end)?;
        let (proto, caps) = self.finish_func(p.name.pos)?;
        // By-reference arguments are cells/references, even for scalar types.
        // A host can supply a Variant of a different kind: keep the entry guard.
        let guards: Vec<u64> = sig.params.iter().map(|q| match (q.by_ref(), q.ty.as_deref()) {
            (false, Some(Type::Int(_) | Type::Enum(_))) => 1 << crate::value::T_INT,
            (false, Some(Type::Real(_))) => 1 << crate::value::T_FLOAT,
            (false, Some(Type::Bool)) => 1 << crate::value::T_BOOL,
            _ => 0,
        }).collect();
        if guards.iter().any(|&m| m != 0) {
            proto.set_param_guards(guards);
        }
        match slot {
            Slot::Global(s) => {
                let f = self.rt.new_closure(Closure { proto: Rc::new(proto), upvals: Box::default() });
                self.rt.globals[s as usize] = f;
            }
            Slot::Cell(cell) => {
                let mark = self.f().top;
                let r = self.alloc(p.name.pos)?;
                let child = self.f().b.child(Rc::new(proto));
                self.f().b.closure(r, child, &caps);
                self.f().b.abc(Op::SetCell, cell, r, 0);
                self.f().top = mark;
            }
            _ => unreachable!("procedures are global or in a cell"),
        }
        Ok(())
    }

    fn mismatch(&self, pos: Pos, from: &Type, to: &Type) -> CompileError {
        let env = &self.rt.env;
        CompileError::new(pos, format!("Type mismatch: {} expected, {} found", env.type_name(to), env.type_name(from)))
    }
}

/// The ordinal of a value of an ordinal type.
fn ordinal(v: &Value) -> Option<i64> {
    match v {
        Value::Int(n) => Some(*n),
        Value::Bool(b) => Some(*b as i64),
        Value::Char(c) => Some(*c as i64),
        _ => None,
    }
}

fn is_class(t: &Type) -> bool {
    matches!(t, Type::Class(_))
}

fn same_ref(a: &TypeRef, b: &TypeRef) -> bool {
    Rc::ptr_eq(a, b) || same(a, b)
}

const DOUBLE: Type = Type::Real(RealTy::Double);
