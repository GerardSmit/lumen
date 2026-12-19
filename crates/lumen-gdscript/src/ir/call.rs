//! Calls: methods of script classes, methods of values, global functions and constructors.

use lumen_bind::signature;
use lumen_vm::aot_abi::dynamic::{self as abi, Intrinsic};
use lumen_vm::ir::{Args, Const, Narrow, Op, Reg, Results};

use super::expr::Name;
use super::plan::{Base, Ty};
use super::{Lower, HOST};
use crate::ast::{Expr, ExprKind};
use crate::value::vt;

impl Lower<'_> {
    pub fn call(&mut self, callee: &Expr, args: &[Expr], dst: Reg, line: u32) -> Result<Ty, String> {
        match &callee.kind {
            ExprKind::Ident(n) => self.call_name(n, args, dst, line),
            ExprKind::Attr { e: obj, name } => self.call_attr(obj, name, args, dst, line),
            _ => Err(Self::error(line, "Cannot call an expression; use \".call()\".")),
        }
    }

    /// Whether the native class the running class derives from has a method `name`.
    pub(super) fn native_method(&mut self, name: &str) -> bool {
        let mut c = self.body().class;
        let native = loop {
            match self.plan.classes[c].base.clone() {
                Some(Base::Script(b)) => c = b,
                Some(Base::Native(n)) => break n,
                None => break "RefCounted".into(),
            }
        };
        self.rt.class(&native).is_some_and(|g| {
            // SAFETY: native classes are immutable once the runtime is set up.
            let k = unsafe { crate::class::class_ref(&g) };
            k.natives.contains_key(name)
        })
    }

    fn call_name(&mut self, n: &str, args: &[Expr], dst: Reg, line: u32) -> Result<Ty, String> {
        match self.resolve(n, line)? {
            Some(Name::Method(c)) => {
                let ret = self.method_ret(c, n);
                let receiver = if self.method_is_static(c, n) {
                    self.class_reg_of(c)
                } else if self.body().is_static {
                    return Err(Self::error(line, format!("Cannot call non-static function \"{n}()\" from a static function.")));
                } else {
                    self.self_reg()
                };
                self.call_method(receiver, n, args, dst)?;
                Ok(ret)
            }
            Some(Name::Global(_) | Name::Field(..)) if !self.body().is_static && self.native_method(n) => {
                let receiver = self.self_reg();
                self.call_method(receiver, n, args, dst)?;
                Ok(Ty::Any)
            }
            Some(Name::Global(g)) => self.call_global(&g, args, dst, line),
            _ => Err(Self::error(line, format!("Function \"{n}()\" not found in base self."))),
        }
    }

    /// Call the global `name`: a conversion to a builtin type, a constructor, or a function.
    fn call_global(&mut self, name: &str, args: &[Expr], dst: Reg, line: u32) -> Result<Ty, String> {
        let conversion = match name {
            "int" => Some((Intrinsic::ToInteger, Ty::Builtin(vt::INT))),
            "float" => Some((Intrinsic::ToNumber, Ty::Builtin(vt::FLOAT))),
            "bool" => Some((Intrinsic::ToBool, Ty::Builtin(vt::BOOL))),
            "Array" => Some((Intrinsic::ListFrom, Ty::Builtin(vt::ARRAY))),
            "Dictionary" => Some((Intrinsic::MapFrom, Ty::Builtin(vt::DICTIONARY))),
            _ => None,
        };
        let regs = self.operands(&args.iter().collect::<Vec<_>>())?;
        if let Some((id, ty)) = conversion {
            if name != "Array" && name != "Dictionary" && regs.len() != 1 {
                return Err(Self::error(line, format!("Invalid number of arguments for \"{name}()\" call.")));
            }
            self.b().library(dst, id, Args::from(regs));
            if id == Intrinsic::ToNumber { self.b().convert(dst, dst, abi::NUM, Narrow::Wrap); }
            return Ok(ty);
        }
        let ty = vt::by_name(name).filter(|&i| i != vt::OBJECT).map_or(Ty::Any, Ty::Builtin);
        if matches!(ty, Ty::Builtin(29..=38)) && !self.packed_values {
            if regs.is_empty() {
                self.b().emit(Op::New { dst, kind: abi::LIST, items: vec![] });
            } else {
                self.b().library(dst, Intrinsic::ListFrom, Args::from(regs));
            }
            self.bind_label_elements(dst, &ty);
            return Ok(ty);
        }
        let global = super::expr::constructor(name);
        let f = self.b().reg();
        self.b().get_global(f, Const::text(&global));
        self.b().emit(Op::Call { callee: f, receiver: None, args: Args::from(regs), results: Results::one(dst) });
        Ok(ty)
    }

    fn call_attr(&mut self, obj: &Expr, name: &str, args: &[Expr], dst: Reg, line: u32) -> Result<Ty, String> {
        if let Some(c) = self.static_class(obj)? {
            let ret = if name == "new" { Ty::Class(c) } else { self.method_ret(c, name) };
            let class = self.class_reg_of(c);
            self.call_method(class, name, args, dst)?;
            return Ok(ret);
        }
        if let ExprKind::Ident(n) = &obj.kind {
            if let Some(Name::Global(global)) = self.resolve(n, line)? {
                if let Some(module) = self.native_module(&global) {
                    return self.call_module(&global, &module, name, args, dst, line);
                }
            }
        }
        let (ro, to) = self.expr(obj)?;
        let ret = match &to {
            Ty::Class(c) => self.method_ret(*c, name),
            _ => Ty::Any,
        };
        let _ = line;
        self.call_method(ro, name, args, dst)?;
        Ok(ret)
    }

    /// Call function `name` of the native module in global `global`, as its signature says: the
    /// module passes no receiver.
    fn call_module(&mut self, global: &str, module: &signature::Module, name: &str, args: &[Expr], dst: Reg, line: u32) -> Result<Ty, String> {
        let Some(f) = module.function(HOST, name) else {
            return Err(Self::error(line, format!("Static function \"{name}()\" not found in base \"{global}\".")));
        };
        let (most, least) = (f.named().count(), f.named().filter(|p| !p.optional()).count());
        if args.len() < least {
            return Err(Self::error(line, format!("Too few arguments for \"{name}()\" call. Expected at least {least} but received {}.", args.len())));
        }
        if args.len() > most && !f.has_varargs() {
            return Err(Self::error(line, format!("Too many arguments for \"{name}()\" call. Expected at most {most} but received {}.", args.len())));
        }
        let ret = match f.ret {
            signature::Type::Bool => Ty::Builtin(vt::BOOL),
            signature::Type::Int(_) | signature::Type::Index => Ty::Builtin(vt::INT),
            signature::Type::Float(_) => Ty::Builtin(vt::FLOAT),
            signature::Type::Str => Ty::Builtin(vt::STRING),
            _ => Ty::Any,
        };
        self.use_module(global);
        let (object, callee) = (self.b().reg(), self.b().reg());
        self.b().get_global(object, Const::text(global));
        self.b().get_field(callee, object, Const::text(name));
        let regs = self.operands(&args.iter().collect::<Vec<_>>())?;
        self.b().emit(Op::Call { callee, receiver: None, args: Args::from(regs), results: Results::one(dst) });
        Ok(ret)
    }

    fn class_reg_of(&mut self, c: usize) -> Reg {
        let r = self.b().reg();
        self.load_class(c, r);
        r
    }

    /// Call method `name` of the value in `receiver`: the function and its receiver are looked up
    /// together, then called with the receiver first and `args` behind it.
    pub fn call_method(&mut self, receiver: Reg, name: &str, args: &[Expr], dst: Reg) -> Result<(), String> {
        let f = self.b().regs(2);
        self.b().emit(Op::Method { dst: f, on: receiver, name: Const::text(name) });
        let mut all = vec![f + 1];
        all.extend(self.operands(&args.iter().collect::<Vec<_>>())?);
        self.b().emit(Op::Call { callee: f, receiver: None, args: Args::from(all), results: Results::one(dst) });
        Ok(())
    }

    fn method_is_static(&self, c: usize, name: &str) -> bool {
        self.plan.classes[c].methods.iter().any(|m| m.name.as_deref() == Some(name) && m.is_static)
    }

    /// The declared return type of method `name` of class `c`.
    pub fn method_ret(&mut self, c: usize, name: &str) -> Ty {
        let Some(f) = self.plan.classes[c].methods.iter().find(|m| m.name.as_deref() == Some(name)).cloned() else {
            return Ty::Any;
        };
        if f.ret_void {
            return Ty::Void;
        }
        match &f.ret {
            Some(t) => self.plan.resolve_type(&mut self.rt, c, t).unwrap_or(Ty::Any),
            None => Ty::Any,
        }
    }
}
