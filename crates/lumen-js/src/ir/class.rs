//! Classes: the prototype, the constructor, the members, and the fields of instances.
//!
//! A class is an object made by `NewClass`, whose prototype is made by `NewObject` from the prototype of
//! its parent. The constructor is the field `\0init` of the prototype. The compiler's names for the parts
//! of a class (`%prototype`, `%class`, `%parent`, `%fields`) live in the class scope, which members reach
//! through closures.

use std::rc::Rc;

use lumen_vm::aot_abi::dynamic::{Intrinsic as I, LIST, OBJECT, TYPE};
use lumen_vm::ir::{Args, Const, Op, Reg, Results};

use super::function::{Compiler, Member, Res, Role};
use super::scope::{
    self, id, is_decorated, is_instance_field, key_name, needs_brand, private_name, private_names, private_var, transforms_name,
    Id, Opens, CLASS, CLASS_INITIALIZERS, FIELDS, INITIALIZERS, METADATA, NEW_TARGET, PARENT, PROTOTYPE, RECEIVER, THIS,
};
use crate::ast::*;
use crate::eval::DEFAULT_CTOR_ARGS;

/// The field of a prototype that holds the constructor. Enumeration skips a key that starts with NUL.
const CONSTRUCTOR: &str = "\0init";

/// The name a member is shown with, when the key is written.
fn static_name(key: &PropKey) -> Option<String> {
    match key {
        PropKey::Ident(n) => Some(n.clone()),
        PropKey::Str(s) => Some(s.to_string()),
        PropKey::Num(n) => Some(super::number_text(*n)),
        PropKey::Computed(_) => None,
    }
}

/// The constructor of a class that spells none: it passes its arguments to its parent.
fn default_constructor(derived: bool) -> Rc<Function> {
    let mut f = if derived {
        let call = Expr::Call {
            callee: Box::new(Expr::Super),
            args: vec![ArrayElem::Spread(Expr::Ident(DEFAULT_CTOR_ARGS.into()))],
            optional: false,
            pos: NO_POS,
        };
        Function::synthetic(None, vec![Stmt::Expr(call)], true, false)
    } else {
        Function::synthetic(None, vec![], true, false)
    };
    if derived {
        f.params = vec![Param { pattern: Pattern::Ident(DEFAULT_CTOR_ARGS.into()), default: None, rest: true }];
    }
    Rc::new(f)
}

impl Compiler<'_> {
    /// Evaluate a class into `dst`.
    pub fn class(&mut self, class: &Rc<Class>, name: Option<&str>, dst: Reg) -> Res {
        let shown = class.name.as_deref().or(name).unwrap_or("");
        let at = id(Opens::Class, &**class);
        self.open(at);
        let outcome = self.class_body(class, at, shown, dst);
        self.scopes().pop();
        outcome
    }

    fn class_body(&mut self, class: &Rc<Class>, at: Id, shown: &str, dst: Reg) -> Res {
        let derived = class.superclass.is_some();
        for n in [PROTOTYPE, CLASS, PARENT, FIELDS, INITIALIZERS, CLASS_INITIALIZERS, METADATA] { self.declare_nil(at, n)?; }
        if let Some(n) = class.name.as_deref() { self.declare_early(at, &[(n.to_string(), DeclKind::Const)])?; }
        for (i, m) in class.members.iter().enumerate() {
            if let PropKey::Computed(_) = m.key { self.declare_nil(at, &key_name(i))?; }
            if !m.decorators.is_empty() { self.declare_nil(at, &transforms_name(i))?; }
        }
        for (name, method) in private_names(class) {
            let var = private_var(&name);
            self.private_insert(&name, var.clone(), method)?;
            let key = self.reg();
            self.temporary(|c| {
                let text = c.reg();
                c.constant(text, name.trim_start_matches('#'));
                c.helper("__privateKey", &[text], key);
                Ok(())
            })?;
            self.declare_value(at, &var, key)?;
        }

        let parent = self.reg();
        match &class.superclass {
            Some(s) => self.temporary(|c| c.expr(s, parent))?,
            None => self.constant(parent, Const::Nil),
        }
        // The parent must be a constructor before its prototype is read.
        let class_reg = self.reg();
        let inherits = !matches!(class.superclass.as_deref(), None | Some(Expr::Null));
        let bases = if inherits { vec![parent] } else { vec![] };
        self.emit(Op::NewClass { dst: class_reg, name: Const::text(shown), bases, members: None });
        let base = self.reg();
        match class.superclass.as_deref() {
            Some(Expr::Null) => self.constant(base, Const::Null),
            Some(_) => self.b().get_field(base, parent, "prototype"),
            None => self.constant(base, Const::Nil),
        }
        let proto = self.reg();
        self.emit(Op::NewObject { dst: proto, kind: OBJECT, proto: base });
        self.set_internal(PROTOTYPE, proto)?;
        self.set_internal(CLASS, class_reg)?;
        self.set_internal(PARENT, parent)?;
        let fresh;
        let ctor: &Rc<Function> = match scope::constructor(class) {
            Some(f) => f,
            None => {
                fresh = default_constructor(derived);
                &fresh
            }
        };
        self.temporary(|c| {
            let (key, value) = (c.reg(), c.reg());
            let length = ctor.params.iter().take_while(|p| p.default.is_none() && !p.rest).count();
            c.constant(value, Const::Num(length as f64));
            c.define(class_reg, "length", key, value);
            c.constant(value, shown);
            c.define(class_reg, "name", key, value);
            c.define(class_reg, "prototype", key, proto);
            c.define(proto, "constructor", key, class_reg);
            Ok(())
        })?;

        if is_decorated(class) {
            for n in [INITIALIZERS, CLASS_INITIALIZERS] {
                let list = self.reg();
                self.emit(Op::New { dst: list, kind: LIST, items: vec![] });
                self.set_internal(n, list)?;
            }
            let metadata = self.reg();
            self.helper("__metadata", &[parent], metadata);
            self.set_internal(METADATA, metadata)?;
        }

        let ctor_reg = self.reg();
        self.function(ctor, Member { name: Some(shown), home: Some(PROTOTYPE), role: Role::Constructor { derived }, class: Some(class) }, ctor_reg)?;
        self.temporary(|c| {
            let key = c.reg();
            c.define(proto, CONSTRUCTOR, key, ctor_reg);
            Ok(())
        })?;

        if derived {
            let fields = self.reg();
            self.synthetic("%fields", 0, fields, |c| c.define_fields(class, 0))?;
            self.set_internal(FIELDS, fields)?;
        }

        self.members(class, proto, class_reg)?;

        let result = self.reg();
        self.copy_value(result, class_reg);
        if !class.decorators.is_empty() {
            let key = self.reg();
            self.constant(key, shown);
            self.decorate(&class.decorators, class_reg, "class", (key, None), false, result)?;
        }
        if let Some(name) = class.name.as_deref() {
            self.initialize(name, DeclKind::Const, result)?;
        }
        self.statics(class, class_reg)?;
        if is_decorated(class) {
            let metadata = self.internal(METADATA)?;
            self.temporary(|c| {
                let (value, unused) = (c.reg(), c.reg());
                c.load(&metadata, value)?;
                c.helper("__defineMetadata", &[result, value], unused);
                Ok(())
            })?;
            self.run_initializers(CLASS_INITIALIZERS, result)?;
        }
        self.copy_value(dst, result);
        Ok(())
    }

    /// The methods and accessors, the computed keys and the decorators of the elements that are not
    /// initialized per instance or per class.
    fn members(&mut self, class: &Rc<Class>, proto: Reg, class_reg: Reg) -> Res {
        for (i, m) in class.members.iter().enumerate() {
            if matches!(m.kind, MemberKind::Constructor | MemberKind::StaticBlock) { continue; }
            if let PropKey::Computed(_) = m.key {
                let key = self.property_key(&m.key)?;
                let key = self.key_register(key);
                self.set_internal(&key_name(i), key)?;
                if m.is_static {
                    self.temporary(|c| {
                        let (name, same, ok) = (c.reg(), c.reg(), c.b().label());
                        c.constant(name, "prototype");
                        c.emit(Op::Compare { dst: same, op: lumen_vm::ir::Compare::Strict, lhs: key, rhs: name });
                        c.b().branch(same, false, ok);
                        c.throw_new("TypeError", "Classes may not have a static property named 'prototype'")?;
                        c.b().bind(ok);
                        Ok(())
                    })?;
                }
            }
            let target = if m.is_static { class_reg } else { proto };
            let shown = static_name(&m.key);
            let home = Some(Self::class_home(m.is_static));
            match m.kind {
                MemberKind::Method | MemberKind::Get | MemberKind::Set => {
                    let Some(func) = &m.func else { return Err("a method without a body".into()) };
                    let function = self.reg();
                    self.function(func, Member { name: shown.as_deref(), home, role: Role::Plain, class: None }, function)?;
                    let key = self.member_key(i, m)?;
                    if !m.decorators.is_empty() {
                        let kind = match m.kind { MemberKind::Get => "getter", MemberKind::Set => "setter", _ => "method" };
                        self.decorate(&m.decorators, function, kind, (key, private_name(m)), m.is_static, function)?;
                    }
                    self.emit(match m.kind {
                        MemberKind::Method => Op::Define { on: target, key, src: function, enumerable: false },
                        MemberKind::Get => Op::Accessor { on: target, key, function, setter: false, enumerable: false },
                        _ => Op::Accessor { on: target, key, function, setter: true, enumerable: false },
                    });
                }
                MemberKind::Accessor => {
                    let backing = format!("%accessor{i}");
                    let (getter, setter) = (self.reg(), self.reg());
                    let name = shown.as_deref().unwrap_or("");
                    self.synthetic(name, 0, getter, |c| {
                        let (key, _) = c.private_key(&backing)?;
                        let value = c.reg();
                        c.emit(Op::GetIndex { dst: value, on: 0, key });
                        c.b().ret(Args::one(value));
                        Ok(())
                    })?;
                    self.synthetic(name, 1, setter, |c| {
                        let (key, _) = c.private_key(&backing)?;
                        c.emit(Op::SetIndex { on: 0, key, src: 1 });
                        c.b().ret(Args::none());
                        Ok(())
                    })?;
                    let key = self.member_key(i, m)?;
                    if !m.decorators.is_empty() {
                        let (pair, transforms) = (self.reg(), self.reg());
                        self.emit(Op::New { dst: pair, kind: OBJECT, items: vec![] });
                        self.b().set_field(pair, "get", getter);
                        self.b().set_field(pair, "set", setter);
                        self.decorate(&m.decorators, pair, "accessor", (key, private_name(m)), m.is_static, pair)?;
                        self.b().get_field(getter, pair, "get");
                        self.b().get_field(setter, pair, "set");
                        self.b().get_field(transforms, pair, "init");
                        self.set_internal(&transforms_name(i), transforms)?;
                    }
                    self.emit(Op::Accessor { on: target, key, function: getter, setter: false, enumerable: false });
                    self.emit(Op::Accessor { on: target, key, function: setter, setter: true, enumerable: false });
                }
                MemberKind::Field => {
                    if !m.decorators.is_empty() {
                        let (nil, transforms) = (self.reg(), self.reg());
                        self.constant(nil, Const::Nil);
                        let key = self.member_key(i, m)?;
                        self.decorate(&m.decorators, nil, "field", (key, private_name(m)), m.is_static, transforms)?;
                        self.set_internal(&transforms_name(i), transforms)?;
                    }
                }
                MemberKind::Constructor | MemberKind::StaticBlock => {}
            }
        }
        Ok(())
    }

    /// The static fields and static blocks, in order. They run with `this` as the class.
    fn statics(&mut self, class: &Rc<Class>, class_reg: Reg) -> Res {
        for (i, m) in class.members.iter().enumerate() {
            if !m.is_static { continue; }
            let block = m.func.as_ref().filter(|_| m.kind == MemberKind::StaticBlock);
            let initialized = matches!(m.kind, MemberKind::Field | MemberKind::Accessor);
            if block.is_none() && !initialized { continue; }
            let at = id(Opens::Static, m);
            self.open(at);
            self.declare_value(at, THIS, class_reg)?;
            let nil = self.reg();
            self.emit(Op::Const { dst: nil, value: Const::Nil });
            self.declare_value(at, NEW_TARGET, nil)?;
            let home = self.f().home.replace(CLASS);
            let strict = std::mem::replace(&mut self.f().strict, true);
            match block {
                Some(f) => self.body(&f.body(), true, &[])?,
                None => self.field_value(i, m, class_reg, class_reg)?,
            }
            self.f().home = home;
            self.f().strict = strict;
            self.scopes().pop();
        }
        Ok(())
    }

    /// Define the field or the backing field of an accessor on `on`. `this` is the receiver of the initializer.
    fn field_value(&mut self, i: usize, m: &ClassMember, on: Reg, this: Reg) -> Res {
        let key = if m.kind == MemberKind::Accessor {
            self.private_key(&format!("%accessor{i}"))?.0
        } else {
            self.member_key(i, m)?
        };
        let name = static_name(&m.key);
        let value = self.reg();
        match &m.value {
            Some(v) => self.temporary(|c| c.named(v, name.as_deref(), value))?,
            None => self.constant(value, Const::Nil),
        }
        if !m.decorators.is_empty() {
            self.apply_transform(i, value, this)?;
        }
        let private = matches!(&m.key, PropKey::Ident(n) if n.starts_with('#')) || m.kind == MemberKind::Accessor;
        self.emit(Op::Define { on, key, src: value, enumerable: !private });
        Ok(())
    }

    /// Put the initial value of a decorated field through the functions that its decorators returned.
    fn apply_transform(&mut self, i: usize, value: Reg, this: Reg) -> Res {
        let transforms = self.internal(&transforms_name(i))?;
        let t = self.reg();
        self.load(&transforms, t)?;
        self.helper("__transform", &[t, value, this], value);
        Ok(())
    }

    /// The initializers of instances (`%initializers`) run on `this`, after the fields.
    fn run_initializers(&mut self, list: &str, this: Reg) -> Res {
        let var = self.internal(list)?;
        let (l, unused) = (self.reg(), self.reg());
        self.load(&var, l)?;
        self.helper("__runInitializers", &[l, this], unused);
        Ok(())
    }

    /// The fields of an instance, written onto `this`.
    pub fn define_fields(&mut self, class: &Rc<Class>, this: Reg) -> Res {
        let at = id(Opens::Fields, &**class);
        self.open(at);
        self.declare_value(at, THIS, this)?;
        let nil = self.reg();
        self.emit(Op::Const { dst: nil, value: Const::Nil });
        self.declare_value(at, NEW_TARGET, nil)?;
        if class.members.iter().any(needs_brand) {
            self.temporary(|c| {
                let (key, _) = c.private_key("%brand")?;
                let value = c.reg();
                c.constant(value, Const::Bool(true));
                c.emit(Op::Define { on: this, key, src: value, enumerable: false });
                Ok(())
            })?;
        }
        for (i, m) in class.members.iter().enumerate() {
            if !is_instance_field(m) { continue; }
            self.field_value(i, m, this, this)?;
        }
        if is_decorated(class) { self.run_initializers(INITIALIZERS, this)?; }
        self.scopes().pop();
        Ok(())
    }

    /// The key of a member: the value of a computed key, a private name, or the written name.
    fn member_key(&mut self, i: usize, m: &ClassMember) -> Res<Reg> {
        Ok(match &m.key {
            PropKey::Computed(_) => {
                let var = self.internal(&key_name(i))?;
                let r = self.reg();
                self.load(&var, r)?;
                r
            }
            PropKey::Ident(n) if n.starts_with('#') => self.private_key(n)?.0,
            other => {
                let key = self.property_key(other)?;
                self.key_register(key)
            }
        })
    }

    /// The key of the private name `name` in a new register, and whether the name is a method.
    pub(super) fn private_key(&mut self, name: &str) -> Res<(Reg, bool)> {
        let (var, method) = self.private(name)?;
        let var = self.internal(&var)?;
        let key = self.reg();
        self.load(&var, key)?;
        Ok((key, method))
    }

    /// The decorators of an element, applied to `value` in `dst`. `named` is the key of the element, and the
    /// way a private name is written.
    fn decorate(&mut self, decorators: &[Expr], value: Reg, kind: &str, named: (Reg, Option<&str>), is_static: bool, dst: Reg) -> Res {
        let list = self.reg();
        self.decorator_list(decorators, list)?;
        let (key, hidden) = named;
        let (kind_r, hidden_r, static_r, init, metadata) = (self.reg(), self.reg(), self.reg(), self.reg(), self.reg());
        self.constant(kind_r, kind);
        match hidden {
            Some(name) => self.constant(hidden_r, name),
            None => self.constant(hidden_r, Const::Nil),
        }
        self.constant(static_r, Const::Bool(is_static));
        let initializers = if is_static || kind == "class" { CLASS_INITIALIZERS } else { INITIALIZERS };
        for (name, dst) in [(initializers, init), (METADATA, metadata)] {
            let var = self.internal(name)?;
            self.load(&var, dst)?;
        }
        self.helper("__decorate", &[list, value, kind_r, key, hidden_r, static_r, init, metadata], dst);
        Ok(())
    }

    /// The decorator expressions in a new list in `dst`.
    fn decorator_list(&mut self, decorators: &[Expr], dst: Reg) -> Res {
        self.emit(Op::New { dst, kind: LIST, items: vec![] });
        for d in decorators {
            self.temporary(|c| {
                let r = c.operand(d, &[])?;
                c.emit(Op::Append { to: dst, items: Args::one(r) });
                Ok(())
            })?;
        }
        Ok(())
    }

    /// `super(...)`: the parent constructor runs on the receiver, and `this` becomes its result.
    pub fn call_parent(&mut self, args: &[ArrayElem], dst: Option<Reg>) -> Res {
        let (parent_reg, init, list, obj, target) = (self.reg(), self.reg(), self.reg(), self.reg(), self.reg());
        let var = self.internal(CLASS)?;
        let class = self.reg();
        self.load(&var, class)?;
        self.emit(Op::GetPrototype { dst: parent_reg, src: class });
        self.temporary(|c| {
            let (base, end) = (c.reg(), c.b().label());
            c.constant(init, Const::Nil);
            c.b().branch_nil(parent_reg, true, end);
            c.b().get_field(base, parent_reg, "prototype");
            c.b().branch_nil(base, true, end);
            c.b().get_field(init, base, CONSTRUCTOR);
            c.b().bind(end);
            Ok(())
        })?;
        self.list(args, list)?;
        let receiver = self.internal(RECEIVER)?;
        self.load(&receiver, obj)?;
        let constructed = self.internal(NEW_TARGET)?;
        self.load(&constructed, target)?;
        let (native, bound) = (self.b().label(), self.b().label());
        self.b().branch_nil(init, true, native);
        let res = self.reg();
        self.emit(Op::library(res, I::ConstructorCall, [init, obj, list, target]));
        self.b().branch_nil(res, true, bound);
        self.b().copy(obj, res);
        self.b().jump(bound);
        self.b().bind(native);
        self.emit(Op::library(obj, I::ConstructList, [parent_reg, list, target]));
        self.temporary(|c| {
            let own = c.reg();
            c.b().get_field(own, target, "prototype");
            c.emit(Op::SetPrototype { on: obj, proto: own });
            Ok(())
        })?;
        self.b().bind(bound);

        let this = self.internal(THIS)?;
        let current = self.reg();
        self.load_unset(&this, current)?;
        let (hole, same, ok) = (self.reg(), self.reg(), self.b().label());
        self.constant(hole, Const::Hole);
        self.emit(Op::Compare { dst: same, op: lumen_vm::ir::Compare::Same, lhs: current, rhs: hole });
        self.b().branch(same, true, ok);
        self.throw_new("ReferenceError", "super() may only be called once")?;
        self.b().bind(ok);
        self.store(&this, obj)?;

        let fields = self.internal(FIELDS)?;
        let (callee, unused) = (self.reg(), self.reg());
        self.load(&fields, callee)?;
        self.emit(Op::Call { callee, receiver: Some(obj), args: Args::none(), results: Results::one(unused) });
        if let Some(dst) = dst { self.b().copy(dst, obj); }
        Ok(())
    }

    /// The end of a derived constructor, where every return meets: `result` is what it returns. An
    /// object replaces the receiver, undefined keeps it, and anything else is an error. The receiver must be set by now.
    pub fn complete_derived(&mut self, result: Reg) -> Res {
        let (use_this, bad, ok) = (self.b().label(), self.b().label(), self.b().label());
        self.b().branch_nil(result, true, use_this);
        self.emit(Op::BranchNil { test: result, when: true, empty: true, to: bad });
        self.temporary(|c| {
            let (name, other, same) = (c.reg(), c.reg(), c.reg());
            c.emit(Op::library(name, I::TypeName, [result]));
            for kind in ["object", "function"] {
                c.constant(other, kind);
                c.emit(Op::Compare { dst: same, op: lumen_vm::ir::Compare::Strict, lhs: name, rhs: other });
                c.b().branch(same, true, ok);
            }
            Ok(())
        })?;
        self.b().bind(bad);
        self.b().fail(TYPE);
        self.b().bind(use_this);
        let this = self.internal(THIS)?;
        self.load_unset(&this, result)?;
        self.temporary(|c| {
            let (hole, same) = (c.reg(), c.reg());
            c.constant(hole, Const::Hole);
            c.emit(Op::Compare { dst: same, op: lumen_vm::ir::Compare::Same, lhs: result, rhs: hole });
            c.b().branch(same, false, ok);
            c.throw_new(
                "ReferenceError",
                "Must call super constructor in derived class before accessing 'this' or returning from derived constructor",
            )
        })?;
        self.b().bind(ok);
        self.b().exit_return(Args::one(result));
        Ok(())
    }

    /// Throw an error of the global class `class`.
    pub(super) fn throw_new(&mut self, class: &str, message: &str) -> Res {
        self.temporary(|c| {
            let (class_reg, value) = (c.reg(), c.reg());
            c.b().get_global(class_reg, class);
            c.constant(value, message);
            c.emit(Op::Construct { dst: value, class: class_reg, args: vec![value] });
            c.emit(Op::Throw { value, keeps_frames: false });
            Ok(())
        })
    }

    /// Give `on` the member `name`, which enumeration skips. `key` is a register to use.
    fn define(&mut self, on: Reg, name: &str, key: Reg, src: Reg) {
        self.constant(key, name);
        self.emit(Op::Define { on, key, src, enumerable: false });
    }

    /// Write `src` into the class-level name `name`.
    fn set_internal(&mut self, name: &str, src: Reg) -> Res {
        let var = self.internal(name)?;
        self.store(&var, src)
    }

    fn copy_value(&mut self, dst: Reg, src: Reg) { self.b().copy(dst, src); }

    fn private_insert(&mut self, name: &str, var: String, method: bool) -> Res {
        let scope = self.scopes().last_mut().ok_or("no scope")?;
        std::sync::Arc::make_mut(&mut scope.private).entry(name.to_string()).or_insert((var, method));
        Ok(())
    }
}
