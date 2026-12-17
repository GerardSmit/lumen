//! Closed script output. Only fold side-effect-free operations on compiler
//! literals. No Python module, user function or import runs at build time.
//! Each reachable print, cleanup and terminal diagnostic is a native call.
//! The sole externally observable result other than output is the exit code.
use crate::ast::{Arguments, Expr, ExprKind as E, Module, Stmt, StmtKind as S};
use crate::compile::{literal, literals};
use crate::object::{Kind, Obj, Value};
use crate::vm::Interp;
use lumen_vm::bytecode::jit::llvm::{Compiler, Writer};
use std::collections::{BTreeMap, BTreeSet};

enum Stop {
    Reject(String),
    Raised(Obj),
}

impl From<String> for Stop {
    fn from(why: String) -> Self { Self::Reject(why) }
}

impl From<Obj> for Stop {
    fn from(exc: Obj) -> Self { Self::Raised(exc) }
}

type Flow<T> = Result<T, Stop>;

fn reject<T>(line: u32, why: &str) -> Flow<T> {
    Err(Stop::Reject(format!("line {line}: {why}")))
}

struct Script<'a, 'src> {
    it: &'a mut Interp,
    bindings: BTreeMap<&'src str, Value>,
    functions: BTreeMap<&'src str, &'src [Stmt]>,
    active: BTreeSet<&'src str>,
    sys: bool,
    budget: usize,
}

fn name(expr: &Expr) -> Option<&str> {
    if let E::Name { id, .. } = &expr.kind { Some(id) } else { None }
}

impl<'src> Script<'_, 'src> {
    fn available(&self, id: &str) -> bool {
        !matches!(id, "print" | "len" | "int" | "sys" | "ValueError" | "__debug__")
            && !self.bindings.contains_key(id) && !self.functions.contains_key(id)
    }

    fn operand(&mut self, e: &Expr) -> Flow<Value> {
        if let Some(v) = literal(e) { return Ok(v); }
        match &e.kind {
            E::List { elts, .. } if elts.len() <= 64 => {
                if let Some(items) = literals(elts) { return Ok(Value::list(items)); }
            }
            E::Name { id, .. } => {
                if let Some(v) = self.bindings.get(id.as_ref()) { return Ok(v.clone()); }
            }
            E::Subscript { value, slice, .. } => {
                let seq = self.operand(value)?;
                let idx = self.operand(slice)?;
                if matches!(idx, Value::Int(_)) { return Ok(self.it.getitem(&seq, &idx)?); }
            }
            E::Call { func, args, keywords } if keywords.is_empty() && args.len() == 1
                && matches!(name(func), Some("int" | "len")) => {
                let v = self.operand(&args[0])?;
                match name(func) {
                    Some("len") => return Ok(Value::Int(self.it.len_of(&v)? as i64)),
                    Some("int") if v.as_exact_str().is_some_and(str::is_ascii) => {
                        return Ok(crate::builtins::numeric::int_from_value(self.it, &v, None)?);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        reject(e.pos.line, "unproved Python stream operand")
    }

    fn call(&mut self, w: &mut Writer<'_, '_>, expr: &'src Expr) -> Flow<()> {
        let line = expr.pos.line;
        let E::Call { func, args, keywords } = &expr.kind else {
            return reject(line, "expected a closed Python call");
        };
        if !keywords.is_empty() { return reject(line, "stream keywords require a runtime binding"); }
        if name(func) == Some("print") {
            // An error in the last argument must precede ALL output from
            // this print. Only compiler-known immutable values reach here.
            let values = args.iter().map(|arg| self.operand(arg)).collect::<Flow<Vec<_>>>()?;
            for (i, v) in values.iter().enumerate() {
                if i != 0 { w.write(" ")?; }
                if let Value::Int(n) = v {
                    w.decimal(*n)?;
                } else if let Some(s) = v.as_exact_str() {
                    w.write(s)?;
                } else {
                    return reject(line, "expected text or a signed 64-bit integer");
                }
            }
            w.write("\n")?;
            return Ok(());
        }
        if let E::Attribute { value, attr, .. } = &func.kind {
            if self.sys && name(value) == Some("sys") && attr.as_ref() == "exit" && args.len() <= 1 {
                let values = args.iter().map(|arg| self.operand(arg)).collect::<Flow<Vec<_>>>()?;
                if !values.iter().all(|v| matches!(v, Value::None | Value::Int(_)) || v.as_exact_str().is_some()) {
                    return reject(line, "unsupported Python exit status");
                }
                let cls = self.it.exc_type("SystemExit");
                return Err(Stop::Raised(self.it.new_exc(&cls, values)));
            }
        }
        if let Some(id) = name(func) {
            if let Some(&body) = self.functions.get(id) {
                if !args.is_empty() || self.active.len() == 16 || !self.active.insert(id) {
                    return reject(line, "recursive or parameterized Python stream procedure");
                }
                let result = self.emit(w, body);
                self.active.remove(id);
                return result;
            }
        }
        reject(line, "unresolved Python stream call")
    }

    fn emit(&mut self, w: &mut Writer<'_, '_>, stmts: &'src [Stmt]) -> Flow<()> {
        for stmt in stmts {
            let line = stmt.pos.line;
            if self.budget == 0 { return reject(line, "Python script expansion budget"); }
            self.budget -= 1;
            w.location(line, stmt.pos.col);
            match &stmt.kind {
                S::Pass => {}
                S::Import(names) if self.active.is_empty() && names.len() == 1
                    && names[0].name.as_ref() == "sys" && names[0].asname.is_none() => self.sys = true,
                S::Assign { targets, value } if self.active.is_empty() && targets.len() == 1 => {
                    let Some(id) = name(&targets[0]).filter(|s| self.available(s)) else {
                        return reject(line, "mutable or shadowed Python stream binding");
                    };
                    let v = self.operand(value)?;
                    self.bindings.insert(id, v);
                }
                S::FunctionDef(f) if self.active.is_empty() && self.available(&f.name)
                    && !f.is_async && f.args == Arguments::default() && f.type_params.is_empty()
                    && f.decorators.is_empty() && f.returns.is_none() => {
                    self.functions.insert(&f.name, &f.body);
                }
                S::Expr(e) => self.call(w, e)?,
                S::Raise { exc: Some(e), cause: None } => {
                    if let E::Call { func, args, keywords } = &e.kind {
                        if name(func) == Some("ValueError") && args.len() == 1 && keywords.is_empty() {
                            if let Some(text) = self.operand(&args[0])?.as_exact_str() {
                                return Err(Stop::Raised(self.it.value_error(text)));
                            }
                        }
                    }
                    return reject(line, "unproved Python exception");
                }
                S::Try { body, handlers, finalbody, orelse, is_star: false }
                    if handlers.is_empty() && orelse.is_empty() => {
                    let pending = self.emit(w, body);
                    if matches!(pending, Err(Stop::Reject(_))) { return pending; }
                    self.emit(w, finalbody)?;
                    pending?;
                }
                _ => return reject(line, "unproved Python stream statement"),
            }
        }
        Ok(())
    }
}

pub(super) fn compile(
    it: &mut Interp, compiler: &mut Compiler, tree: &Module, module: &crate::bytecode::Code,
) -> Result<(), String> {
    // A later assignment makes a name local throughout a function, even
    // if control never reaches the assignment. Check the real scope data.
    for value in &module.consts {
        let Value::Obj(o) = value else { continue };
        let Kind::Code(code) = &o.kind else { continue };
        if !code.varnames.is_empty() || !code.cellvars.is_empty() || !code.freevars.is_empty()
            || code.flags & (crate::bytecode::CO_GENERATOR | crate::bytecode::CO_COROUTINE) != 0
        {
            return Err("Python stream procedures must be synchronous and have no locals".into());
        }
    }
    compiler.add_stream("main", |w| {
        let mut script = Script {
            it, bindings: BTreeMap::new(), functions: BTreeMap::new(),
            active: BTreeSet::new(), sys: false, budget: 4096,
        };
        match script.emit(w, &tree.body) {
            Ok(()) => Ok(0),
            Err(Stop::Reject(why)) => Err(why),
            Err(Stop::Raised(exc)) => {
                if let Some((status, message)) = script.it.exit_status(&exc) {
                    if let Some(text) = message { w.diagnostic(&text)?; }
                    return Ok(status);
                }
                w.diagnostic(&format!("{}\n", script.it.exc_header(&exc)))?;
                Ok(1)
            }
        }
    })
}
