//! Expressions.

use lumen_vm::aot_abi::dynamic::{Intrinsic as I, LIST, MISSING, OBJECT};
use lumen_vm::ir::{run, Args, Arith, Compare, Const, Kinds, Op, Operand, Part, Reg, Results};

use super::function::{literal, Compiler, Kind, Member, Place, Res, Variable};
use super::scope::{self, assigns, id, Opens, Text, CLASS, HOME, NEW_TARGET, PROTOTYPE, THIS};
use crate::ast::*;
use crate::eval::is_anonymous_fn;
use crate::interpreter::collect_hoist_ops;

/// How many registers an array literal or an argument list fills at a time.
pub(super) const RUN: usize = 64;

/// How many constants a literal of nothing else holds to be made at once.
const DATA: usize = 32;

/// What an assignment writes, with everything it is found by already evaluated.
pub(super) enum Target {
    /// Evaluating the left side has already thrown.
    Unreachable,
    Variable {
        name: String,
        var: Option<Variable>,
        /// The object of a `with` statement that holds it, or nil.
        on: Option<Reg>,
        /// Whether there was a global of that name, when strict code asked before it assigns one.
        exists: Option<Reg>,
    },
    Field { on: Reg, name: Const },
    Element { on: Reg, key: Reg },
    Private { on: Reg, name: String },
    /// `super.name`, or `super[key]`, whose parent object is known before what is written to it.
    Written { this: Reg, parent: Reg, name: Result<Const, Reg> },
    Parent { this: Reg, home: Reg, name: Result<Const, Reg> },
}

pub(super) fn arith(op: &str) -> Option<Arith> {
    Some(match op {
        "+" => Arith::Add, "-" => Arith::Sub, "*" => Arith::Mul, "/" => Arith::Div, "%" => Arith::Mod, "**" => Arith::Pow,
        "&" => Arith::And, "|" => Arith::Or, "^" => Arith::Xor, "<<" => Arith::Shl, ">>" => Arith::Shr, ">>>" => Arith::UShr,
        _ => return None,
    })
}

/// The comparison of an operator, and whether its result is inverted.
fn comparison(op: &str) -> Option<(Compare, bool)> {
    Some(match op {
        "==" => (Compare::Eq, false), "!=" => (Compare::Ne, false), "===" => (Compare::Strict, false), "!==" => (Compare::Strict, true),
        "<" => (Compare::Lt, false), "<=" => (Compare::Le, false), ">" => (Compare::Gt, false), ">=" => (Compare::Ge, false),
        _ => return None,
    })
}

pub(super) fn bare(e: &Expr) -> &Expr { if let Expr::Paren(e) = e { bare(e) } else { e } }

/// `typeof x` compared with a text: `x`, the kinds of the values that `typeof` gives that text for,
/// and whether the comparison is true for the others.
fn type_test<'a>(op: &str, left: &'a Expr, right: &'a Expr) -> Option<(&'a Expr, Kinds, bool)> {
    let (compare, negate) = comparison(op)?;
    if !matches!(compare, Compare::Eq | Compare::Ne | Compare::Strict) { return None; }
    [(left, right), (right, left)].into_iter().find_map(|(of, text)| match (bare(of), bare(text)) {
        (Expr::Unary { op: "typeof", arg }, Expr::Str(name)) => Some((&**arg, super::library::kinds_named(name), negate != (compare == Compare::Ne))),
        _ => None,
    })
}

/// The parts of a template, which are all converted to text.
fn template<'a>(e: &'a Expr, parts: &mut Vec<&'a Expr>) -> bool {
    match e {
        Expr::Binary { op: "+", left, right } => template(left, parts) && template(right, parts),
        Expr::Str(_) => { parts.push(e); true }
        Expr::ToStr(e) => { parts.push(e); true }
        _ => false,
    }
}

/// Whether the value of the expression is no object, so that using it as a key twice shows nothing.
fn primitive(e: &Expr) -> bool {
    match e {
        Expr::Num(_) | Expr::Str(_) | Expr::Bool(_) | Expr::Null | Expr::Undefined | Expr::BigInt(_) | Expr::ToStr(_)
        | Expr::Unary { .. } | Expr::Update { .. } | Expr::Binary { .. } => true,
        Expr::Paren(e) => primitive(e),
        Expr::Assign { op, value, .. } => op.strip_suffix('=').is_some_and(|o| arith(o).is_some()) || *op == "=" && primitive(value),
        Expr::Logical { left, right, .. } => primitive(left) && primitive(right),
        Expr::Cond { cons, alt, .. } => primitive(cons) && primitive(alt),
        Expr::Seq(list) => list.last().is_some_and(primitive),
        _ => false,
    }
}

/// Whether the last operation of the expression is the only one that writes its result.
fn writes_once(e: &Expr) -> bool {
    match e {
        Expr::Paren(e) => writes_once(e),
        Expr::Num(_) | Expr::Str(_) | Expr::Bool(_) | Expr::Null | Expr::Undefined | Expr::BigInt(_) | Expr::Func(_) | Expr::New { .. } => true,
        Expr::Binary { op, .. } => arith(op).is_some(),
        Expr::Call { callee, optional: false, args, .. } => {
            !matches!(bare(callee), Expr::Super | Expr::OptionalChain(_)) && !matches!(bare(callee), Expr::Ident(n) if matches!(n.as_ref(), "eval" | "Function"))
                && !args.iter().any(|a| matches!(a, ArrayElem::Spread(_)))
        }
        Expr::Member { obj, optional: false, prop } => !prop.starts_with('#') && !matches!(**obj, Expr::Super),
        Expr::Index { obj, optional: false, .. } => !matches!(**obj, Expr::Super),
        _ => false,
    }
}

impl Compiler<'_> {
    pub fn constant(&mut self, dst: Reg, value: impl Into<Const>) { self.emit(Op::Const { dst, value: value.into() }); }

    /// The register of a variable that the expression names, when reading it needs nothing else.
    pub fn register_of<'e>(&mut self, e: &'e Expr) -> Res<Option<(&'e str, Reg)>> {
        let name = match bare(e) { Expr::Ident(n) => n.as_ref(), Expr::This => THIS, _ => return Ok(None) };
        let (withs, var) = self.resolve(name)?;
        Ok(match var {
            Some(Variable { place: Place::Reg(r), checked, .. }) if withs.is_empty() => {
                if checked { self.check_set(r, name); }
                Some((name, r))
            }
            _ => None,
        })
    }

    /// The value of `e` in some register, which keeps it while `later` is evaluated.
    pub fn operand(&mut self, e: &Expr, later: &[&Expr]) -> Res<Reg> {
        if let Some((name, r)) = self.register_of(e)? {
            if !later.iter().any(|l| assigns(l, name)) { return Ok(r); }
        }
        let dst = self.reg();
        self.expr(e, dst)?;
        Ok(dst)
    }

    /// Evaluate `e`, which names an anonymous function after what it is assigned to.
    pub fn named(&mut self, e: &Expr, name: Option<&str>, dst: Reg) -> Res {
        match (e, name) {
            (Expr::Func(f), Some(_)) if is_anonymous_fn(e) => self.function(f, Member { name, ..Member::default() }, dst).map(|_| ()),
            (Expr::Class(c), Some(_)) if is_anonymous_fn(e) => self.class(c, name, dst),
            _ => self.expr(e, dst),
        }
    }

    /// Evaluate `e` for what it does.
    pub fn effect(&mut self, e: &Expr) -> Res {
        self.temporary(|c| match e {
            Expr::Paren(e) => c.effect(e),
            Expr::Assign { op, target, value } => c.assignment(op, target, value, None),
            Expr::Update { op, arg, .. } => c.update(op, true, arg, None),
            Expr::Call { callee, args, optional, pos } => c.call(callee, args, *optional, *pos, None),
            Expr::Unary { op: "void", arg } => c.effect(arg),
            Expr::Seq(list) => list.iter().try_for_each(|e| c.effect(e)),
            Expr::Cond { test, cons, alt } => {
                let (other, end) = (c.b().label(), c.b().label());
                c.jump_if(test, false, other)?;
                c.effect(cons)?;
                c.b().jump(end);
                c.b().bind(other);
                c.effect(alt)?;
                c.b().bind(end);
                Ok(())
            }
            Expr::Logical { op: op @ ("&&" | "||"), left, right } => {
                let end = c.b().label();
                c.jump_if(left, *op == "||", end)?;
                c.effect(right)?;
                c.b().bind(end);
                Ok(())
            }
            Expr::Str(_) | Expr::Num(_) | Expr::Bool(_) | Expr::Undefined | Expr::Null | Expr::Data(_) => Ok(()),
            e => {
                let dst = c.reg();
                c.expr(e, dst)
            }
        })
    }

    /// Evaluate `e` into `dst`, which `e` must not read.
    pub fn expr(&mut self, e: &Expr, dst: Reg) -> Res { self.temporary(|c| c.value(e, dst)) }

    fn value(&mut self, e: &Expr, dst: Reg) -> Res {
        if let Some(value) = literal(e) {
            self.constant(dst, value);
            return Ok(());
        }
        match e {
            Expr::Paren(e) => self.expr(e, dst)?,
            Expr::Num(_) | Expr::Str(_) | Expr::Bool(_) | Expr::Null | Expr::Undefined => {}
            Expr::BigInt(n) => {
                let (negative, words) = n.words();
                self.constant(dst, Const::Big { negative, magnitude: words.iter().flat_map(|w| w.to_le_bytes()).collect() });
            }
            Expr::ToStr(e) => {
                let src = self.operand(e, &[])?;
                self.emit(Op::Format { dst, src, quoted: false, spec: None });
            }
            Expr::Ident(name) => {
                let target = self.variable(name)?;
                self.get(&target, dst, false)?;
            }
            Expr::This => {
                let var = self.internal(THIS)?;
                self.load(&var, dst)?;
            }
            Expr::NewTarget => {
                let var = self.internal(NEW_TARGET)?;
                self.load(&var, dst)?;
            }
            Expr::Super => return Err("`super` on its own".into()),
            Expr::Regex { body, flags } => {
                let value = Const::Regex { source: body.as_bytes().into(), flags: flags.as_bytes().into() }.into();
                self.emit(Op::Literal { dst, value, maps: OBJECT });
            }
            Expr::Array(_) | Expr::Object(_) if constants(e).is_some_and(|n| n >= DATA) => {
                let value = data(e).ok_or("a literal that is not constant")?;
                self.emit(Op::Literal { dst, value: value.into(), maps: OBJECT });
            }
            Expr::Data(text) => {
                let value = Const::Spelled(text.clone()).into();
                self.emit(Op::Literal { dst, value, maps: OBJECT });
            }
            Expr::Array(items) => {
                let list = self.reg();
                self.list(items, list)?;
                self.b().copy(dst, list);
            }
            Expr::Object(props) => self.object(props, dst)?,
            Expr::Func(f) => { self.function(f, Member::default(), dst)?; }
            Expr::Class(c) => self.class(c, None, dst)?,
            Expr::Yield { delegate, arg } => {
                // Delegation replaces the value by its iterator.
                let src = self.reg();
                match arg { Some(e) => self.expr(e, src)?, None => self.constant(src, Const::Nil) }
                if !*delegate && self.f().asynchronous { self.emit(Op::Await { dst: src, src }); }
                self.emit(if *delegate {
                    Op::Delegate { dst, src }
                } else {
                    Op::Yield { values: Args::one(src), results: Results::one(dst) }
                });
            }
            Expr::Await(e) => {
                let src = self.operand(e, &[])?;
                self.emit(Op::Await { dst, src });
            }
            Expr::Unary { op, arg } => self.unary(op, arg, dst)?,
            Expr::Update { op, prefix, arg } => self.update(op, *prefix, arg, Some(dst))?,
            Expr::Binary { op, left, right } => self.binary(op, left, right, dst)?,
            Expr::Logical { op, left, right } => {
                let end = self.b().label();
                self.expr(left, dst)?;
                match *op {
                    "&&" => self.b().branch(dst, false, end),
                    "||" => self.b().branch(dst, true, end),
                    _ => self.emit(Op::BranchNil { test: dst, when: false, empty: true, to: end }),
                }
                self.expr(right, dst)?;
                self.b().bind(end);
            }
            Expr::Cond { test, cons, alt } => {
                let (other, end) = (self.b().label(), self.b().label());
                self.jump_if(test, false, other)?;
                self.expr(cons, dst)?;
                self.b().jump(end);
                self.b().bind(other);
                self.expr(alt, dst)?;
                self.b().bind(end);
            }
            Expr::Assign { op, target, value } => self.assignment(op, target, value, Some(dst))?,
            Expr::Call { callee, args, optional, pos } => self.call(callee, args, *optional, *pos, Some(dst))?,
            Expr::New { callee, args, pos } => self.construct(callee, args, *pos, dst)?,
            Expr::Member { .. } | Expr::Index { .. } => {
                let target = self.target(e, &[])?;
                self.get(&target, dst, false)?;
            }
            Expr::Seq(list) => {
                let Some((last, first)) = list.split_last() else { return Ok(()) };
                first.iter().try_for_each(|e| self.effect(e))?;
                self.expr(last, dst)?;
            }
            Expr::OptionalChain(inner) => {
                let (none, end) = (self.b().label(), self.b().label());
                self.f().chains.push(none);
                self.expr(inner, dst)?;
                self.f().chains.pop();
                self.b().jump(end);
                self.b().bind(none);
                self.constant(dst, Const::Nil);
                self.b().bind(end);
            }
            Expr::PrivateIn { name, obj } => {
                let on = self.operand(obj, &[])?;
                let key = self.private_key(name)?;
                let (has, end) = (self.reg(), self.b().label());
                self.emit(Op::library(has, I::HasOwn, [on, key]));
                self.b().branch(has, true, end);
                self.check_object(on)?;
                self.b().bind(end);
                self.b().copy(dst, has);
            }
            Expr::TaggedTemplate { tag, quasis, subs, .. } => self.tagged(tag, quasis, subs, dst)?,
            Expr::ImportCall { spec, options, phase } if self.program.modules[self.module].declared => {
                let (callee, receiver) = (self.reg(), self.reg());
                let args = self.b().regs(3);
                self.expr(spec, args)?;
                match options { Some(e) => self.expr(e, args + 1)?, None => self.constant(args + 1, Const::Nil) }
                self.constant(args + 2, Const::Num(f64::from(*phase as u8)));
                self.constant(receiver, Const::Nil);
                self.emit(Op::GetGlobal { dst: callee, name: super::IMPORT.into(), optional: true });
                self.emit(Op::Call { callee, receiver: Some(receiver), args: vec![args, args + 1, args + 2].into(), results: Results::one(dst) });
            }
            Expr::ImportCall { spec, .. } => {
                let text = scope::constant_text(spec).ok_or("`import()` of a name that is computed at run time")?;
                let module = self.program.find(self.module, &text).ok_or_else(|| format!("cannot find the module {text}"))?;
                let value = self.reg();
                self.load(&Variable::fixed(Place::Namespace(module)), value)?;
                self.emit(Op::library(dst, I::PromiseResolve, [value]));
            }
            Expr::ImportMeta => {
                let (object, value) = (self.reg(), self.reg());
                let path = self.program.modules[self.module].path.clone();
                let (name, made) = (format!("%importmeta{}", self.module), self.b().label());
                self.emit(Op::GetGlobal { dst, name: name.as_str().into(), optional: true });
                self.b().branch_nil(dst, false, made);
                self.emit(Op::New { dst: object, kind: OBJECT, items: vec![] });
                for (name, text) in [("url", format!("file:///{}", path.trim_start_matches('/'))), ("filename", path.clone())] {
                    self.constant(value, text);
                    self.b().set_field(object, name, value);
                }
                self.b().set_global(name.as_str(), object);
                self.b().copy(dst, object);
                self.b().bind(made);
            }
        }
        Ok(())
    }

    // Operators.

    fn unary(&mut self, op: &str, arg: &Expr, dst: Reg) -> Res {
        match op {
            "typeof" => {
                let src = self.typed(arg)?;
                let (end, name) = (self.b().label(), self.reg());
                self.emit(Op::library(name, I::TypeName, [src]));
                self.emit(Op::BranchNil { test: src, when: false, empty: true, to: end });
                self.constant(name, "object");
                self.emit(Op::BranchNil { test: src, when: false, empty: false, to: end });
                self.constant(name, "undefined");
                self.b().bind(end);
                self.b().copy(dst, name);
            }
            "void" => {
                self.effect(arg)?;
                self.constant(dst, Const::Nil);
            }
            "delete" => self.delete(arg, dst)?,
            _ => {
                let src = self.operand(arg, &[])?;
                self.emit(match op {
                    "!" => Op::Truth { dst, src, negate: true },
                    "-" => Op::Negate { dst, src },
                    "~" => Op::Invert { dst, src },
                    // Subtracting zero leaves every number as it is, and converts the rest.
                    "+" => Op::Binary { dst, op: Arith::Sub, lhs: src, rhs: Const::Num(0.0).into(), in_place: false },
                    other => return Err(format!("unknown operator {other}")),
                });
            }
        }
        Ok(())
    }

    /// The operand of `typeof`, which may name what does not exist.
    fn typed(&mut self, arg: &Expr) -> Res<Reg> {
        if let Some((_, r)) = self.register_of(arg)? { return Ok(r); }
        let src = self.reg();
        match bare(arg) {
            Expr::Ident(name) => {
                let target = self.variable(name)?;
                self.get(&target, src, true)?;
            }
            arg => self.expr(arg, src)?,
        }
        Ok(src)
    }

    fn delete(&mut self, arg: &Expr, dst: Reg) -> Res {
        let result = self.reg();
        self.constant(result, Const::Bool(true));
        match bare(arg) {
            Expr::OptionalChain(inner) => {
                let end = self.b().label();
                self.f().chains.push(end);
                self.delete(inner, result)?;
                self.f().chains.pop();
                self.b().bind(end);
            }
            e @ (Expr::Member { .. } | Expr::Index { .. }) => {
                let key = self.reg();
                let (on, key) = match self.target(e, &[])? {
                    Target::Field { on, name } => { self.constant(key, name); (on, key) }
                    Target::Element { on, key } => (on, key),
                    _ => { self.emit(Op::Fail { code: MISSING }); return Ok(()); }
                };
                self.emit(Op::Delete { on, key, existed: result });
            }
            Expr::Ident(name) => {
                let Target::Variable { on, var, .. } = self.variable(name)? else { return Ok(()) };
                let global = var.is_none() && !matches!(name.as_ref(), "undefined" | "NaN" | "Infinity");
                let (holder, held, end) = (self.reg(), self.b().label(), self.b().label());
                if let Some(on) = on {
                    self.b().copy(holder, on);
                    self.b().branch_nil(on, false, held);
                }
                self.constant(result, Const::Bool(global));
                if global {
                    self.emit(Op::library(holder, I::Globals, []));
                } else {
                    self.b().jump(end);
                }
                if on.is_some() || global {
                    self.b().bind(held);
                    let key = self.reg();
                    self.constant(key, name.as_ref());
                    self.emit(Op::Delete { on: holder, key, existed: result });
                }
                self.b().bind(end);
            }
            e => self.effect(e)?,
        }
        self.b().copy(dst, result);
        Ok(())
    }

    fn binary(&mut self, op: &str, left: &Expr, right: &Expr, dst: Reg) -> Res {
        if let Some((arg, kinds, negate)) = type_test(op, left, right) {
            let src = self.typed(arg)?;
            self.emit(Op::IsKind { dst, src, kinds, negate });
            return Ok(());
        }
        if op == "+" {
            let mut parts = Vec::new();
            if template(left, &mut parts) && template(right, &mut parts) { return self.concat(&parts, dst); }
        }
        let lhs = self.operand(left, &[right])?;
        if let Some(op) = arith(op) {
            let rhs = self.amount(right)?;
            self.emit(Op::Binary { dst, op, lhs, rhs, in_place: false });
            return Ok(());
        }
        let rhs = self.operand(right, &[])?;
        match op {
            "in" => self.emit(Op::library(dst, I::HasAttribute, [rhs, lhs])),
            "instanceof" => self.emit(Op::InstanceOf { dst, src: lhs, class: rhs }),
            _ => {
                let (op, negate) = comparison(op).ok_or_else(|| format!("unknown operator {op}"))?;
                self.emit(Op::Compare { dst, op, lhs, rhs });
                if negate { self.emit(Op::Truth { dst, src: dst, negate: true }); }
            }
        }
        Ok(())
    }

    /// The right operand of arithmetic.
    fn amount(&mut self, e: &Expr) -> Res<Operand> {
        match literal(e) {
            Some(n @ Const::Num(_)) => Ok(Operand::Const(n)),
            _ => Ok(Operand::Reg(self.operand(e, &[])?)),
        }
    }

    fn concat(&mut self, parts: &[&Expr], dst: Reg) -> Res {
        let mut regs = Vec::new();
        for (i, part) in parts.iter().enumerate() {
            if matches!(part, Expr::Str(s) if s.is_empty()) { continue; }
            let r = self.operand(part, &parts[i + 1..])?;
            // A part is converted before the next one runs.
            regs.push(if matches!(part, Expr::Str(_)) { r } else {
                let text = self.reg();
                self.emit(Op::Format { dst: text, src: r, quoted: false, spec: None });
                text
            });
        }
        match regs[..] {
            [] => self.constant(dst, ""),
            [one] => self.b().copy(dst, one),
            _ => self.emit(Op::Concat { dst, parts: regs }),
        }
        Ok(())
    }

    /// Continue at `to` when the truth of `e` is `when`.
    pub fn jump_if(&mut self, e: &Expr, when: bool, to: usize) -> Res { self.temporary(|c| c.test(e, when, to)) }

    fn test(&mut self, e: &Expr, when: bool, to: usize) -> Res {
        match e {
            Expr::Paren(e) => return self.test(e, when, to),
            Expr::Bool(b) => { if *b == when { self.b().jump(to); } return Ok(()); }
            Expr::Unary { op: "!", arg } => return self.test(arg, !when, to),
            Expr::Logical { op: op @ ("&&" | "||"), left, right } => {
                // The left side decides alone when it has the value that ends the operator.
                if (*op == "||") == when {
                    self.jump_if(left, when, to)?;
                    return self.jump_if(right, when, to);
                }
                let end = self.b().label();
                self.jump_if(left, !when, end)?;
                self.jump_if(right, when, to)?;
                self.b().bind(end);
                return Ok(());
            }
            Expr::Binary { op, left, right } => if let Some((arg, kinds, negate)) = type_test(op, left, right) {
                let (src, is) = (self.typed(arg)?, self.reg());
                self.emit(Op::IsKind { dst: is, src, kinds, negate: false });
                self.b().branch(is, when != negate, to);
                return Ok(());
            } else if let Some((compare, negate)) = comparison(op) {
                let when = when != negate;
                let equal = matches!(compare, Compare::Eq | Compare::Ne | Compare::Strict);
                let (when_nil, loose) = (when != (compare == Compare::Ne), compare != Compare::Strict);
                for (value, other) in [(left, right), (right, left)] {
                    let nil = matches!(literal(other), Some(Const::Nil)) || loose && matches!(literal(other), Some(Const::Null));
                    // A loose comparison keeps its own test: an [[IsHTMLDDA]] object equals null and undefined.
                    if equal && nil && !loose {
                        let test = self.operand(value, &[])?;
                        self.emit(Op::BranchNil { test, when: when_nil, empty: false, to });
                        return Ok(());
                    }
                }
                let lhs = self.operand(left, &[right])?;
                let rhs = self.operand(right, &[])?;
                self.emit(Op::BranchCompare { op: compare, lhs, rhs, when, to });
                return Ok(());
            },
            _ => {}
        }
        let test = self.operand(e, &[])?;
        self.b().branch(test, when, to);
        Ok(())
    }

    /// The number that `src` converts to.
    fn number(&mut self, dst: Reg, src: Reg) {
        self.emit(Op::Binary { dst, op: Arith::Sub, lhs: src, rhs: Const::Num(0.0).into(), in_place: false });
    }

    /// `R(dst) = ToNumeric(R(src))`: numbers and BigInts stay what they are, anything else
    /// converts once.
    fn numeric(&mut self, dst: Reg, src: Reg) {
        self.emit(Op::Increment { dst, src, by: 0 });
    }

    /// The old value of `x++`: ToNumeric when the program can make BigInts, else ToNumber.
    fn old_value(&mut self, dst: Reg, src: Reg) {
        if self.program.big || self.facts.big { self.numeric(dst, src) } else { self.number(dst, src) }
    }

    /// `++` and `--`. The result is only needed with `dst`.
    fn update(&mut self, op: &str, prefix: bool, arg: &Expr, dst: Option<Reg>) -> Res {
        let by = if op == "--" { -1 } else { 1 };
        let arg = bare(arg);
        // `Increment` converts what is no number itself: only the old value that `x++` gives needs it.
        let old_used = dst.is_some() && !prefix;
        if let Expr::Ident(name) = arg {
            let (withs, var) = self.resolve(name)?;
            if let Some(Variable { place: Place::Reg(r), kind: Kind::Variable, checked: false, .. }) = var {
                if withs.is_empty() {
                    let old = if old_used { self.reg() } else { r };
                    if old_used { self.old_value(old, r); }
                    self.emit(Op::Increment { dst: r, src: old, by });
                    if let Some(dst) = dst { self.b().copy(dst, if prefix { r } else { old }); }
                    return Ok(());
                }
            }
        }
        let target = self.written(arg, &[])?;
        let target = self.settle_key(target, arg)?;
        let (old, new) = (self.reg(), self.reg());
        self.get(&target, old, false)?;
        if old_used { self.old_value(old, old); }
        self.emit(Op::Increment { dst: new, src: old, by });
        self.put(&target, new)?;
        if let Some(dst) = dst { self.b().copy(dst, if prefix { new } else { old }); }
        Ok(())
    }

    // Assignment.

    /// The variable a name means.
    pub fn variable(&mut self, name: &str) -> Res<Target> {
        let (withs, var) = self.resolve(name)?;
        let mut on = None;
        if !withs.is_empty() {
            // The object that has the name is known before the rest of the expression runs.
            let (holder, end) = (self.reg(), self.b().label());
            for with in &withs {
                self.load(with, holder)?;
                self.temporary(|c| {
                    let (key, has, next) = (c.reg(), c.reg(), c.b().label());
                    c.constant(key, name);
                    c.emit(Op::library(has, I::HasAttribute, [holder, key]));
                    c.b().branch(has, false, next);
                    // The object can keep the name from being found in it.
                    let (hidden, kind, other) = (c.reg(), c.reg(), c.reg());
                    c.constant(hidden, super::symbol("unscopables"));
                    c.emit(Op::GetIndex { dst: hidden, on: holder, key: hidden });
                    c.emit(Op::BranchNil { test: hidden, when: true, empty: true, to: end });
                    let looks = c.b().label();
                    c.emit(Op::library(kind, I::TypeName, [hidden]));
                    for name in ["object", "function"] {
                        c.constant(other, name);
                        c.emit(Op::BranchCompare { op: Compare::Strict, lhs: kind, rhs: other, when: true, to: looks });
                    }
                    c.b().jump(end);
                    c.b().bind(looks);
                    c.b().get_field(has, hidden, name);
                    c.b().branch(has, false, end);
                    c.b().bind(next);
                    Ok(())
                })?;
            }
            self.constant(holder, Const::Nil);
            self.b().bind(end);
            on = Some(holder);
        }
        Ok(Target::Variable { name: name.into(), var, on, exists: None })
    }

    /// The variable an assignment is about to compute a value for. Strict code cannot assign a global
    /// that is not there by then, even when computing the value makes it.
    pub fn assigned(&mut self, name: &str) -> Res<Target> {
        let mut target = self.variable(name)?;
        let strict = self.f().strict;
        if let Target::Variable { var: None, exists, .. } = &mut target {
            if strict {
                let has = self.reg();
                self.constant(has, name);
                self.emit(Op::library(has, I::HasGlobal, [has]));
                *exists = Some(has);
            }
        }
        Ok(target)
    }

    /// [`Self::target`] of an assignment.
    pub fn written(&mut self, e: &Expr, later: &[&Expr]) -> Res<Target> {
        // Annex B permits call expressions as assignment targets in sloppy
        // code. Evaluate the call exactly once, then fail before reading the
        // result, converting it, or evaluating the right side.
        if matches!(bare(e), Expr::Call { .. }) {
            self.effect(e)?;
            self.emit(Op::Fail { code: MISSING });
            return Ok(Target::Unreachable);
        }
        Ok(match self.target(e, later)? {
            Target::Parent { this, home, name } => {
                let parent = self.reg();
                self.emit(Op::GetPrototype { dst: parent, src: home });
                Target::Written { this, parent, name }
            }
            target => target,
        })
    }

    /// The key of the element `e`, which is read and then written, is converted once: before the read,
    /// unless that fails for want of an object.
    fn settle_key(&mut self, mut target: Target, e: &Expr) -> Res<Target> {
        let Expr::Index { index, .. } = bare(e) else { return Ok(target) };
        if primitive(index) { return Ok(target); }
        if let Target::Element { on, key } | Target::Written { parent: on, name: Err(key), .. } = &mut target {
            let (skip, settled) = (self.b().label(), self.reg());
            self.b().copy(settled, *key);
            self.emit(Op::BranchNil { test: *on, when: true, empty: true, to: skip });
            self.emit(Op::library(settled, I::ToKey, [settled]));
            self.b().bind(skip);
            *key = settled;
        }
        Ok(target)
    }

    /// The global error for a name that means nothing.
    fn unknown(&mut self, name: &str) -> Res { self.throw_new("ReferenceError", &format!("{name} is not defined")) }

    /// Evaluate what `e` is found by, which `later` must not change.
    pub fn target(&mut self, e: &Expr, later: &[&Expr]) -> Res<Target> {
        Ok(match bare(e) {
            Expr::Ident(name) => self.variable(name)?,
            Expr::Member { obj, prop, .. } if matches!(**obj, Expr::Super) => {
                let (this, home) = self.parent()?;
                Target::Parent { this, home, name: Ok(prop.as_ref().into()) }
            }
            Expr::Index { obj, index, .. } if matches!(**obj, Expr::Super) => {
                let (this, home) = self.parent()?;
                let key = self.reg();
                self.expr(index, key)?;
                Target::Parent { this, home, name: Err(key) }
            }
            Expr::Member { obj, prop, optional } => {
                let on = self.object_of(obj, *optional, later)?;
                if prop.starts_with('#') { return Ok(Target::Private { on, name: prop.to_string() }); }
                Target::Field { on, name: prop.as_ref().into() }
            }
            Expr::Index { obj, index, optional } => {
                let mut after = vec![&**index];
                after.extend(later);
                let on = self.object_of(obj, *optional, &after)?;
                match literal(index) {
                    // Text that spells a number can mean an element.
                    Some(Const::Text(name)) if name.first().is_some_and(|c| !c.is_ascii_digit()) => Target::Field { on, name: Const::Text(name) },
                    _ => Target::Element { on, key: self.operand(index, later)? },
                }
            }
            _ => return Err("an assignment to something that is not a variable or property".into()),
        })
    }

    /// The value a property is taken from, which ends an optional chain when it is missing.
    fn object_of(&mut self, obj: &Expr, optional: bool, later: &[&Expr]) -> Res<Reg> {
        let on = self.operand(obj, later)?;
        if optional { self.link(on)?; }
        Ok(on)
    }
    pub(super) fn link(&mut self, value: Reg) -> Res {
        let to = *self.f().chains.last().ok_or("an optional link outside a chain")?;
        self.emit(Op::BranchNil { test: value, when: true, empty: true, to });
        Ok(())
    }

    /// The receiver and the object whose parent `super` means.
    fn parent(&mut self) -> Res<(Reg, Reg)> {
        let (this, home) = (self.reg(), self.reg());
        let var = self.internal(THIS)?;
        self.load(&var, this)?;
        let name = self.frames.last().and_then(|f| f.home).unwrap_or(HOME);
        let var = self.internal(name)?;
        self.load(&var, home)?;
        Ok((this, home))
    }

    /// Read what `target` names. An unknown name is nil when it is only `inspected`.
    pub fn get(&mut self, target: &Target, dst: Reg, inspected: bool) -> Res {
        match target {
            Target::Variable { name, var, on, .. } => {
                let end = self.b().label();
                let dst_ = if on.is_some() { self.reg() } else { dst };
                if let Some(on) = *on {
                    let (other, gone) = (self.b().label(), self.b().label());
                    self.b().branch_nil(on, true, other);
                    self.still_has(on, name, gone)?;
                    self.b().get_field(dst_, on, name.as_str());
                    self.b().jump(end);
                    self.b().bind(gone);
                    if self.f().strict {
                        self.unknown(name)?;
                    } else {
                        self.constant(dst_, Const::Nil);
                        self.b().jump(end);
                    }
                    self.b().bind(other);
                }
                match (var, name.as_str()) {
                    (Some(var), _) => self.load(var, dst_)?,
                    (None, "undefined") => self.constant(dst_, Const::Nil),
                    (None, "NaN") => self.constant(dst_, Const::Num(f64::NAN)),
                    (None, "Infinity") => self.constant(dst_, Const::Num(f64::INFINITY)),
                    (None, name) => self.emit(Op::GetGlobal { dst: dst_, name: name.into(), optional: inspected }),
                }
                self.b().bind(end);
                self.b().copy(dst, dst_);
            }
            Target::Field { on, name } => self.emit(Op::GetField { dst, on: *on, name: name.clone(), called: false }),
            Target::Element { on, key } => self.emit(Op::GetIndex { dst, on: *on, key: *key }),
            Target::Unreachable => {}
            Target::Private { on, name } => self.get_private(*on, name, dst)?,
            Target::Parent { this, home, name: Ok(name) } => {
                self.emit(Op::GetParent { dst, receiver: *this, after: *home, name: name.clone() });
            }
            Target::Parent { this, home, name: Err(key) } => {
                let parent = self.reg();
                self.emit(Op::GetPrototype { dst: parent, src: *home });
                self.emit(Op::library(dst, I::GetFieldFor, [parent, *key, *this]));
            }
            Target::Written { this, parent, name } => {
                let key = self.key_register(match name {
                    Ok(Const::Text(name)) => Ok(String::from_utf8_lossy(name).into_owned()),
                    Ok(_) => return Err("a property without a name".into()),
                    Err(key) => Err(*key),
                });
                self.emit(Op::library(dst, I::GetFieldFor, [*parent, key, *this]));
            }
        }
        Ok(())
    }

    /// Continue at `gone` when the object of a `with` statement lost the name that was found in it.
    fn still_has(&mut self, on: Reg, name: &str, gone: usize) -> Res {
        self.temporary(|c| {
            let (key, has) = (c.reg(), c.reg());
            c.constant(key, name);
            c.emit(Op::library(has, I::HasAttribute, [on, key]));
            c.b().branch(has, false, gone);
            Ok(())
        })
    }

    pub fn put(&mut self, target: &Target, src: Reg) -> Res {
        match target {
            Target::Variable { name, var, on, exists } => {
                let end = self.b().label();
                if let Some(on) = *on {
                    let (other, gone) = (self.b().label(), self.b().label());
                    self.b().branch_nil(on, true, other);
                    let strict = self.f().strict;
                    self.still_has(on, name, gone)?;
                    if !strict { self.b().bind(gone); }
                    self.b().set_field(on, name.as_str(), src);
                    self.b().jump(end);
                    if strict {
                        self.b().bind(gone);
                        self.unknown(name)?;
                    }
                    self.b().bind(other);
                }
                match var {
                    Some(var) => self.assign(var, src)?,
                    None => {
                        if let Some(exists) = *exists {
                            let known = self.b().label();
                            self.b().branch(exists, true, known);
                            self.unknown(name)?;
                            self.b().bind(known);
                        }
                        self.b().set_global(name.as_str(), src);
                    }
                }
                self.b().bind(end);
            }
            Target::Field { on, name } => self.emit(Op::SetField { on: *on, name: name.clone(), src }),
            Target::Element { on, key } => self.emit(Op::SetIndex { on: *on, key: *key, src }),
            Target::Unreachable => {}
            Target::Private { on, name } => self.put_private(*on, name, src)?,
            Target::Parent { .. } => return Err("an assignment to a parent that nothing looked up".into()),
            Target::Written { this, parent, name } => {
                let (this, parent, strict) = (*this, *parent, self.f().strict);
                self.temporary(|c| {
                    let (key, flag, unused) = (c.reg(), c.reg(), c.reg());
                    match name {
                        Ok(name) => c.constant(key, name.clone()),
                        Err(k) => c.b().copy(key, *k),
                    }
                    c.constant(flag, Const::Bool(strict));
                    c.helper("%setParent", &[parent, this, key, src, flag], unused);
                    Ok(())
                })?;
            }
        }
        Ok(())
    }

    pub fn assignment(&mut self, op: &str, target: &Expr, value: &Expr, dst: Option<Reg>) -> Res {
        let target = bare(target);
        if matches!(target, Expr::Array(_) | Expr::Object(_)) {
            let pattern = crate::parser::destructuring_target(target).ok_or("an invalid destructuring target")?;
            if dst.is_none() && self.exchange(&pattern, value)? { return Ok(()); }
            let src = self.operand(value, &[])?;
            self.bind_pattern(&pattern, src, None)?;
            if let Some(dst) = dst { self.b().copy(dst, src); }
            return Ok(());
        }
        let name = match target { Expr::Ident(n) => Some(n.as_ref()), _ => None };
        // A variable in a register takes the result directly.
        let local = match name {
            Some(n) => match self.resolve(n)? {
                (w, Some(Variable { place: Place::Reg(r), kind: Kind::Variable, checked: false, .. })) if w.is_empty() => Some(r),
                _ => None,
            },
            None => None,
        };
        let logical = matches!(op, "&&=" | "||=" | "??=");
        if let (Some(r), false) = (local, logical) {
            match op.strip_suffix('=').filter(|o| !o.is_empty()) {
                None if writes_once(value) => self.named(value, name, r)?,
                None => {
                    let src = self.reg();
                    self.named(value, name, src)?;
                    self.b().copy(r, src);
                }
                Some(o) => {
                    let o = arith(o).ok_or_else(|| format!("unknown operator {op}"))?;
                    let lhs = if assigns(value, name.unwrap_or("")) { let old = self.reg(); self.b().copy(old, r); old } else { r };
                    let rhs = self.amount(value)?;
                    self.emit(Op::Binary { dst: r, op: o, lhs, rhs, in_place: false });
                }
            }
            if let Some(dst) = dst { self.b().copy(dst, r); }
            return Ok(());
        }
        let compound = op != "=";
        let at = match name {
            Some(n) if !compound => self.assigned(n)?,
            _ => self.written(target, &[value])?,
        };
        let at = if compound { self.settle_key(at, target)? } else { at };
        if logical {
            let (end, old) = (self.b().label(), self.reg());
            self.get(&at, old, false)?;
            match op {
                "&&=" => self.b().branch(old, false, end),
                "||=" => self.b().branch(old, true, end),
                _ => self.emit(Op::BranchNil { test: old, when: false, empty: true, to: end }),
            }
            self.named(value, name, old)?;
            self.put(&at, old)?;
            self.b().bind(end);
            if let Some(dst) = dst { self.b().copy(dst, old); }
            return Ok(());
        }
        let src = match op.strip_suffix('=').filter(|o| !o.is_empty()) {
            None if is_anonymous_fn(value) => {
                let src = self.reg();
                self.named(value, name, src)?;
                src
            }
            None => self.operand(value, &[])?,
            Some(o) => {
                let o = arith(o).ok_or_else(|| format!("unknown operator {op}"))?;
                let src = self.reg();
                self.get(&at, src, false)?;
                let rhs = self.amount(value)?;
                self.emit(Op::Binary { dst: src, op: o, lhs: src, rhs, in_place: false });
                src
            }
        };
        self.put(&at, src)?;
        if let Some(dst) = dst { self.b().copy(dst, src); }
        Ok(())
    }

    /// `[a, b] = [b, a]` needs no array.
    fn exchange(&mut self, pattern: &Pattern, value: &Expr) -> Res<bool> {
        let (Pattern::Array(to), Expr::Array(from)) = (pattern, bare(value)) else { return Ok(false) };
        let plain = to.len() == from.len()
            && to.iter().all(|t| matches!(t, ArrayPatElem::Elem { default: None, .. }))
            && from.iter().all(|f| matches!(f, ArrayElem::Item(_)));
        if !plain { return Ok(false); }
        let mut values = Vec::new();
        for f in from {
            if let ArrayElem::Item(e) = f {
                let r = self.reg();
                self.expr(e, r)?;
                values.push(r);
            }
        }
        for (t, r) in to.iter().zip(values) {
            if let ArrayPatElem::Elem { pattern, .. } = t { self.bind_pattern(pattern, r, None)?; }
        }
        Ok(true)
    }

    // Literals.

    /// A list of the items in a new register.
    pub fn list(&mut self, items: &[ArrayElem], dst: Reg) -> Res {
        let joins = items.iter().any(|i| matches!(i, ArrayElem::Spread(_))) && !items.iter().any(|i| matches!(i, ArrayElem::Hole));
        if joins && items.len() <= Part::MOST {
            return self.temporary(|c| {
                let parts = c.parts(items)?;
                c.emit(Op::NewList { dst, parts });
                Ok(())
            });
        }
        let mut made = false;
        let mut rest = items;
        while !rest.is_empty() || !made {
            if let Some((ArrayElem::Spread(e), after)) = rest.split_first() {
                if !made { self.emit(Op::New { dst, kind: LIST, items: vec![] }); }
                self.temporary(|c| {
                    let from = c.operand(e, &[])?;
                    c.emit(Op::Extend { to: dst, from });
                    Ok(())
                })?;
                (made, rest) = (true, after);
                continue;
            }
            let count = rest.iter().take(RUN).take_while(|i| !matches!(i, ArrayElem::Spread(_))).count();
            let (now, after) = rest.split_at(count);
            self.temporary(|c| {
                let regs = c.items(now)?;
                c.emit(if made { Op::Append { to: dst, items: regs.into() } } else { Op::New { dst, kind: LIST, items: regs } });
                Ok(())
            })?;
            (made, rest) = (true, after);
        }
        Ok(())
    }

    /// Arguments with spreads among them.
    pub(super) fn parts(&mut self, items: &[ArrayElem]) -> Res<Vec<Part>> {
        if items.len() > Part::MOST {
            let list = self.reg();
            self.list(items, list)?;
            return Ok(vec![Part::All(list)]);
        }
        let all: Vec<&Expr> = items.iter().filter_map(|a| match a { ArrayElem::Item(e) | ArrayElem::Spread(e) => Some(e), _ => None }).collect();
        items.iter().enumerate().map(|(n, item)| {
            let later = all.get(n + 1..).unwrap_or(&[]);
            Ok(match item {
                ArrayElem::Item(e) => Part::One(self.operand(e, later)?),
                ArrayElem::Spread(e) => {
                    let (src, dst) = (self.operand(e, &[])?, self.reg());
                    self.emit(Op::Expand { dst, src });
                    Part::All(dst)
                }
                ArrayElem::Hole => return Err("an argument that is missing".into()),
            })
        }).collect()
    }

    /// The values of items without spreads.
    pub(super) fn items(&mut self, items: &[ArrayElem]) -> Res<Vec<Reg>> {
        let mut regs = Vec::new();
        let all: Vec<&Expr> = items.iter().filter_map(|a| match a { ArrayElem::Item(e) => Some(e), _ => None }).collect();
        let mut done = 0;
        for item in items {
            regs.push(match item {
                ArrayElem::Item(e) => {
                    done += 1;
                    self.operand(e, &all[done..])?
                }
                _ => {
                    let hole = self.reg();
                    self.constant(hole, Const::Hole);
                    hole
                }
            });
        }
        Ok(regs)
    }

    /// The key of a property: its text, or a register with it.
    pub fn property_key(&mut self, key: &PropKey) -> Res<Result<String, Reg>> {
        Ok(match key {
            PropKey::Ident(n) => Ok(n.clone()),
            PropKey::Str(s) => Ok(s.to_string()),
            PropKey::Num(n) => Ok(super::number_text(*n)),
            PropKey::Computed(e) => match literal(e) {
                Some(Const::Text(t)) => Ok(String::from_utf8_lossy(&t).into_owned()),
                _ => {
                    let key = self.reg();
                    self.expr(e, key)?;
                    self.emit(Op::library(key, I::ToKey, [key]));
                    Err(key)
                }
            },
        })
    }

    pub fn key_register(&mut self, key: Result<String, Reg>) -> Reg {
        match key {
            Ok(name) => {
                let key = self.reg();
                self.constant(key, name);
                key
            }
            Err(key) => key,
        }
    }

    fn object(&mut self, props: &[PropDef], dst: Reg) -> Res {
        let on = self.reg();
        if let Some(names) = plain_keys(props) {
            // Every key is a plain name, so the object is made with all of its fields at once.
            let items = self.fields(&names, props)?;
            self.emit(Op::New { dst: on, kind: OBJECT, items });
            self.b().copy(dst, on);
            return Ok(());
        }
        let props = match props {
            [] => {
                self.emit(Op::New { dst: on, kind: OBJECT, items: vec![] });
                props
            }
            [PropDef::Spread(e), rest @ ..] => {
                self.temporary(|c| {
                    let from = c.operand(e, &[])?;
                    c.emit(Op::NewCopy { dst: on, kind: OBJECT, from, room: expected_fields(rest) });
                    Ok(())
                })?;
                rest
            }
            _ => {
                self.emit(Op::NewSized { dst: on, kind: OBJECT, items: 0, keys: expected_fields(props) });
                props
            }
        };
        let home = scope::object_home(props);
        if let Some(at) = home {
            self.open(at);
            self.declare_value(at, HOME, on)?;
        }
        for p in props {
            self.temporary(|c| {
                match p {
                    PropDef::KeyValue { key, value } => {
                        let fixed = fixed_name(key);
                        let key = c.property_key(key)?;
                        let name = key.as_deref().ok();
                        let anonymous = is_anonymous_fn(value);
                        let src = if anonymous { let r = c.reg(); c.named(value, name, r)?; r } else { c.operand(value, &[])? };
                        let computed = key.is_err();
                        if let Some(name) = fixed {
                            c.emit(Op::DefineField { on, name: Const::text(name), src });
                            return Ok(());
                        }
                        let key = c.key_register(key);
                        if anonymous && computed { c.name_function(src, key); }
                        c.emit(Op::Define { on, key, src, enumerable: true });
                    }
                    PropDef::Method { key, func } | PropDef::Getter { key, func } | PropDef::Setter { key, func } => {
                        let fixed = fixed_name(key).filter(|_| matches!(p, PropDef::Method { .. }));
                        let key = c.property_key(key)?;
                        let function = c.reg();
                        let member = Member { name: key.as_deref().ok(), home: Some(HOME), ..Member::default() };
                        c.function(func, member, function)?;
                        let computed = key.is_err();
                        if let Some(name) = fixed {
                            c.emit(Op::DefineField { on, name: Const::text(name), src: function });
                        } else if let PropDef::Method { .. } = p {
                            let key = c.key_register(key);
                            if computed { c.name_function(function, key); }
                            c.emit(Op::Define { on, key, src: function, enumerable: true });
                        } else {
                            let key = c.key_register(key);
                            c.emit(Op::Accessor { on, key, function, setter: matches!(p, PropDef::Setter { .. }), enumerable: true });
                        }
                    }
                    PropDef::Spread(e) => {
                        let from = c.operand(e, &[])?;
                        let unused = c.reg();
                        c.emit(Op::library(unused, I::CopyProperties, [on, from]));
                    }
                    PropDef::Proto(e) => {
                        let proto = c.operand(e, &[])?;
                        c.emit(Op::SetPrototype { on, proto });
                    }
                    PropDef::Cover { .. } => return Err("an object literal with an initializer".into()),
                }
                Ok(())
            })?;
        }
        if home.is_some() { self.scopes().pop(); }
        self.b().copy(dst, on);
        Ok(())
    }

    /// The keys `names` of `props`, each with its value behind it.
    fn fields(&mut self, names: &[String], props: &[PropDef]) -> Res<Vec<Reg>> {
        let items = self.b().regs(2 * names.len());
        for (n, (name, p)) in names.iter().zip(props).enumerate() {
            let PropDef::KeyValue { value, .. } = p else { unreachable!() };
            let src = items + 2 * n + 1;
            if is_anonymous_fn(value) { self.named(value, Some(name), src)?; } else { self.expr(value, src)?; }
        }
        // After the values, so that no branch in one of those is between the keys and the object.
        for (n, name) in names.iter().enumerate() {
            self.constant(items + 2 * n, name.clone());
        }
        Ok((items..items + 2 * names.len()).collect())
    }

    fn tagged(&mut self, tag: &Expr, quasis: &[(Option<String>, String)], subs: &[Expr], dst: Reg) -> Res {
        let (callee, receiver, args) = self.tagged_call(tag, quasis, subs)?;
        self.emit(Op::Call { callee, receiver: Some(receiver), args: args.into(), results: Results::one(dst) });
        Ok(())
    }

    /// The function a tagged template calls, its receiver and its arguments. The list of texts among
    /// them is made once.
    pub(super) fn tagged_call(&mut self, tag: &Expr, quasis: &[(Option<String>, String)], subs: &[Expr]) -> Res<(Reg, Reg, Vec<Reg>)> {
        let (callee, receiver) = self.callee(tag, &subs.iter().collect::<Vec<_>>())?;
        let (texts, made) = (self.reg(), self.b().label());
        let name = format!("%template{}", self.serial());
        self.emit(Op::GetGlobal { dst: texts, name: name.as_str().into(), optional: true });
        self.b().branch_nil(texts, false, made);
        self.temporary(|c| {
            let raw = c.reg();
            let first = c.b().regs(quasis.len());
            for (i, (cooked, _)) in quasis.iter().enumerate() {
                c.constant(first + i, cooked.as_deref().map_or(Const::Nil, Const::text));
            }
            c.emit(Op::New { dst: texts, kind: LIST, items: run(first, quasis.len()) });
            for (i, (_, text)) in quasis.iter().enumerate() { c.constant(first + i, text.as_str()); }
            c.emit(Op::New { dst: raw, kind: LIST, items: run(first, quasis.len()) });
            let key = c.reg();
            c.constant(key, "raw");
            c.emit(Op::Define { on: texts, key, src: raw, enumerable: false });
            for list in [raw, texts] { c.emit(Op::library(first, I::Freeze, [list])); }
            c.b().set_global(name.as_str(), texts);
            Ok(())
        })?;
        self.b().bind(made);
        let mut args = vec![texts];
        for (i, e) in subs.iter().enumerate() { args.push(self.operand(e, &subs[i + 1..].iter().collect::<Vec<_>>())?); }
        Ok((callee, receiver, args))
    }

    // Calls.

    /// The function a call runs and its receiver.
    pub(super) fn callee(&mut self, e: &Expr, later: &[&Expr]) -> Res<(Reg, Reg)> {
        match bare(e) {
            e @ (Expr::Member { .. } | Expr::Index { .. }) => {
                let callee = self.reg();
                let target = self.target(e, later)?;
                let receiver = match &target {
                    Target::Field { on, name } => {
                        self.emit(Op::GetField { dst: callee, on: *on, name: name.clone(), called: true });
                        return Ok((callee, *on));
                    }
                    Target::Element { on, .. } | Target::Private { on, .. } => *on,
                    Target::Parent { this, .. } | Target::Written { this, .. } => *this,
                    Target::Variable { .. } | Target::Unreachable => return Err("a property without an object".into()),
                };
                self.get(&target, callee, false)?;
                Ok((callee, receiver))
            }
            Expr::OptionalChain(inner) => {
                let (none, end) = (self.b().label(), self.b().label());
                let at = self.b().regs(2);
                self.f().chains.push(none);
                let (callee, receiver) = self.callee(inner, later)?;
                self.f().chains.pop();
                self.b().copy(at, callee);
                self.b().copy(at + 1, receiver);
                self.b().jump(end);
                self.b().bind(none);
                self.emit(Op::Clear { first: at, count: 2 });
                self.b().bind(end);
                Ok((at, at + 1))
            }
            Expr::Ident(name) if self.program.modules[self.module].defines && self.defined.contains_key(&name[..]) => {
                let (callee, receiver) = (self.reg(), self.reg());
                let function = self.defined[&name[..]];
                self.emit(Op::Closure { dst: callee, function, captures: vec![] });
                self.constant(receiver, Const::Nil);
                Ok((callee, receiver))
            }
            Expr::Ident(name) if matches!(self.resolve(name)?, (withs, _) if !withs.is_empty()) => {
                let target = self.variable(name)?;
                let callee = self.reg();
                self.get(&target, callee, false)?;
                let Target::Variable { on: Some(on), .. } = target else { return Err("a name without its object".into()) };
                Ok((callee, on))
            }
            e => {
                let callee = self.operand(e, later)?;
                let receiver = self.reg();
                self.constant(receiver, Const::Nil);
                Ok((callee, receiver))
            }
        }
    }

    /// The name of the operation that a call in a definition of the library stands for, see `definitions.js`.
    pub(super) fn operation<'e>(&self, callee: &'e Expr) -> Option<&'e str> {
        match callee {
            Expr::Member { obj, prop, .. } if self.program.modules[self.module].defines && matches!(&**obj, Expr::Ident(n) if n.as_ref() == "__host") =>
                matches!(prop.as_ref(), "call" | "append" | "size" | "pairs").then_some(prop.as_ref()),
            _ => None,
        }
    }

    fn call(&mut self, callee: &Expr, args: &Vec<ArrayElem>, optional: bool, pos: u32, dst: Option<Reg>) -> Res {
        if let Some(name) = self.operation(callee) {
            let args = self.items(args)?;
            let op = match (name, &args[..], dst) {
                ("call", [callee, receiver, args @ ..], _) =>
                    Op::Call { callee: *callee, receiver: Some(*receiver), args: args.to_vec().into(), results: dst.map_or(Results::NONE, Results::one) },
                ("size", &[src], Some(dst)) => Op::Length { dst, src },
                ("append", &[to, item], None) => Op::Append { to, items: [item].into() },
                ("append", &[to], None) => {
                    let hole = self.reg();
                    self.constant(hole, Const::Hole);
                    Op::Append { to, items: [hole].into() }
                }
                _ => return Err(format!("__host.{name} does not fit here")),
            };
            self.emit(op);
            return Ok(());
        }
        match callee {
            Expr::Super => return self.call_parent(args, dst),
            Expr::Ident(n) if matches!(n.as_ref(), "eval" | "Function") && self.resolve(n)?.1.is_none() => {
                if self.text(args, dst)? { return Ok(()); }
                if n.as_ref() == "eval" {
                    let value = self.items(args)?;
                    if let Some(dst) = dst {
                        match value.first() { Some(&v) => self.b().copy(dst, v), None => self.constant(dst, Const::Nil) }
                    }
                    return Ok(());
                }
            }
            _ => {}
        }
        let later: Vec<&Expr> = args.iter().filter_map(|a| match a { ArrayElem::Item(e) | ArrayElem::Spread(e) => Some(e), _ => None }).collect();
        let (callee, receiver) = self.callee(callee, &later)?;
        if optional { self.link(callee)?; }
        if args.iter().any(|a| matches!(a, ArrayElem::Spread(_))) {
            let parts = self.parts(args)?;
            self.position(pos);
            let dst = dst.unwrap_or_else(|| self.reg());
            self.emit(Op::CallList { dst, callee, receiver: Some(receiver), parts, names: None });
            return Ok(());
        }
        let args = self.items(args)?;
        self.position(pos);
        let results = dst.map_or(Results::NONE, Results::one);
        self.emit(Op::Call { callee, receiver: Some(receiver), args: args.into(), results });
        Ok(())
    }

    fn construct(&mut self, callee: &Expr, args: &Vec<ArrayElem>, pos: u32, dst: Reg) -> Res {
        if matches!(callee, Expr::Ident(n) if n.as_ref() == "Function" && self.resolve(n)?.1.is_none()) && self.text(args, Some(dst))? { return Ok(()); }
        let later: Vec<&Expr> = args.iter().filter_map(|a| match a { ArrayElem::Item(e) | ArrayElem::Spread(e) => Some(e), _ => None }).collect();
        let class = self.operand(callee, &later)?;
        if args.iter().any(|a| matches!(a, ArrayElem::Spread(_))) {
            let parts = self.parts(args)?;
            self.position(pos);
            self.emit(Op::ConstructList { dst, class, parts });
            return Ok(());
        }
        let args = self.items(args)?;
        self.position(pos);
        self.emit(Op::Construct { dst, class, args });
        Ok(())
    }

    pub(super) fn position(&mut self, pos: u32) {
        if self.quoted { return; }
        if let Some((line, column)) = self.program.position(self.module, pos) { self.b().at(line, column); }
    }

    /// A program in constant text runs where it is written. False when there is no such text.
    fn text(&mut self, args: &Vec<ArrayElem>, dst: Option<Reg>) -> Res<bool> {
        let Some(text) = self.facts.texts.get(&scope::node(args)).cloned() else { return Ok(false) };
        let outside = std::mem::replace(&mut self.quoted, true);
        let outcome = self.quoted(text, dst);
        self.quoted = outside;
        outcome.map(|()| true)
    }

    fn quoted(&mut self, text: Text, dst: Option<Reg>) -> Res {
        match text {
            Text::Malformed(message) => {
                let (class, value) = (self.reg(), self.reg());
                self.b().get_global(class, "SyntaxError");
                self.constant(value, message);
                self.emit(Op::Construct { dst: value, class, args: vec![value] });
                self.emit(Op::Throw { value, keeps_frames: false });
            }
            Text::Function(f) => {
                let function = self.detached(&f)?;
                let dst = match dst { Some(dst) => dst, None => self.reg() };
                self.emit(Op::Closure { dst, function, captures: vec![] });
            }
            Text::Program { body, strict } => {
                let value = self.reg();
                self.constant(value, Const::Nil);
                let outer = (self.f().completion.replace(value), std::mem::replace(&mut self.f().strict, strict));
                let at = id(Opens::Block, &*body);
                self.open(at);
                let ops = collect_hoist_ops(&body, strict, &[]);
                if strict { for name in crate::interpreter::hoisted_names(&ops) { self.declare_nil(at, &name)?; } }
                self.declare_early(at, &scope::lexical_names(&*body))?;
                for op in &ops {
                    let HoistOp::Fn(name, f) = op else { continue };
                    self.temporary(|c| {
                        let function = c.reg();
                        c.function(f, Member::default(), function)?;
                        let target = c.variable(name)?;
                        c.put(&target, function)
                    })?;
                }
                self.statements(&body)?;
                self.scopes().pop();
                (self.f().completion, self.f().strict) = outer;
                if let Some(dst) = dst { self.b().copy(dst, value); }
            }
        }
        Ok(())
    }

    /// The prototype of the class whose method is running, or the class itself in a static one.
    pub fn class_home(is_static: bool) -> &'static str { if is_static { CLASS } else { PROTOTYPE } }
}

/// How many constants a container literal holds, when it holds nothing else.
fn constants(e: &Expr) -> Option<usize> {
    match bare(e) {
        Expr::Array(items) => items.iter().try_fold(0, |n, item| match item {
            ArrayElem::Item(e) => Some(n + constants(e)?),
            ArrayElem::Hole => Some(n + 1),
            ArrayElem::Spread(_) => None,
        }),
        Expr::Object(props) => props.iter().try_fold(0, |n, p| match p {
            PropDef::KeyValue { key: PropKey::Ident(_) | PropKey::Str(_) | PropKey::Num(_), value } => Some(n + constants(value)?),
            _ => None,
        }),
        Expr::Num(_) | Expr::Str(_) | Expr::Bool(_) | Expr::Null | Expr::Undefined => Some(1),
        e => literal(e).map(|_| 1),
    }
}

/// The value of a literal of [`constants`].
fn data(e: &Expr) -> Option<Const> {
    Some(match bare(e) {
        Expr::Array(items) => Const::List(items.iter().map(|item| match item {
            ArrayElem::Item(e) => data(e),
            ArrayElem::Hole => Some(Const::Hole),
            ArrayElem::Spread(_) => None,
        }).collect::<Option<_>>()?),
        Expr::Object(props) => Const::Map(props.iter().map(|p| {
            let PropDef::KeyValue { key, value } = p else { return None };
            let key = match key {
                PropKey::Ident(name) => Const::text(name),
                PropKey::Str(name) => Const::text(name),
                PropKey::Num(n) => Const::from(super::number_text(*n)),
                PropKey::Computed(_) => return None,
            };
            Some((key, data(value)?))
        }).collect::<Option<_>>()?),
        e => literal(e)?,
    })
}

/// How many fields an object gets from these parts of its literal, where a spread one brings an unknown number.
fn expected_fields(props: &[PropDef]) -> u32 {
    props.iter().map(|p| if let PropDef::Spread(_) = p { 4 } else { 1 }).sum()
}

/// The name of a property which the source spells out, and which means nothing else than that.
fn fixed_name(key: &PropKey) -> Option<&str> {
    let name: &str = match key {
        PropKey::Ident(n) => n,
        PropKey::Str(s) => s,
        _ => return None,
    };
    let special = name.bytes().next().is_none_or(|c| c.is_ascii_digit() || c == b'#') || name == "__proto__";
    (!special).then_some(name)
}

/// The keys of an object literal of plain fields only, each a fixed name that is no array index
/// and not `__proto__`, at most once each.
fn plain_keys(props: &[PropDef]) -> Option<Vec<String>> {
    const MOST: usize = 16;
    if props.is_empty() || props.len() > MOST { return None; }
    let mut names: Vec<String> = Vec::with_capacity(props.len());
    for p in props {
        let PropDef::KeyValue { key, .. } = p else { return None };
        let name = match key {
            PropKey::Ident(n) => n.clone(),
            PropKey::Str(s) => s.to_string(),
            _ => return None,
        };
        let index = !name.is_empty() && name.bytes().all(|c| c.is_ascii_digit());
        if index || name == "__proto__" || names.contains(&name) { return None; }
        names.push(name);
    }
    Some(names)
}
