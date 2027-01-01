//! Classes: the prototype, the constructor, the members, and the fields of instances.
//!
//! A class is an object made by `NewClass`, whose prototype is made by `NewObject` from the prototype of
//! its parent. The constructor is the field `\0init` of the prototype. The compiler's names for the parts
//! of a class (`%prototype`, `%class`, `%parent`, `%fields`) live in the class scope, which members reach
//! through closures.

use std::rc::Rc;

use lumen_vm::aot_abi::dynamic::{Intrinsic as I, LIST, OBJECT, TYPE};
use lumen_vm::ir::{Args, Compare, Const, Label, Op, Part, Reg, Results};

use super::function::{Compiler, Member, Place, Res, Role};
use super::scope::{
    self, accessor_name, brand_var, id, is_decorated, is_instance_field, key_name, needs_brand, private_name, private_names, private_var,
    setter_var, transforms_name, Id, Opens, Private, BRAND, CLASS, CLASS_INITIALIZERS, FIELDS, INITIALIZERS, METADATA, NEW_TARGET, PARENT,
    PASSED, PROTOTYPE, RECEIVER, STATIC_BRAND, THIS,
};
use crate::ast::*;

/// The field of a prototype that holds the constructor. Enumeration skips a key that starts with NUL.
const CONSTRUCTOR: &str = "\0init";
/// The entry of a class itself that holds its constructor, for the constructors of the classes that
/// extend it.
const OWN_CONSTRUCTOR: &str = "\0own-init";

/// The arguments of a call of the parent constructor.
#[derive(Clone)]
enum Given { Values(Vec<Reg>), Parts(Vec<Part>) }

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
            args: vec![ArrayElem::Spread(Expr::Ident(PASSED.into()))],
            optional: false,
            pos: NO_POS,
        };
        Function::synthetic(None, vec![Stmt::Expr(call)], true, false)
    } else {
        Function::synthetic(None, vec![], true, false)
    };
    if derived {
        f.params = vec![Param { pattern: Pattern::Ident(PASSED.into()), default: None, rest: true }];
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
        if let Some(n) = class.name.as_deref() { self.declare_early(at, &[(n.to_string(), DeclKind::Const)])?; }
        // What `super` and private names mean in the expression for the parent is up to the class around this one.
        let parent = self.reg();
        match &class.superclass {
            Some(s) => self.strictly(|c| c.temporary(|c| c.expr(s, parent)))?,
            None => self.constant(parent, Const::Nil),
        }
        for n in [INITIALIZERS, CLASS_INITIALIZERS, METADATA] { self.declare_nil(at, n)?; }
        for (i, m) in class.members.iter().enumerate() {
            if let PropKey::Computed(_) = m.key { self.declare_nil(at, &key_name(i))?; }
            if !m.decorators.is_empty() { self.declare_nil(at, &transforms_name(i))?; }
        }
        for (name, kind, is_static) in private_names(class) {
            Rc::make_mut(&mut self.scopes().last_mut().ok_or("no scope")?.private).insert(name.clone(), kind);
            let value = self.reg();
            if kind == Private::Field {
                self.temporary(|c| {
                    let text = c.reg();
                    c.constant(text, name.trim_start_matches('#'));
                    c.emit(Op::library(value, I::OwnName, [text]));
                    Ok(())
                })?;
            } else {
                self.constant(value, Const::Nil);
                let brand = self.private_key(if is_static { STATIC_BRAND } else { BRAND })?;
                self.declare_value(at, &brand_var(&name), brand)?;
            }
            self.declare_value(at, &private_var(&name), value)?;
            if let Private::Accessor { .. } = kind { self.declare_nil(at, &setter_var(&name))?; }
        }

        // The parent must be a constructor before its prototype is read.
        let class_reg = self.reg();
        let inherits = !matches!(class.superclass.as_deref(), None | Some(Expr::Null));
        let bases = if inherits { vec![parent] } else { vec![] };
        self.emit(Op::NewClass { dst: class_reg, name: Const::text(shown), bases, members: None });
        let base = self.reg();
        match class.superclass.as_deref() {
            Some(Expr::Null) => self.constant(base, Const::Null),
            Some(_) => {
                let done = self.b().label();
                self.temporary(|c| {
                    let null = c.reg();
                    c.constant(null, Const::Null);
                    c.b().copy(base, null);
                    c.emit(Op::BranchCompare { op: Compare::Strict, lhs: parent, rhs: null, when: true, to: done });
                    c.b().get_field(base, parent, "prototype");
                    c.emit(Op::BranchCompare { op: Compare::Strict, lhs: base, rhs: null, when: true, to: done });
                    c.when_object(base, done)?;
                    c.throw_new("TypeError", "Class extends value does not have a valid prototype property")
                })?;
                self.b().bind(done);
            }
            None => self.constant(base, Const::Nil),
        }
        let proto = self.reg();
        self.emit(Op::NewObject { dst: proto, kind: OBJECT, proto: base });
        self.declare_value(at, PROTOTYPE, proto)?;
        self.declare_value(at, CLASS, class_reg)?;
        self.declare_value(at, PARENT, parent)?;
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
            self.helper("%metadata", &[parent], metadata);
            self.set_internal(METADATA, metadata)?;
        }

        // The constructor finds a function here that never changes, or that there is none.
        let fields = self.reg();
        if derived && (is_decorated(class) || class.members.iter().any(|m| is_instance_field(m) || needs_brand(m) && !m.is_static)) {
            self.synthetic("%fields", 0, fields, |c| c.define_fields(class, 0))?;
        } else {
            self.constant(fields, Const::Nil);
        }
        self.declare_value(at, FIELDS, fields)?;

        let ctor_reg = self.reg();
        self.function(ctor, Member { name: Some(shown), home: Some(PROTOTYPE), role: Role::Constructor { derived }, class: Some(class) }, ctor_reg)?;
        self.temporary(|c| {
            let key = c.reg();
            c.define(proto, CONSTRUCTOR, key, ctor_reg);
            let unused = c.reg();
            c.constant(key, OWN_CONSTRUCTOR);
            c.emit(Op::library(unused, I::AddOwn, [class_reg, key, ctor_reg]));
            Ok(())
        })?;

        self.members(class, proto, class_reg)?;
        self.stamp(class, true, class_reg)?;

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
        self.strictly(|c| c.statics(class, class_reg))?;
        if is_decorated(class) {
            let metadata = self.internal(METADATA)?;
            self.temporary(|c| {
                let (value, unused) = (c.reg(), c.reg());
                c.load(&metadata, value)?;
                c.helper("%defineMetadata", &[result, value], unused);
                Ok(())
            })?;
            self.run_initializers(CLASS_INITIALIZERS, result)?;
        }
        self.copy_value(dst, result);
        Ok(())
    }

    /// Compile an expression of the class whose scope is open in which `super` is that of the code around it.
    fn outside<T>(&mut self, part: impl FnOnce(&mut Self) -> Res<T>) -> Res<T> {
        let own: Vec<_> = scope::ITS_OWN.iter().filter_map(|&n| self.scopes().last_mut()?.names.remove_entry(n)).collect();
        let made = part(self);
        if let Some(scope) = self.scopes().last_mut() { scope.names.extend(own); }
        made
    }

    /// The methods and accessors, the computed keys and the decorators of the elements that are not
    /// initialized per instance or per class.
    fn members(&mut self, class: &Rc<Class>, proto: Reg, class_reg: Reg) -> Res {
        for (i, m) in class.members.iter().enumerate() {
            if matches!(m.kind, MemberKind::Constructor | MemberKind::StaticBlock) { continue; }
            if let PropKey::Computed(_) = m.key {
                let key = self.strictly(|c| c.outside(|c| c.property_key(&m.key)))?;
                let key = self.key_register(key);
                self.set_internal(&key_name(i), key)?;
                if m.is_static {
                    self.temporary(|c| {
                        let (name, same, ok) = (c.reg(), c.reg(), c.b().label());
                        c.constant(name, "prototype");
                        c.emit(Op::Compare { dst: same, op: Compare::Strict, lhs: key, rhs: name });
                        c.b().branch(same, false, ok);
                        c.throw_new("TypeError", "Classes may not have a static property named 'prototype'")?;
                        c.b().bind(ok);
                        Ok(())
                    })?;
                }
            }
            let target = if m.is_static { class_reg } else { proto };
            // What a class keeps is no property, which would name its function.
            let shown = static_name(&m.key).map(|n| match m.kind {
                MemberKind::Get if private_name(m).is_some() => format!("get {n}"),
                MemberKind::Set if private_name(m).is_some() => format!("set {n}"),
                _ => n,
            });
            let home = Some(Self::class_home(m.is_static));
            match m.kind {
                MemberKind::Method | MemberKind::Get | MemberKind::Set => {
                    let Some(func) = &m.func else { return Err("a method without a body".into()) };
                    let function = self.reg();
                    self.function(func, Member { name: shown.as_deref(), home, role: Role::Plain, class: None }, function)?;
                    let key = self.member_key(i, m)?;
                    if let (PropKey::Computed(_), MemberKind::Method) = (&m.key, m.kind) { self.name_function(function, key); }
                    if !m.decorators.is_empty() {
                        let kind = match m.kind { MemberKind::Get => "getter", MemberKind::Set => "setter", _ => "method" };
                        self.decorate(&m.decorators, function, kind, (key, private_name(m)), m.is_static, function)?;
                    }
                    if let Some(name) = private_name(m) {
                        self.set_internal(&if m.kind == MemberKind::Set { setter_var(name) } else { private_var(name) }, function)?;
                        continue;
                    }
                    self.emit(match m.kind {
                        MemberKind::Method => Op::Define { on: target, key, src: function, enumerable: false },
                        MemberKind::Get => Op::Accessor { on: target, key, function, setter: false, enumerable: false },
                        _ => Op::Accessor { on: target, key, function, setter: true, enumerable: false },
                    });
                }
                MemberKind::Accessor => {
                    let backing = accessor_name(i);
                    let (getter, setter) = (self.reg(), self.reg());
                    let name = shown.as_deref().unwrap_or("");
                    self.synthetic(&format!("get {name}"), 0, getter, |c| {
                        let value = c.reg();
                        c.get_private(0, &backing, value)?;
                        c.b().ret(Args::one(value));
                        Ok(())
                    })?;
                    self.synthetic(&format!("set {name}"), 1, setter, |c| {
                        c.put_private(0, &backing, 1)?;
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
                    if let Some(name) = private_name(m) {
                        self.set_internal(&private_var(name), getter)?;
                        self.set_internal(&setter_var(name), setter)?;
                        continue;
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

    /// Give `on`, the class or an instance, the brand that its private methods and accessors ask for.
    fn stamp(&mut self, class: &Rc<Class>, is_static: bool, on: Reg) -> Res {
        if !class.members.iter().any(|m| needs_brand(m) && m.is_static == is_static) { return Ok(()); }
        self.temporary(|c| {
            let key = c.private_key(if is_static { STATIC_BRAND } else { BRAND })?;
            let (value, unused) = (c.reg(), c.reg());
            c.constant(value, Const::Bool(true));
            c.emit(Op::library(unused, I::AddOwn, [on, key, value]));
            Ok(())
        })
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
            match block {
                Some(f) => self.body(&f.body(), true, &[])?,
                None => self.field_value(i, m, class_reg, class_reg)?,
            }
            self.f().home = home;
            self.scopes().pop();
        }
        Ok(())
    }

    /// Define the field or the backing field of an accessor on `on`. `this` is the receiver of the initializer.
    fn field_value(&mut self, i: usize, m: &ClassMember, on: Reg, this: Reg) -> Res {
        let key = if m.kind == MemberKind::Accessor { self.private_key(&accessor_name(i))? } else { self.member_key(i, m)? };
        let name = static_name(&m.key);
        let value = self.reg();
        match &m.value {
            Some(v) => self.temporary(|c| c.named(v, name.as_deref(), value))?,
            None => self.constant(value, Const::Nil),
        }
        if let (PropKey::Computed(_), Some(v)) = (&m.key, &m.value) {
            if crate::eval::is_anonymous_fn(v) { self.name_function(value, key); }
        }
        if !m.decorators.is_empty() {
            self.apply_transform(i, value, this)?;
        }
        if private_name(m).is_some() || m.kind == MemberKind::Accessor {
            let unused = self.reg();
            self.emit(Op::library(unused, I::AddOwn, [on, key, value]));
        } else {
            self.emit(Op::Define { on, key, src: value, enumerable: true });
        }
        Ok(())
    }

    /// Put the initial value of a decorated field through the functions that its decorators returned.
    fn apply_transform(&mut self, i: usize, value: Reg, this: Reg) -> Res {
        let transforms = self.internal(&transforms_name(i))?;
        let t = self.reg();
        self.load(&transforms, t)?;
        self.helper("%transform", &[t, value, this], value);
        Ok(())
    }

    /// The initializers of instances (`%initializers`) run on `this`, after the fields.
    fn run_initializers(&mut self, list: &str, this: Reg) -> Res {
        let var = self.internal(list)?;
        let (l, unused) = (self.reg(), self.reg());
        self.load(&var, l)?;
        self.helper("%runInitializers", &[l, this], unused);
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
        self.stamp(class, false, this)?;
        for (i, m) in class.members.iter().enumerate() {
            if !is_instance_field(m) { continue; }
            self.field_value(i, m, this, this)?;
        }
        if is_decorated(class) { self.run_initializers(INITIALIZERS, this)?; }
        self.scopes().pop();
        Ok(())
    }

    /// The key of a member: the value of a computed key, that of a private field, or the written name.
    /// Another private member has none.
    fn member_key(&mut self, i: usize, m: &ClassMember) -> Res<Reg> {
        Ok(match &m.key {
            PropKey::Computed(_) => {
                let var = self.internal(&key_name(i))?;
                let r = self.reg();
                self.load(&var, r)?;
                r
            }
            PropKey::Ident(n) if n.starts_with('#') => match self.private(n)? {
                Private::Field => self.private_key(n)?,
                _ => {
                    let none = self.reg();
                    self.constant(none, Const::Nil);
                    none
                }
            },
            other => {
                let key = self.property_key(other)?;
                self.key_register(key)
            }
        })
    }

    /// The key that every object with the private name `name` has, in a new register.
    pub(super) fn private_key(&mut self, name: &str) -> Res<Reg> {
        let var = match self.private(name)? { Private::Field => private_var(name), _ => brand_var(name) };
        let var = self.internal(&var)?;
        let key = self.reg();
        self.load(&var, key)?;
        Ok(key)
    }

    /// Fail unless `on` has the private method or accessor `name`.
    fn check_brand(&mut self, on: Reg, name: &str) -> Res {
        self.temporary(|c| {
            let (key, unused) = (c.private_key(name)?, c.reg());
            c.emit(Op::library(unused, I::GetOwn, [on, key]));
            Ok(())
        })
    }

    /// Read the private member `name` of `on`.
    pub(super) fn get_private(&mut self, on: Reg, name: &str, dst: Reg) -> Res {
        let kind = self.private(name)?;
        if kind == Private::Field {
            return self.temporary(|c| {
                let key = c.private_key(name)?;
                c.emit(Op::library(dst, I::GetOwn, [on, key]));
                Ok(())
            });
        }
        self.check_brand(on, name)?;
        if let Private::Accessor { get: false, .. } = kind {
            return self.throw_new("TypeError", &format!("'{name}' was defined without a getter"));
        }
        let var = self.internal(&private_var(name))?;
        if kind == Private::Method { return self.load(&var, dst); }
        self.temporary(|c| {
            let callee = c.reg();
            c.load(&var, callee)?;
            c.emit(Op::Call { callee, receiver: Some(on), args: Args::none(), results: Results::one(dst) });
            Ok(())
        })
    }

    /// Write the private member `name` of `on`.
    pub(super) fn put_private(&mut self, on: Reg, name: &str, src: Reg) -> Res {
        match self.private(name)? {
            Private::Field => self.temporary(|c| {
                let (key, unused) = (c.private_key(name)?, c.reg());
                c.emit(Op::library(unused, I::SetOwn, [on, key, src]));
                Ok(())
            }),
            Private::Method => self.throw_new("TypeError", &format!("Private method '{name}' is not writable")),
            Private::Accessor { set: false, .. } => {
                self.check_brand(on, name)?;
                self.throw_new("TypeError", &format!("'{name}' was defined without a setter"))
            }
            Private::Accessor { .. } => {
                self.check_brand(on, name)?;
                let var = self.internal(&setter_var(name))?;
                self.temporary(|c| {
                    let callee = c.reg();
                    c.load(&var, callee)?;
                    c.emit(Op::Call { callee, receiver: Some(on), args: Args::one(src), results: Results::NONE });
                    Ok(())
                })
            }
        }
    }

    /// Continue at `to` when `value` is an object.
    pub(super) fn when_object(&mut self, value: Reg, to: Label) -> Res {
        let no = self.b().label();
        self.temporary(|c| {
            let (name, other) = (c.reg(), c.reg());
            c.emit(Op::BranchNil { test: value, when: true, empty: true, to: no });
            c.emit(Op::library(name, I::TypeName, [value]));
            // An object can say it is undefined.
            for kind in ["object", "function", "undefined"] {
                c.constant(other, kind);
                c.emit(Op::BranchCompare { op: Compare::Strict, lhs: name, rhs: other, when: true, to });
            }
            Ok(())
        })?;
        self.b().bind(no);
        Ok(())
    }

    /// Fail unless `value` is an object.
    pub(super) fn check_object(&mut self, value: Reg) -> Res {
        let ok = self.b().label();
        self.when_object(value, ok)?;
        self.b().fail(TYPE);
        self.b().bind(ok);
        Ok(())
    }

    /// Name the function a definition made, which has no name yet, after the key it is defined with.
    pub(super) fn name_function(&mut self, function: Reg, key: Reg) { self.emit(Op::library(function, I::NameFunction, [function, key])); }

    /// The decorators of an element, applied to `value` in `dst`. `named` is the key of the element, and the
    /// way a private name is written.
    fn decorate(&mut self, decorators: &[Expr], value: Reg, kind: &str, named: (Reg, Option<&str>), is_static: bool, dst: Reg) -> Res {
        let list = self.reg();
        self.outside(|c| c.decorator_list(decorators, list))?;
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
        let access = self.reg();
        self.constant(access, Const::Nil);
        if let Some(name) = hidden { self.access(name, access)?; }
        self.helper("%decorate", &[list, value, kind_r, key, hidden_r, static_r, init, metadata, access], dst);
        Ok(())
    }

    /// An object with the functions that read and write the private member `name` of what they are given.
    fn access(&mut self, name: &str, dst: Reg) -> Res {
        self.temporary(|c| {
            let function = c.reg();
            c.emit(Op::New { dst, kind: OBJECT, items: vec![] });
            c.synthetic("get", 1, function, |c| {
                let value = c.reg();
                c.get_private(1, name, value)?;
                c.b().ret(Args::one(value));
                Ok(())
            })?;
            c.b().set_field(dst, "get", function);
            c.synthetic("set", 2, function, |c| {
                c.put_private(1, name, 2)?;
                c.b().ret(Args::none());
                Ok(())
            })?;
            c.b().set_field(dst, "set", function);
            Ok(())
        })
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
        // A list only where the initializer of the parent does not take the arguments as they are.
        let direct = args.len() <= super::expr::RUN && args.iter().all(|a| matches!(a, ArrayElem::Item(_)));
        let given = match args {
            args if direct => Given::Values(self.items(args)?),
            [ArrayElem::Spread(Expr::Ident(n))] if n.as_ref() == PASSED => {
                // Nothing else sees this list, whatever way to iterate one the program has.
                let var = self.internal(PASSED)?;
                self.load(&var, list)?;
                Given::Parts(vec![Part::All(list)])
            }
            args => Given::Parts(self.parts(args)?),
        };
        let receiver = self.internal(RECEIVER)?;
        self.load(&receiver, obj)?;
        let constructed = self.internal(NEW_TARGET)?;
        self.load(&constructed, target)?;
        let this = self.internal(THIS)?;
        let (current, hole, unset) = (self.reg(), self.reg(), self.reg());
        self.load_unset(&this, current)?;
        self.constant(hole, Const::Hole);
        self.emit(Op::Compare { dst: unset, op: Compare::Same, lhs: current, rhs: hole });
        let (native, bound) = (self.b().label(), self.b().label());
        let (ran, other) = (self.reg(), self.b().label());
        let (class, member, object) = (parent_reg, Const::text(OWN_CONSTRUCTOR), obj);
        self.b().branch(unset, false, other);
        self.emit(match given.clone() {
            Given::Values(args) => Op::Initialize { ran, class, member, object, target, args },
            Given::Parts(parts) => Op::InitializeList { ran, class, member, object, target, parts },
        });
        self.b().branch(ran, true, bound);
        self.b().bind(other);
        match given {
            Given::Values(items) => self.emit(Op::New { dst: list, kind: LIST, items }),
            Given::Parts(parts) if parts == [Part::All(list)] => {}
            Given::Parts(parts) => self.emit(Op::NewList { dst: list, parts }),
        }
        self.temporary(|c| {
            let (key, has, end) = (c.reg(), c.reg(), c.b().label());
            c.constant(init, Const::Nil);
            c.constant(key, OWN_CONSTRUCTOR);
            c.emit(Op::library(has, I::HasOwn, [parent_reg, key]));
            c.b().branch(has, false, end);
            c.emit(Op::library(init, I::GetOwn, [parent_reg, key]));
            c.b().bind(end);
            Ok(())
        })?;
        // The parent makes an object of its own when there is one already, for nothing.
        self.b().branch(unset, false, native);
        self.b().branch_nil(init, true, native);
        let res = self.reg();
        self.emit(Op::library(res, I::ConstructorCall, [init, obj, list, target]));
        self.b().branch_nil(res, true, bound);
        self.b().copy(obj, res);
        self.b().jump(bound);
        self.b().bind(native);
        self.emit(Op::library(obj, I::ConstructList, [parent_reg, list, target]));
        self.b().bind(bound);

        if !matches!(this.place, Place::Reg(_)) {
            // A closure that the parent called may have set it.
            self.load_unset(&this, current)?;
            self.emit(Op::Compare { dst: unset, op: Compare::Same, lhs: current, rhs: hole });
        }
        let ok = self.b().label();
        self.b().branch(unset, true, ok);
        self.throw_new("ReferenceError", "Super constructor may only be called once")?;
        self.b().bind(ok);
        self.store(&this, obj)?;

        let fields = self.internal(FIELDS)?;
        let (callee, unused) = (self.reg(), self.reg());
        self.load(&fields, callee)?;
        let none = self.b().label();
        self.b().branch_nil(callee, true, none);
        self.emit(Op::Call { callee, receiver: Some(obj), args: Args::none(), results: Results::one(unused) });
        self.b().bind(none);
        if let Some(dst) = dst { self.b().copy(dst, obj); }
        Ok(())
    }

    /// The end of a derived constructor, where every return meets: `result` is what it returns. An
    /// object replaces the receiver, undefined keeps it, and anything else is an error. The receiver must be set by now.
    pub fn complete_derived(&mut self, result: Reg) -> Res {
        let (use_this, ok) = (self.b().label(), self.b().label());
        self.b().branch_nil(result, true, use_this);
        self.check_object(result)?;
        self.b().jump(ok);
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
}
