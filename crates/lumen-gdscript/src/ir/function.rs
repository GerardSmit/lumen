//! The function being written: its registers, its visible variables and its loops, and the
//! compilation of a function declaration into one.

use std::rc::Rc;

use lumen_vm::ir::{Args, Builder, Capture, Compare, Const, FuncId, Handler, Label, Op, Reg, Type};

use super::class::constant_of;
use super::plan::{Base, Ty};
use super::{FnInfo, Lower};
use crate::ast::{self, Accessor, Expr, ExprKind, Func, Stmt, StmtKind};

/// A variable of the function: its register and its static type.
#[derive(Clone, Debug)]
pub struct Local {
    pub name: Rc<str>,
    pub reg: Reg,
    pub ty: Ty,
}

/// The labels `break` and `continue` jump to.
#[derive(Clone, Copy, Debug)]
pub struct LoopLabels {
    pub brk: Label,
    pub cont: Label,
}

pub struct Body {
    pub b: Builder,
    pub name: String,
    /// The class whose code this is.
    pub class: usize,
    /// Register 0 is the class, not an instance.
    pub is_static: bool,
    pub lambda: bool,
    /// The register holding `self` (the instance, or the class in a static function).
    pub self_reg: Option<Reg>,
    pub ret: Ty,
    /// The properties whose own name reads raw storage here, as this is their getter.
    pub direct_reads: Vec<Rc<str>>,
    /// Those whose own name writes it, as this is their setter.
    pub direct_writes: Vec<Rc<str>>,
    pub locals: Vec<Local>,
    /// Where each of the locals became visible.
    pub starts: Vec<Label>,
    /// The number of locals at the start of each open block, with the register it began at.
    pub scopes: Vec<(usize, Reg)>,
    pub loops: Vec<LoopLabels>,
    /// Variables of enclosing functions this lambda reads, by value, in capture order.
    pub captures: Vec<(Rc<str>, Capture)>,
}

impl Body {
    pub fn new(name: impl Into<String>, params: usize, class: usize, is_static: bool, lambda: bool, ret: Ty) -> Self {
        let name = name.into();
        Body {
            b: Builder::new(name.clone(), params),
            name,
            class,
            is_static,
            lambda,
            self_reg: Some(0),
            ret,
            direct_reads: Vec::new(),
            direct_writes: Vec::new(),
            locals: Vec::new(),
            starts: Vec::new(),
            scopes: Vec::new(),
            loops: Vec::new(),
            captures: Vec::new(),
        }
    }

    pub fn open_scope(&mut self) {
        let mark = self.b.mark();
        self.scopes.push((self.locals.len(), mark));
    }

    /// Forget the variables of the innermost block and reuse its registers.
    pub fn close_scope(&mut self) {
        if let Some((n, mark)) = self.scopes.pop() {
            self.forget(n);
            self.b.release(mark);
        }
    }

    /// Record where the locals from number `n` on stop being visible, and forget them.
    pub fn forget(&mut self, n: usize) {
        let to = self.b.here();
        let starts = self.starts.split_off(n);
        for (l, from) in self.locals.split_off(n).into_iter().zip(starts) {
            self.b.function().locals.push(lumen_vm::ir::Local { name: (&*l.name).into(), reg: l.reg, from, to });
        }
    }

    pub fn declare(&mut self, name: Rc<str>, reg: Reg, ty: Ty) {
        let from = self.b.here();
        self.locals.push(Local { name, reg, ty });
        self.starts.push(from);
    }

    pub fn local(&self, name: &str) -> Option<&Local> {
        self.locals.iter().rev().find(|l| &*l.name == name)
    }
}

impl Lower<'_> {
    /// The register holding `self` in the running function.
    pub fn self_reg(&self) -> Reg {
        self.bodies.last().and_then(|b| b.self_reg).unwrap_or(0)
    }

    /// Compile a function declaration (or a lambda) and return its number and, for a lambda, the
    /// variables it captures. Register 0 is `self`, also for a lambda, which is bound to it where it
    /// is made.
    pub fn compile_function(&mut self, name: &str, class: usize, is_static: bool, f: &Func, lambda: bool, accessor: Option<Rc<str>>) -> Result<(FuncId, Vec<Capture>), String> {
        let nuser = f.params.len();
        let pbase = 1;
        let counted = self.counted;
        let has_rest = f.rest.is_some();
        let rest_at = pbase + nuser;
        let count_at = rest_at + usize::from(counted && has_rest);
        let counts = counted && (has_rest || f.params.iter().any(|p| p.default.is_some()));
        let params = count_at + usize::from(counts);
        let ret = if f.ret_void {
            Ty::Void
        } else {
            match &f.ret {
                Some(t) => self.plan.resolve_type(&mut self.rt, class, t).map_err(|m| Self::error(f.line, m))?,
                None => Ty::Any,
            }
        };
        self.bodies.push(Body::new(name, params, class, is_static, lambda, ret.clone()));
        match accessor {
            Some(property) => {
                self.body().direct_reads.push(property.clone());
                self.body().direct_writes.push(property);
            }
            None if !lambda => {
                if let Some(name) = &f.name {
                    self.named_accessor(class, name);
                }
            }
            None => {}
        }
        self.b().at(f.line, 0);
        self.b().function().traits.method = true;
        self.b().function().traits.asynchronous = contains_await(&f.body);
        for (i, p) in f.params.iter().enumerate() {
            let t = match &p.ty {
                Some(t) => self.resolve_type(t, p.line)?,
                None => Ty::Any,
            };
            self.body().declare(p.name.clone(), pbase + i, t);
        }
        if let Some(r) = &f.rest {
            let reg = if counted {
                rest_at
            } else {
                let reg = self.b().reg();
                self.b().function().traits.variadic = true;
                self.b().emit(Op::RestList { dst: reg, tuple: false });
                reg
            };
            self.body().declare(r.name.clone(), reg, Ty::Builtin(crate::value::vt::ARRAY));
        }
        let mut defaults: Vec<Option<Const>> = vec![None; pbase + nuser];
        let mut code_defaults = false;
        for (i, p) in f.params.iter().enumerate() {
            if let Some(d) = &p.default {
                match constant_of(d).filter(|_| !counted) {
                    Some(c) => defaults[pbase + i] = Some(c),
                    None => code_defaults = !counted,
                }
            }
        }
        self.b().function().defaults = defaults;
        self.b().function().required = pbase + f.params.iter().position(|p| p.default.is_some()).unwrap_or(nuser);
        self.b().function().traits.marks_missing = code_defaults;
        let result = self.ir_type(&ret);
        self.b().function().result = result;
        for (i, p) in f.params.iter().enumerate() {
            let reg = pbase + i;
            if let Some(d) = &p.default {
                if counted {
                    let (skip, given) = (self.b().label(), self.b().reg());
                    self.b().constant(given, Const::Int(i as i64 + 1));
                    self.b().emit(Op::BranchCompare { op: Compare::Ge, lhs: count_at, rhs: given, when: true, to: skip });
                    let t = self.expr_to(d, reg)?;
                    if p.infer {
                        if let Some(l) = self.body().locals.iter_mut().find(|l| l.reg == reg) {
                            l.ty = t;
                        }
                    }
                    self.b().bind(skip);
                } else if constant_of(d).is_none() {
                    let skip = self.b().label();
                    self.b().branch_given(reg, skip);
                    self.expr_to(d, reg)?;
                    self.b().bind(skip);
                }
            }
            let ty = self.body().local(&p.name).map_or(Ty::Any, |l| l.ty.clone());
            if !ty.is_any() {
                self.guarantee(reg, &ty);
            }
        }
        if f.name.as_deref() == Some("_init") && !lambda && !calls_super_init(&f.body) {
            self.super_init_call(class)?;
        }
        self.block(&f.body)?;
        if !ret.is_any() && !matches!(ret, Ty::Void) && !lambda && !f.bodyless && !always_returns(&f.body) {
            return Err(Self::error(f.line, "Not all code paths return a value."));
        }
        self.body().forget(0);
        self.implicit_return();
        let captures: Vec<Capture> = self.body().captures.iter().map(|c| c.1.clone()).collect();
        self.b().function().captures = captures.len();
        let id = self.end_body()?;
        let required = f.params.iter().take_while(|p| p.default.is_none()).count() as u32;
        self.infos.insert(id, FnInfo { nuser: nuser as u32, required, rest: has_rest, coroutine: contains_await(&f.body), is_static });
        Ok((id, captures))
    }

    /// Note the properties of `class` and its bases that name the running function as their getter or
    /// setter.
    fn named_accessor(&mut self, class: usize, func: &str) {
        let is = |a: &Option<Accessor>| matches!(a, Some(Accessor::Named(n, _)) if &**n == func);
        let (mut reads, mut writes) = (Vec::new(), Vec::new());
        let mut cur = Some(class);
        while let Some(c) = cur {
            let k = &self.plan.classes[c];
            for field in k.fields.iter().chain(&k.statics) {
                if is(&field.decl.getter) {
                    reads.push(field.name.clone());
                }
                if is(&field.decl.setter) {
                    writes.push(field.name.clone());
                }
            }
            cur = match k.base {
                Some(Base::Script(b)) => Some(b),
                _ => None,
            };
        }
        self.body().direct_reads = reads;
        self.body().direct_writes = writes;
    }

    /// The end every function falls into, which is also where a run-time error lands when functions
    /// recover: the function returns null and its caller continues.
    pub fn implicit_return(&mut self) {
        if !self.recovers {
            return;
        }
        let (at, value) = (self.b().label(), self.b().reg());
        self.b().bind(at);
        self.b().constant(value, Const::Nil);
        self.b().ret(Args::one(value));
        self.b().function().frame_handler = Some(Handler { at, value, cleanup: false });
    }

    /// `_init` runs the parent's `_init` first when it does not call `super` itself.
    fn super_init_call(&mut self, class: usize) -> Result<(), String> {
        let Some(crate::ir::plan::Base::Script(parent)) = self.plan.classes[class].base.clone() else { return Ok(()) };
        let has_init = self.chain(parent).iter().any(|&k| self.plan.classes[k].methods.iter().any(|m| m.name.as_deref() == Some("_init")));
        if !has_init {
            return Ok(());
        }
        let receiver = self.self_reg();
        let callee = self.b().reg();
        let after = self.b().reg();
        self.load_class(class, after);
        self.b().emit(Op::GetParent { dst: callee, receiver, after, name: Const::text("_init") });
        self.b().emit(Op::Call { callee, receiver: None, args: Args::from(vec![receiver]), results: lumen_vm::ir::Results::NONE });
        Ok(())
    }
}

/// Whether the body calls the parent's `_init` with `super(...)`.
pub fn calls_super_init(body: &[Stmt]) -> bool {
    body.iter().any(|s| match &s.kind {
        StmtKind::Expr(Expr { kind: ExprKind::Super { name, args: Some(_) }, .. }) => name.as_deref().is_none_or(|n| n == "_init"),
        _ => false,
    })
}

/// Whether the body has an `await` outside of nested lambdas.
pub fn contains_await(body: &[Stmt]) -> bool {
    fn ex(e: &Expr) -> bool {
        use ExprKind::*;
        match &e.kind {
            Await(_) => true,
            Lambda(_) => false,
            Array(xs) => xs.iter().any(ex),
            Dict(xs) => xs.iter().any(|(k, v)| ex(k) || ex(v)),
            Unary(_, a) | Is { e: a, .. } | As { e: a, .. } | Attr { e: a, .. } | Preload(a) => ex(a),
            Binary(_, a, b) | Index { e: a, idx: b } => ex(a) || ex(b),
            Ternary { cond, then, other } => ex(cond) || ex(then) || ex(other),
            Call { callee, args } => ex(callee) || args.iter().any(ex),
            Super { args, .. } => args.as_ref().is_some_and(|a| a.iter().any(ex)),
            Assign { target, value, .. } => ex(target) || ex(value),
            _ => false,
        }
    }
    fn st(s: &Stmt) -> bool {
        use StmtKind::*;
        match &s.kind {
            Var(v) => v.value.as_ref().is_some_and(ex),
            Const(c) => ex(&c.value),
            Expr(e) => ex(e),
            Assign { target, value, .. } => ex(target) || ex(value),
            If { cond, then, elifs, other } => ex(cond) || contains_await(then) || elifs.iter().any(|(c, b)| ex(c) || contains_await(b)) || other.as_ref().is_some_and(|o| contains_await(o)),
            While { cond, body } => ex(cond) || contains_await(body),
            For { iter, body, .. } => ex(iter) || contains_await(body),
            Match { subject, branches } => ex(subject) || branches.iter().any(|b| b.guard.as_ref().is_some_and(ex) || contains_await(&b.body)),
            Return(Some(e)) => ex(e),
            Assert { cond, msg } => ex(cond) || msg.as_ref().is_some_and(ex),
            _ => false,
        }
    }
    body.iter().any(st)
}

/// Whether every path through `body` ends in `return`, or never falls through.
pub fn always_returns(body: &[Stmt]) -> bool {
    body.iter().any(|s| match &s.kind {
        StmtKind::Return(_) => true,
        StmtKind::If { then, elifs, other: Some(o), .. } => always_returns(then) && elifs.iter().all(|(_, b)| always_returns(b)) && always_returns(o),
        StmtKind::Match { branches, .. } => {
            branches.iter().any(|b| b.guard.is_none() && b.patterns.iter().any(|p| matches!(p, ast::Pattern::Wildcard | ast::Pattern::Bind(..))))
                && branches.iter().all(|b| always_returns(&b.body))
        }
        StmtKind::While { cond, body } => matches!(cond.kind, ExprKind::Lit(ast::Lit::Bool(true))) && !contains_break(body),
        _ => false,
    })
}

fn contains_break(body: &[Stmt]) -> bool {
    body.iter().any(|s| match &s.kind {
        StmtKind::Break => true,
        StmtKind::If { then, elifs, other, .. } => contains_break(then) || elifs.iter().any(|(_, b)| contains_break(b)) || other.as_ref().is_some_and(|o| contains_break(o)),
        StmtKind::Match { branches, .. } => branches.iter().any(|b| contains_break(&b.body)),
        _ => false,
    })
}
