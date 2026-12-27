//! Expressions, and the closures that expressions create: lambdas, functions, annotations and
//! the scopes of PEP 695 type parameters.

use std::rc::Rc;

use lumen_vm::aot_abi::dynamic::{self as abi, Intrinsic};
use lumen_vm::ir::{Args, Arith, Compare, Const, Op, Part, Reg, Results};

use super::function::{free_names, Body, Fx};
use super::{fail, R};
use crate::ast::{Arguments, BinOp, BoolOp, CmpOp, Constant, Ctx, Expr, ExprKind, Keyword, Pos, TypeParam, TypeParamKind, UnaryOp};
use crate::compile::{docstring, literal};
use crate::object::{Kind, Value};
use crate::symtable;

/// More items than a display keeps alive at once.
const BIG: usize = 30;

/// A constant a frozen set constant can hold.
fn scalar(c: &Const) -> bool {
    matches!(c, Const::Int(_) | Const::Bool(_) | Const::Num(_) | Const::Text(_))
}

/// The constants of a display whose items are all constants.
fn constants(elts: &[Expr]) -> Option<Vec<Const>> {
    elts.iter().map(|x| literal(x).and_then(|v| super::constant(&v))).collect()
}

/// The arithmetic of a binary operator, or None for `@`, which is a library function.
fn arith(op: BinOp) -> Option<Arith> {
    Some(match op {
        BinOp::Add => Arith::Add,
        BinOp::Sub => Arith::Sub,
        BinOp::Mult => Arith::Mul,
        BinOp::Div => Arith::Div,
        BinOp::FloorDiv => Arith::IDiv,
        BinOp::Mod => Arith::Mod,
        BinOp::Pow => Arith::Pow,
        BinOp::LShift => Arith::Shl,
        BinOp::RShift => Arith::Shr,
        BinOp::BitOr => Arith::Or,
        BinOp::BitXor => Arith::Xor,
        BinOp::BitAnd => Arith::And,
        BinOp::MatMult => return None,
    })
}

fn is_starred(e: &Expr) -> bool {
    matches!(e.kind, ExprKind::Starred { .. })
}

impl<'c, 'a> Fx<'c, 'a> {
    /// The value of `e` in a new register.
    pub fn expr(&mut self, e: &'a Expr) -> R<Reg> {
        let dst = self.b.reg();
        self.expr_to(e, dst)?;
        Ok(dst)
    }

    /// Writes the value of `e` into `dst`, which is allocated by the caller.
    pub fn expr_to(&mut self, e: &'a Expr, dst: Reg) -> R<()> {
        self.at(e.pos);
        let mark = self.b.mark();
        let result = self.expr_kind(e, dst);
        self.b.release(mark);
        result
    }

    fn expr_kind(&mut self, e: &'a Expr, dst: Reg) -> R<()> {
        match &e.kind {
            ExprKind::Constant(c) => {
                let v = crate::compile::const_value(c);
                self.value_to(&v, dst, e.pos.line)?;
            }
            ExprKind::Name { id, ctx: Ctx::Load } => self.name_load(dst, id)?,
            ExprKind::Name { .. } => return fail(e.pos.line, "a name used as a target is not a value"),
            ExprKind::BoolOp { op, values } => {
                let end = self.b.label();
                for (i, v) in values.iter().enumerate() {
                    self.expr_to(v, dst)?;
                    if i + 1 < values.len() {
                        let t = self.b.reg();
                        self.b.emit(Op::Truth { dst: t, src: dst, negate: false });
                        self.b.branch(t, *op == BoolOp::Or, end);
                    }
                }
                self.b.bind(end);
            }
            ExprKind::NamedExpr { target, value } => {
                self.expr_to(value, dst)?;
                match &target.kind {
                    ExprKind::Name { id, .. } => self.name_store(id, dst)?,
                    _ => return fail(e.pos.line, "an assignment expression needs a name"),
                }
            }
            ExprKind::BinOp { left, op, right } => {
                let l = self.expr(left)?;
                let r = self.expr(right)?;
                self.at(e.pos);
                match arith(*op) {
                    Some(a) => self.b.binary(dst, a, l, r),
                    None => {
                        let m = self.helper("__matmul", vec![l, r]);
                        self.b.copy(dst, m);
                    }
                }
            }
            ExprKind::UnaryOp { op, operand } => {
                if let Some(v) = literal(e) {
                    return self.value_to(&v, dst, e.pos.line);
                }
                let src = self.expr(operand)?;
                self.at(e.pos);
                match op {
                    UnaryOp::Not => self.b.emit(Op::Truth { dst, src, negate: true }),
                    UnaryOp::Invert => self.b.emit(Op::Invert { dst, src }),
                    UnaryOp::USub => self.b.emit(Op::Negate { dst, src }),
                    UnaryOp::UAdd => {
                        let p = self.helper("__pos", vec![src]);
                        self.b.copy(dst, p);
                    }
                }
            }
            ExprKind::Lambda { args, body } => {
                let key = e as *const Expr as usize;
                self.make_function(dst, key, "<lambda>", args, None, Body::Expr(body), e.pos.line, None)?;
            }
            ExprKind::IfExp { test, body, orelse } => {
                let t = self.cond(test)?;
                let els = self.b.label();
                let end = self.b.label();
                self.b.branch(t, false, els);
                self.expr_to(body, dst)?;
                self.b.jump(end);
                self.b.bind(els);
                self.expr_to(orelse, dst)?;
                self.b.bind(end);
            }
            ExprKind::Dict { keys, values } if keys.len() <= BIG / 2 && keys.iter().all(Option::is_some) => {
                let mut items = Vec::with_capacity(2 * keys.len());
                for (k, v) in keys.iter().flatten().zip(values.iter()) {
                    items.push(self.expr(k)?);
                    items.push(self.expr(v)?);
                }
                self.b.emit(Op::New { dst, kind: abi::MAP, items });
            }
            ExprKind::Dict { keys, values } => {
                self.b.emit(Op::New { dst, kind: abi::MAP, items: vec![] });
                for (k, v) in keys.iter().zip(values.iter()) {
                    match k {
                        Some(k) => {
                            let kr = self.expr(k)?;
                            let vr = self.expr(v)?;
                            self.b.emit(Op::SetIndex { on: dst, key: kr, src: vr });
                        }
                        None => {
                            let from = self.expr(v)?;
                            self.b.emit(Op::Extend { to: dst, from });
                        }
                    }
                }
            }
            ExprKind::Set(elts) => self.display(dst, elts, abi::SET)?,
            ExprKind::List { elts, .. } => self.display(dst, elts, abi::LIST)?,
            ExprKind::Tuple { .. } if literal(e).is_some() => {
                let v = literal(e).unwrap_or_default();
                self.value_to(&v, dst, e.pos.line)?;
            }
            ExprKind::Tuple { elts, .. } => {
                if elts.iter().any(is_starred) {
                    let list = self.b.reg();
                    self.display(list, elts, abi::LIST)?;
                    self.b.library(dst, Intrinsic::ToTuple, [list]);
                } else {
                    self.display(dst, elts, abi::TUPLE)?;
                }
            }
            ExprKind::ListComp { elt, generators } => {
                self.comprehension(e, generators, &[&**elt], super::comprehension::Kind::List, dst)?
            }
            ExprKind::SetComp { elt, generators } => {
                self.comprehension(e, generators, &[&**elt], super::comprehension::Kind::Set, dst)?
            }
            ExprKind::DictComp { key, value, generators } => {
                self.comprehension(e, generators, &[&**key, &**value], super::comprehension::Kind::Dict, dst)?
            }
            ExprKind::GeneratorExp { elt, generators } => {
                self.comprehension(e, generators, &[&**elt], super::comprehension::Kind::Gen, dst)?
            }
            ExprKind::Await(v) => {
                let src = self.expr(v)?;
                self.b.emit(Op::Await { dst, src });
            }
            ExprKind::Yield(v) => {
                let value = match v {
                    Some(v) => self.expr(v)?,
                    None => {
                        let r = self.b.reg();
                        self.b.constant(r, Const::Nil);
                        r
                    }
                };
                self.b.emit(Op::Yield { values: Args::one(value), results: Results::one(dst) });
            }
            ExprKind::YieldFrom(v) => {
                let src = self.expr(v)?;
                self.b.emit(Op::Delegate { dst, src });
            }
            ExprKind::Compare { left, ops, comparators } => {
                let mut prev = self.expr(left)?;
                let end = self.b.label();
                for (i, (op, right)) in ops.iter().zip(comparators.iter()).enumerate() {
                    let cur = self.expr(right)?;
                    self.compare_to(dst, *op, prev, cur);
                    if i + 1 < ops.len() {
                        let t = self.b.reg();
                        self.b.emit(Op::Truth { dst: t, src: dst, negate: false });
                        self.b.branch(t, false, end);
                    }
                    prev = cur;
                }
                self.b.bind(end);
            }
            ExprKind::Call { func, args, keywords } => self.call_to(e, func, args, keywords, dst)?,
            ExprKind::JoinedStr(parts) => {
                let regs = parts.iter().map(|p| self.expr(p)).collect::<R<Vec<Reg>>>()?;
                if regs.is_empty() {
                    self.b.constant(dst, Const::text(""));
                } else {
                    self.at(e.pos);
                    self.b.emit(Op::Concat { dst, parts: regs });
                }
            }
            ExprKind::FormattedValue { value, conversion, format_spec } => {
                let mut v = self.expr(value)?;
                let spec = match format_spec {
                    Some(s) => Some(self.expr(s)?),
                    None => None,
                };
                self.at(e.pos);
                let quoted = matches!(conversion, Some('r'));
                match conversion {
                    Some('a') => v = self.helper("ascii", vec![v]),
                    Some('s') => v = self.helper("str", vec![v]),
                    _ => {}
                }
                if conversion.is_none() && spec.is_some() && self.cx.flags.formats {
                    let r = self.helper("_format_spec", vec![v, spec.unwrap_or(v)]);
                    self.b.copy(dst, r);
                } else {
                    self.b.emit(Op::Format { dst, src: v, quoted, spec });
                }
            }
            ExprKind::TemplateStr(parts) => self.template_to(parts, dst)?,
            ExprKind::Interpolation { .. } => return fail(e.pos.line, "an interpolation outside a t-string"),
            ExprKind::Attribute { value, attr, ctx: Ctx::Load } => {
                let obj = self.expr(value)?;
                self.at(e.pos);
                self.get_attribute(dst, obj, attr);
            }
            ExprKind::Attribute { .. } => return fail(e.pos.line, "an attribute used as a target is not a value"),
            ExprKind::Subscript { value, slice, .. } => {
                let obj = self.expr(value)?;
                match &slice.kind {
                    ExprKind::Slice { lower, upper, step } => {
                        let range = self.slice_range(lower.as_deref(), upper.as_deref(), step.as_deref())?;
                        self.at(e.pos);
                        self.b.emit(Op::GetSlice { dst, on: obj, range });
                    }
                    _ => {
                        let key = self.expr(slice)?;
                        self.at(e.pos);
                        self.b.emit(Op::GetIndex { dst, on: obj, key });
                    }
                }
            }
            ExprKind::Starred { .. } => return fail(e.pos.line, "a starred expression is only allowed in a call or a display"),
            ExprKind::Slice { lower, upper, step } => {
                let mut args = Vec::with_capacity(3);
                for part in [lower, upper, step] {
                    args.push(match part {
                        Some(x) => self.expr(x)?,
                        None => {
                            let n = self.b.reg();
                            self.b.constant(n, Const::Nil);
                            n
                        }
                    });
                }
                let r = self.helper("slice", args);
                self.b.copy(dst, r);
            }
        }
        Ok(())
    }

    /// The value of a constant of any shape, written into `dst`.
    pub fn value_to(&mut self, v: &Value, dst: Reg, line: u32) -> R<()> {
        if let Some(c) = super::constant(v) {
            self.b.constant(dst, c);
            return Ok(());
        }
        if let Some(items) = v.tuple_items() {
            let regs = items.iter().map(|x| {
                let r = self.b.reg();
                self.value_to(x, r, line).map(|()| r)
            }).collect::<R<Vec<Reg>>>()?;
            self.b.emit(Op::New { dst, kind: abi::TUPLE, items: regs });
            return Ok(());
        }
        match v {
            Value::Ellipsis => self.b.get_global(dst, "Ellipsis"),
            Value::NotImplemented => self.b.get_global(dst, "NotImplemented"),
            Value::Obj(o) => match &o.kind {
                Kind::Complex(re, im) => {
                    let (re, im) = (*re, *im);
                    let r = self.b.reg();
                    let i = self.b.reg();
                    self.b.constant(r, Const::Num(re));
                    self.b.constant(i, Const::Num(im));
                    let f = self.b.reg();
                    self.b.get_global(f, "complex");
                    self.b.call(dst, f, [r, i]);
                }
                _ => return fail(line, "a constant of this type is not supported"),
            },
            _ => return fail(line, "a constant of this type is not supported"),
        }
        Ok(())
    }

    /// The truth of `e` as a bool register.
    pub fn cond(&mut self, e: &'a Expr) -> R<Reg> {
        let v = self.expr(e)?;
        let t = self.b.reg();
        self.b.emit(Op::Truth { dst: t, src: v, negate: false });
        Ok(t)
    }

    /// `dst` is `left op right`.
    pub fn compare_to(&mut self, dst: Reg, op: CmpOp, left: Reg, right: Reg) {
        match op {
            CmpOp::Eq => self.b.compare(dst, Compare::Eq, left, right),
            CmpOp::NotEq => self.b.compare(dst, Compare::Ne, left, right),
            CmpOp::Lt => self.b.compare(dst, Compare::Lt, left, right),
            CmpOp::LtE => self.b.compare(dst, Compare::Le, left, right),
            CmpOp::Gt => self.b.compare(dst, Compare::Gt, left, right),
            CmpOp::GtE => self.b.compare(dst, Compare::Ge, left, right),
            CmpOp::Is => self.b.compare(dst, Compare::Same, left, right),
            CmpOp::IsNot => {
                self.b.compare(dst, Compare::Same, left, right);
                self.b.emit(Op::Truth { dst, src: dst, negate: true });
            }
            CmpOp::In => self.b.emit(Op::Contains { dst, item: left, on: right }),
            CmpOp::NotIn => {
                self.b.emit(Op::Contains { dst, item: left, on: right });
                self.b.emit(Op::Truth { dst, src: dst, negate: true });
            }
        }
    }

    /// `dst` is a list, set or tuple of the elements, with starred ones unpacked into it.
    fn display(&mut self, dst: Reg, elts: &'a [Expr], kind: u32) -> R<()> {
        if elts.iter().any(is_starred) {
            self.b.emit(Op::New { dst, kind, items: vec![] });
            for x in elts {
                match &x.kind {
                    ExprKind::Starred { value, .. } => {
                        let from = self.expr(value)?;
                        self.b.emit(Op::Extend { to: dst, from });
                    }
                    _ => {
                        let r = self.expr(x)?;
                        self.b.emit(Op::Append { to: dst, items: Args::one(r) });
                    }
                }
            }
        } else if let Some(run) = constants(elts).filter(|run| elts.len() > 2 && kind != abi::TUPLE && (kind != abi::SET || run.iter().all(scalar))) {
            // As in CPython, more than two constants are one frozen constant that the new
            // container copies, which orders the colliding items of a set as that copy does.
            let k = self.b.reg();
            self.b.constant(k, if kind == abi::SET { Const::FrozenSet(run) } else { Const::Tuple(run) });
            self.b.emit(Op::New { dst, kind, items: vec![] });
            self.b.emit(Op::Extend { to: dst, from: k });
        } else if elts.len() > BIG && kind == abi::TUPLE {
            let list = self.b.reg();
            self.display(list, elts, abi::LIST)?;
            self.b.library(dst, Intrinsic::ToTuple, [list]);
        } else if elts.len() > BIG {
            // A long display grows item by item, so its items are not all alive at once.
            self.b.emit(Op::New { dst, kind, items: vec![] });
            for x in elts {
                let r = self.expr(x)?;
                self.b.emit(Op::Append { to: dst, items: Args::one(r) });
            }
        } else {
            let regs = elts.iter().map(|x| self.expr(x)).collect::<R<Vec<Reg>>>()?;
            self.b.emit(Op::New { dst, kind, items: regs });
        }
        Ok(())
    }

    /// Arguments, some of which stand for all that an iterable yields, for a call with `others` of its own.
    pub(super) fn parts(&mut self, args: &'a [Expr], others: usize) -> R<Vec<Part>> {
        if args.len() + others > Part::MOST {
            let list = self.b.reg();
            self.display(list, args, abi::LIST)?;
            return Ok(vec![Part::All(list)]);
        }
        args.iter().map(|x| {
            let ExprKind::Starred { value, .. } = &x.kind else { return Ok(Part::One(self.expr(x)?)) };
            let (src, dst) = (self.expr(value)?, self.b.reg());
            self.b.emit(Op::Expand { dst, src });
            Ok(Part::All(dst))
        }).collect()
    }

    fn call_to(&mut self, e: &'a Expr, func: &'a Expr, args: &'a [Expr], keywords: &'a [Keyword], dst: Reg) -> R<()> {
        let plain = keywords.is_empty() && !args.iter().any(is_starred);
        let callee = match &func.kind {
            ExprKind::Attribute { value, attr, .. } if plain => {
                let on = self.expr(value)?;
                let f = self.b.regs(2);
                self.at(func.pos);
                let name = Const::text(&self.key(attr));
                self.b.emit(Op::Method { dst: f, on, name });
                let mut regs = vec![f + 1];
                for x in args { regs.push(self.expr(x)?); }
                self.at(e.pos);
                self.b.call(dst, f, regs);
                return Ok(());
            }
            ExprKind::Attribute { value, attr, .. } => {
                let obj = self.expr(value)?;
                let f = self.b.reg();
                self.at(func.pos);
                self.get_attribute(f, obj, attr);
                f
            }
            _ => self.expr(func)?,
        };
        self.at(e.pos);
        if let (ExprKind::Name { id, .. }, [], []) = (&func.kind, args, keywords) {
            let class = self.var("__class__").filter(|_| &**id == "super" && self.var("super").is_none());
            if let (Some(class), Some(receiver)) = (class, self.receiver.clone()) {
                let (of, on) = (self.b.reg(), self.b.reg());
                self.read_var(of, "__class__", class);
                self.name_load(on, &receiver)?;
                self.b.call(dst, callee, [of, on]);
                return Ok(());
            }
        }
        if plain {
            let regs = args.iter().map(|x| self.expr(x)).collect::<R<Vec<Reg>>>()?;
            self.b.call(dst, callee, regs);
            return Ok(());
        }
        let parts = self.parts(args, 0)?;
        let names = if keywords.is_empty() {
            None
        } else {
            let map = self.b.reg();
            self.b.emit(Op::New { dst: map, kind: abi::MAP, items: vec![] });
            for k in keywords {
                match &k.arg {
                    Some(name) => {
                        let key = self.b.reg();
                        self.b.constant(key, Const::text(name));
                        let v = self.expr(&k.value)?;
                        self.b.emit(Op::SetIndex { on: map, key, src: v });
                    }
                    None => {
                        let from = self.expr(&k.value)?;
                        self.helper("__kw_merge", vec![map, from, callee]);
                    }
                }
            }
            Some(map)
        };
        self.b.emit(Op::CallList { dst, callee, receiver: None, parts, names });
        Ok(())
    }

    fn template_to(&mut self, parts: &'a [Expr], dst: Reg) -> R<()> {
        let mut strings = vec![String::new()];
        let mut fields: Vec<&'a Expr> = Vec::new();
        for p in parts {
            match &p.kind {
                ExprKind::Constant(Constant::Str(s)) => strings.last_mut().map(|x| x.push_str(s)).unwrap_or(()),
                ExprKind::Interpolation { .. } => {
                    fields.push(p);
                    strings.push(String::new());
                }
                _ => return fail(p.pos.line, "a bad part of a t-string"),
            }
        }
        let mut string_regs = Vec::with_capacity(strings.len());
        for s in &strings {
            let r = self.b.reg();
            self.b.constant(r, Const::text(s));
            string_regs.push(r);
        }
        let strings_tuple = self.b.reg();
        self.b.emit(Op::New { dst: strings_tuple, kind: abi::TUPLE, items: string_regs });
        let mut interps = Vec::with_capacity(fields.len());
        for f in &fields {
            let ExprKind::Interpolation { value, str, conversion, format_spec } = &f.kind else {
                return fail(f.pos.line, "a bad interpolation");
            };
            let v = self.expr(value)?;
            let text = self.b.reg();
            self.b.constant(text, Const::text(str));
            let conv = self.b.reg();
            match conversion {
                Some(c) => self.b.constant(conv, Const::text(c.encode_utf8(&mut [0; 4]))),
                None => self.b.constant(conv, Const::Nil),
            }
            let spec = match format_spec {
                Some(s) => self.expr(s)?,
                None => {
                    let r = self.b.reg();
                    self.b.constant(r, Const::text(""));
                    r
                }
            };
            let tuple = self.b.reg();
            self.b.emit(Op::New { dst: tuple, kind: abi::TUPLE, items: vec![v, text, conv, spec] });
            let interp = self.helper("_interpolation", vec![tuple]);
            interps.push(interp);
        }
        let interps_tuple = self.b.reg();
        self.b.emit(Op::New { dst: interps_tuple, kind: abi::TUPLE, items: interps });
        let r = self.helper("_template", vec![strings_tuple, interps_tuple]);
        self.b.copy(dst, r);
        Ok(())
    }

    /// The defaults of a signature, evaluated where the function is created: the positional ones as
    /// a tuple, the keyword ones as a map.
    pub fn defaults_values(&mut self, args: &'a Arguments) -> R<(Option<Reg>, Option<Reg>)> {
        let pos = if args.defaults.is_empty() {
            None
        } else {
            let regs = args.defaults.iter().map(|d| self.expr(d)).collect::<R<Vec<Reg>>>()?;
            let t = self.b.reg();
            self.b.emit(Op::New { dst: t, kind: abi::TUPLE, items: regs });
            Some(t)
        };
        let kw = if args.kw_defaults.iter().all(Option::is_none) {
            None
        } else {
            let m = self.b.reg();
            self.b.emit(Op::New { dst: m, kind: abi::MAP, items: vec![] });
            for (arg, default) in args.kwonlyargs.iter().zip(args.kw_defaults.iter()) {
                if let Some(d) = default {
                    let k = self.b.reg();
                    let key = self.key(&arg.arg);
                    self.b.constant(k, Const::text(&key));
                    let v = self.expr(d)?;
                    self.b.emit(Op::SetIndex { on: m, key: k, src: v });
                }
            }
            Some(m)
        };
        Ok((pos, kw))
    }

    /// The qualified name a function defined here gets.
    pub fn qualname_of(&self, name: &str) -> String {
        use crate::symtable::{AnnKind, Sc, ScopeKind};
        // A `<generic parameters of X>` scope does not show: names inside it are named from the
        // scope around it.
        let (scope, qual) = match (&self.sc().ann, &self.outer) {
            (Some(AnnKind::TypeParams), Some((scope, qual))) => (*scope, qual.as_str()),
            _ => (self.scope, self.qual.as_str()),
        };
        let sc = &self.src.scopes.scopes[scope];
        if sc.kind != ScopeKind::Module && sc.sym_scope(&crate::symtable::mangle(&sc.private, name)) == Sc::GlobalExplicit {
            return name.to_owned();
        }
        match sc.kind {
            ScopeKind::Module => name.to_owned(),
            ScopeKind::Class => format!("{qual}.{name}"),
            ScopeKind::Function => format!("{qual}.<locals>.{name}"),
        }
    }

    /// Writes a function or lambda into `dst`. `defaults` are the registers the defaults were
    /// evaluated into, when that was done earlier (for PEP 695 scopes, outside them).
    #[allow(clippy::too_many_arguments)]
    pub fn make_function(
        &mut self,
        dst: Reg,
        key: usize,
        name: &str,
        args: &'a Arguments,
        returns: Option<&'a Expr>,
        body: Body<'a>,
        line: u32,
        defaults: Option<(Option<Reg>, Option<Reg>)>,
    ) -> R<()> {
        let (pos, kw) = match defaults {
            Some(d) => d,
            None => self.defaults_values(args)?,
        };
        let id = self.unit_function(key, name, Some(args), body, pos.is_some(), kw.is_some(), line)?;
        let free = free_names(&self.src.scopes.scopes[self.scope_of(key)?]);
        if self.cx.interp {
            self.closure(dst, id, &free, Vec::new())?;
            if pos.is_some() || kw.is_some() {
                let none = self.b.reg();
                self.b.constant(none, Const::Nil);
                let set = self.helper("__set_defaults", vec![dst, pos.unwrap_or(none), kw.unwrap_or(none)]);
                self.b.copy(dst, set);
            }
        } else {
            let extra: Vec<Reg> = pos.into_iter().chain(kw).collect();
            self.closure(dst, id, &free, extra)?;
        }
        if self.cx.flags.qualnames {
            let qualname = self.qualname_of(name);
            let q = self.b.reg();
            self.b.constant(q, Const::text(&qualname));
            self.set_attribute(dst, "__qualname__", q);
        }
        if let Body::Stmts(stmts) = body {
            if self.cx.flags.docs {
                if let Some(doc) = docstring(stmts) {
                    let d = self.b.reg();
                    self.b.constant(d, Const::text(&doc));
                    self.set_attribute(dst, "__doc__", d);
                }
            }
        }
        if crate::symtable::has_fn_annotations(args, returns) {
            let entries: Vec<_> = Self::annotate_entries(args, returns).into_iter().map(|(n, e)| (n, e, None)).collect();
            let ann = self.annotate(symtable::fn_annotate_key(args), &entries, line)?;
            self.set_attribute(dst, "__annotate__", ann);
        }
        Ok(())
    }

    /// The function of the scope of `key`, written and added to the program. Library code that
    /// fails to write becomes a function that raises.
    pub fn unit_function(
        &mut self,
        key: usize,
        name: &str,
        args: Option<&'a Arguments>,
        body: Body<'a>,
        pos_defaults: bool,
        kw_defaults: bool,
        line: u32,
    ) -> R<usize> {
        let sid = self.scope_of(key)?;
        let params: Vec<Rc<str>> = match args {
            Some(a) if self.cx.interp => super::function::signature_order(a),
            Some(a) => super::function::positional_names(a),
            None => self.src.scopes.scopes[sid].params.clone(),
        };
        let qual = self.qualname_of(name);
        let left_out = self.cx.stubs.contains(&key);
        let stub = if left_out { Some(format!("{name} was left out of the program because no reachable code names it")) } else { None };
        let unit = UnitSpec { sid, name, params: &params, args, body, pos_defaults, kw_defaults, line, qual: &qual };
        let function = match self.build_unit(&unit, stub.as_deref()) {
            Ok(f) => f,
            Err(why) if self.library && !left_out => {
                let msg = format!("{name} cannot be compiled: {}", why.msg);
                self.build_unit(&unit, Some(&msg))?
            }
            Err(why) => return Err(why),
        };
        Ok(self.cx.add(function))
    }

    fn build_unit(&mut self, unit: &UnitSpec<'_, 'a>, stub: Option<&str>) -> R<lumen_vm::ir::Function> {
        let src = self.src;
        let module = self.module.clone();
        let library = self.library;
        let outer = (self.scope, self.qual.clone());
        let mut fx = Fx::new(&mut *self.cx, src, unit.sid, unit.name, unit.params.len(), module, library);
        fx.qual = unit.qual.to_owned();
        fx.outer = Some(outer);
        fx.first_line = unit.line;
        fx.at(Pos { line: 0, col: 0 });
        fx.prologue(unit.params, unit.args, unit.pos_defaults, unit.kw_defaults)?;
        if let Body::Stmts(stmts) = unit.body {
            fx.doc = docstring(stmts);
        }
        match stub {
            Some(why) => fx.stub(why),
            None => fx.body(unit.body)?,
        }
        fx.finish()
    }

    /// The annotations of a signature in order: the parameters, then the return.
    fn annotate_entries(args: &'a Arguments, returns: Option<&'a Expr>) -> Vec<(Rc<str>, &'a Expr)> {
        let params = args
            .posonlyargs
            .iter()
            .chain(args.args.iter())
            .chain(args.vararg.iter())
            .chain(args.kwonlyargs.iter())
            .chain(args.kwarg.iter());
        let mut out: Vec<(Rc<str>, &'a Expr)> = params.filter_map(|a| a.annotation.as_ref().map(|e| (a.arg.clone(), e))).collect();
        if let Some(r) = returns {
            out.push(("return".into(), r));
        }
        out
    }

    /// The closure of an expression-bodied scope (a type parameter bound, a type alias value).
    pub fn annotation(&mut self, key: usize, name: &str, body: &'a Expr, line: u32) -> R<Reg> {
        let id = self.unit_function(key, name, None, Body::Expr(body), false, false, line)?;
        let dst = self.b.reg();
        let free = free_names(&self.src.scopes.scopes[self.scope_of(key)?]);
        self.closure(dst, id, &free, Vec::new())?;
        Ok(dst)
    }

    /// Writes the type parameters of `tps` into this scope and returns the tuple of them.
    pub fn enter_type_params(&mut self, tps: &'a [TypeParam]) -> R<Reg> {
        let mut values = Vec::with_capacity(tps.len());
        for tp in tps {
            self.at(tp.pos);
            let name = self.b.reg();
            self.b.constant(name, Const::text(tp.name()));
            let value = match &tp.kind {
                TypeParamKind::TypeVar { name: n, bound: Some(b) } => {
                    let key = tp as *const TypeParam as usize;
                    let bound = self.annotation(key, n, b, tp.pos.line)?;
                    let which = if matches!(b.kind, ExprKind::Tuple { .. }) { "_typevar_constraints" } else { "_typevar_bound" };
                    self.helper(which, vec![name, bound])
                }
                TypeParamKind::TypeVar { bound: None, .. } => self.helper("_typevar", vec![name]),
                TypeParamKind::ParamSpec { .. } => self.helper("_paramspec", vec![name]),
                TypeParamKind::TypeVarTuple { .. } => self.helper("_typevartuple", vec![name]),
            };
            let key = self.key(tp.name());
            self.name_store(&key, value)?;
            values.push(value);
        }
        let tuple = self.b.reg();
        self.b.emit(Op::New { dst: tuple, kind: abi::TUPLE, items: values });
        Ok(tuple)
    }

}

/// What a unit is written from: its scope, its signature and body, and the function's own name.
struct UnitSpec<'x, 'a> {
    sid: usize,
    name: &'x str,
    params: &'x [Rc<str>],
    args: Option<&'a Arguments>,
    body: Body<'a>,
    pos_defaults: bool,
    kw_defaults: bool,
    line: u32,
    qual: &'x str,
}
