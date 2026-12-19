//! What scripts can refer to without declaring it: the language's own types and functions, and
//! everything the embedder binds. The runtime owns one [`Env`]; the compiler reads it.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use lumen_bind::signature::{self, Enumeration};
use lumen_bind::{ClassDesc, FnDesc, Host, Mode, Role, Ty};

use crate::ast::ParamMode;
use crate::bind::Pas;
use crate::types::{EnumType, IntTy, RealTy, RecordType, Sig, SigParam, Type, TypeRef};
use crate::value::Value;

/// Functions the compiler expands itself (their types depend on the argument, or they need no
/// call). Names are in [`Builtin::ALL`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Builtin {
    Length,
    SetLength,
    Low,
    High,
    Inc,
    Dec,
    Ord,
    Chr,
    Succ,
    Pred,
    Include,
    Exclude,
    SizeOf,
    Assigned,
    /// Of a string (a function of `system` does it) or an array.
    Copy,
    Break,
    Continue,
}

impl Builtin {
    pub const ALL: &'static [(&'static str, Builtin)] = &[
        ("length", Builtin::Length),
        ("getarraylength", Builtin::Length),
        ("setlength", Builtin::SetLength),
        ("setarraylength", Builtin::SetLength),
        ("low", Builtin::Low),
        ("high", Builtin::High),
        ("inc", Builtin::Inc),
        ("dec", Builtin::Dec),
        ("ord", Builtin::Ord),
        ("chr", Builtin::Chr),
        ("succ", Builtin::Succ),
        ("pred", Builtin::Pred),
        ("include", Builtin::Include),
        ("exclude", Builtin::Exclude),
        ("sizeof", Builtin::SizeOf),
        ("assigned", Builtin::Assigned),
        ("copy", Builtin::Copy),
        ("break", Builtin::Break),
        ("continue", Builtin::Continue),
    ];
}

/// A host function or a member of a host class.
#[derive(Debug)]
pub struct HostProc {
    pub name: Rc<str>,
    /// Without the receiver.
    pub sig: Sig,
    /// More arguments than `sig` names are passed on as variants.
    pub varargs: bool,
    /// The function value; a member takes its receiver as the first argument.
    pub func: Value,
}

#[derive(Debug, Default)]
pub struct Property {
    pub get: Option<Rc<HostProc>>,
    /// Its last parameter is the new value.
    pub set: Option<Rc<HostProc>>,
}

impl Property {
    /// How many indices it takes.
    pub fn indices(&self) -> usize {
        match (&self.get, &self.set) {
            (Some(g), _) => g.sig.params.len(),
            (None, Some(s)) => s.sig.params.len().saturating_sub(1),
            (None, None) => 0,
        }
    }
    /// The type of the value.
    pub fn ty(&self) -> Option<TypeRef> {
        match (&self.get, &self.set) {
            (Some(g), _) => g.sig.ret.clone(),
            (None, Some(s)) => s.sig.params.last().and_then(|p| p.ty.clone()),
            (None, None) => None,
        }
    }
}

#[derive(Debug)]
pub enum Member {
    Method(Rc<HostProc>),
    /// Called on the class: `TName.Create(..)`.
    Static(Rc<HostProc>),
    Property(Property),
    Const(TypeRef, Value),
}

/// A class or interface of the host.
#[derive(Debug, Default)]
pub struct ClassType {
    pub name: Rc<str>,
    pub base: Option<u32>,
    /// By lower-case name.
    pub members: HashMap<String, Member>,
    /// The property `object[index]` stands for (lower-case name).
    pub default_property: Option<String>,
    /// Its members are known; a class only named in a signature has none yet.
    pub complete: bool,
}

#[derive(Debug)]
pub enum Symbol {
    Type(TypeRef),
    Const(TypeRef, Value),
    Proc(Rc<HostProc>),
    /// A variable in a global slot of the runtime.
    Var(TypeRef, u32),
    Builtin(Builtin),
}

pub struct Env {
    /// By lower-case name.
    pub symbols: HashMap<String, Symbol>,
    pub classes: Vec<ClassType>,
    /// Events by lower-case name: a script procedure of that name must have this signature.
    pub events: HashMap<String, (Rc<str>, Sig)>,
    /// Units a `uses` clause may name without a source (lower case).
    pub units: HashSet<String>,
    /// Host functions named like a type, by lower-case name: a call of the type's name runs them
    /// (`Vec3(1, 2, 3)`), and the name stays the type's.
    pub constructors: HashMap<String, Rc<HostProc>>,
    class_ids: HashMap<String, u32>,
    /// Classes by their Rust names, as signatures name them.
    class_names: HashMap<String, u32>,
}

impl Default for Env {
    fn default() -> Self {
        Env::new()
    }
}

impl Env {
    /// The language's own types and compiler-expanded functions; `system` adds the rest.
    pub fn new() -> Env {
        let mut e = Env {
            symbols: HashMap::new(),
            classes: Vec::new(),
            events: HashMap::new(),
            units: HashSet::new(),
            class_ids: HashMap::new(),
            class_names: HashMap::new(),
            constructors: HashMap::new(),
        };
        let int = |t| Type::Int(t);
        let real = |t| Type::Real(t);
        for (name, ty) in [
            ("Byte", int(IntTy::U8)),
            ("ShortInt", int(IntTy::I8)),
            ("Word", int(IntTy::U16)),
            ("SmallInt", int(IntTy::I16)),
            ("Integer", int(IntTy::I32)),
            ("LongInt", int(IntTy::I32)),
            ("Cardinal", int(IntTy::U32)),
            ("LongWord", int(IntTy::U32)),
            ("Int64", int(IntTy::I64)),
            ("UInt64", int(IntTy::U64)),
            ("NativeInt", int(IntTy::I64)),
            ("NativeUInt", int(IntTy::U64)),
            ("Single", real(RealTy::Single)),
            ("Double", real(RealTy::Double)),
            ("Extended", real(RealTy::Double)),
            ("Real", real(RealTy::Double)),
            ("Currency", real(RealTy::Currency)),
            ("TDateTime", real(RealTy::Double)),
            ("Boolean", Type::Bool),
            ("ByteBool", Type::Bool),
            ("WordBool", Type::Bool),
            ("LongBool", Type::Bool),
            ("Char", Type::Char),
            ("AnsiChar", Type::Char),
            ("WideChar", Type::Char),
            ("String", Type::Str),
            ("AnsiString", Type::Str),
            ("WideString", Type::Str),
            ("UnicodeString", Type::Str),
            ("NativeString", Type::Str),
            ("AnyString", Type::Str),
            ("PChar", Type::Str),
            ("PAnsiChar", Type::Str),
            ("Variant", Type::Variant),
            ("OleVariant", Type::Variant),
        ] {
            e.add_type(name, Rc::new(ty));
        }
        let variants = Rc::new(Type::Array(Rc::new(Type::Variant)));
        e.add_type("TVariantArray", variants);
        e.add_const("True", Rc::new(Type::Bool), Value::Bool(true));
        e.add_const("False", Rc::new(Type::Bool), Value::Bool(false));
        for (name, b) in Builtin::ALL {
            e.symbols.insert((*name).into(), Symbol::Builtin(*b));
        }
        e
    }

    pub fn get(&self, name: &str) -> Option<&Symbol> {
        self.symbols.get(&name.to_ascii_lowercase())
    }

    pub fn add_type(&mut self, name: &str, ty: TypeRef) {
        self.symbols.insert(name.to_ascii_lowercase(), Symbol::Type(ty));
    }

    pub fn add_const(&mut self, name: &str, ty: TypeRef, v: Value) {
        self.symbols.insert(name.to_ascii_lowercase(), Symbol::Const(ty, v));
    }

    pub fn type_named(&self, name: &str) -> Option<TypeRef> {
        match self.get(name) {
            Some(Symbol::Type(t)) => Some(t.clone()),
            _ => None,
        }
    }

    /// An enumeration with its values as constants.
    pub fn add_enum(&mut self, name: &str, values: &[(&str, i64)]) -> TypeRef {
        let values: Vec<(Rc<str>, i64)> = values.iter().map(|(n, o)| (Rc::from(*n), *o)).collect();
        let ty = Rc::new(Type::Enum(Rc::new(EnumType { name: name.into(), values: values.clone() })));
        self.add_type(name, ty.clone());
        for (n, o) in values {
            self.add_const(&n, ty.clone(), Value::Int(o));
        }
        ty
    }

    /// Declare host procedure `p` under its name. A procedure named like a type leaves the name to
    /// the type, and a call of the type's name runs it.
    pub fn add_proc(&mut self, p: Rc<HostProc>) {
        let key = p.name.to_ascii_lowercase();
        if matches!(self.symbols.get(&key), Some(Symbol::Type(_))) {
            self.constructors.insert(key, p);
        } else {
            self.symbols.insert(key, Symbol::Proc(p));
        }
    }

    /// The host procedure a call of type `ty`, named `key` (lower case), runs: none when a script
    /// declared the type.
    pub fn constructor(&self, key: &str, ty: &TypeRef) -> Option<Rc<HostProc>> {
        match self.symbols.get(key) {
            Some(Symbol::Type(t)) if Rc::ptr_eq(t, ty) => self.constructors.get(key).cloned(),
            _ => None,
        }
    }

    fn enum_of(&mut self, d: &Enumeration) -> TypeRef {
        let name = d.name_for(Pas::NAME);
        if let Some(t) = self.type_named(name) {
            return t;
        }
        let values: Vec<(&str, i64)> = d.values.iter().map(|(n, o)| (n.as_str(), i64::from(*o))).collect();
        self.add_enum(name, &values)
    }

    /// The class a signature names by its Rust name; a class no descriptor declared is declared
    /// without base or members.
    fn class_named(&mut self, rust_name: &str) -> u32 {
        if let Some(id) = self.class_names.get(rust_name) {
            return *id;
        }
        let key = rust_name.to_ascii_lowercase();
        let id = match self.class_ids.get(&key) {
            Some(id) => *id,
            None => {
                let id = self.classes.len() as u32;
                self.classes.push(ClassType { name: rust_name.into(), ..ClassType::default() });
                self.class_ids.insert(key, id);
                self.add_type(rust_name, Rc::new(Type::Class(id)));
                id
            }
        };
        self.class_names.insert(rust_name.into(), id);
        id
    }

    /// The class with this name, declared without members when it is new.
    pub fn class_id(&mut self, d: &'static ClassDesc) -> u32 {
        let name = d.name_for(Pas::NAME);
        let key = name.to_ascii_lowercase();
        if let Some(id) = self.class_ids.get(&key) {
            let id = *id;
            self.class_names.entry(d.name.into()).or_insert(id);
            return id;
        }
        let base = d.base.map(|b| self.class_id(b));
        let id = self.classes.len() as u32;
        self.classes.push(ClassType { name: name.into(), base, ..ClassType::default() });
        self.class_names.insert(d.name.into(), id);
        self.class_ids.insert(key, id);
        self.add_type(name, Rc::new(Type::Class(id)));
        id
    }

    /// Whether class `c` is `base` or extends it. Every class extends `TObject`.
    pub fn extends(&self, mut c: u32, base: u32) -> bool {
        loop {
            if c == base {
                return true;
            }
            match self.classes[c as usize].base {
                Some(b) => c = b,
                None => return self.classes[base as usize].name.eq_ignore_ascii_case("TObject"),
            }
        }
    }

    /// A member of class `c` or of the classes it extends.
    pub fn member(&self, mut c: u32, name: &str) -> Option<&Member> {
        let key = name.to_ascii_lowercase();
        loop {
            let k = &self.classes[c as usize];
            if let Some(m) = k.members.get(&key) {
                return Some(m);
            }
            c = k.base?;
        }
    }

    /// The default property of class `c`, its own or inherited.
    pub fn default_property(&self, mut c: u32) -> Option<&Property> {
        loop {
            let k = &self.classes[c as usize];
            if let Some(Member::Property(p)) = k.default_property.as_ref().and_then(|n| k.members.get(n)) {
                return Some(p);
            }
            c = k.base?;
        }
    }

    /// The Pascal type of a bound type, declaring the enumerations, records and classes it
    /// names. `None` for nothing (`()`).
    pub fn type_of(&mut self, ty: &Ty) -> Option<TypeRef> {
        self.declare_classes(ty);
        self.declared_type(&signature::Type::of(ty))
    }

    /// Declare the classes `ty` names, with their bases.
    fn declare_classes(&mut self, ty: &Ty) {
        match *ty {
            Ty::Class(d) => {
                self.class_id(d);
            }
            Ty::Option(t) | Ty::List(t) => self.declare_classes(t),
            Ty::Tuple(ts) => ts.iter().for_each(|t| self.declare_classes(t)),
            Ty::Record(d) => d.fields.iter().for_each(|f| self.declare_classes(&(f.ty)())),
            _ => {}
        }
    }

    /// The Pascal type of a type a signature names, declaring the enumerations and records it
    /// names. `None` for nothing (`()`).
    pub fn declared_type(&mut self, ty: &signature::Type) -> Option<TypeRef> {
        use signature::Type as T;
        Some(Rc::new(match ty {
            T::Void => return None,
            T::Any => Type::Variant,
            T::Bool => Type::Bool,
            T::Int(k) => Type::Int(match (k.bits, k.signed) {
                (8, false) => IntTy::U8,
                (8, true) => IntTy::I8,
                (16, false) => IntTy::U16,
                (16, true) => IntTy::I16,
                (32, false) => IntTy::U32,
                (32, true) => IntTy::I32,
                (_, false) => IntTy::U64,
                (_, true) => IntTy::I64,
            }),
            T::Index => Type::Int(IntTy::I32),
            T::BigInt => Type::Int(IntTy::I64),
            T::Float(32) => Type::Real(RealTy::Single),
            T::Float(_) => Type::Real(RealTy::Double),
            T::Char => Type::Char,
            T::Str | T::Bytes => Type::Str,
            T::Option(t) => match self.declared_type(t).as_deref() {
                Some(Type::Class(c)) => Type::Class(*c),
                _ => Type::Variant,
            },
            T::List(t) => Type::Array(self.declared_type(t).unwrap_or_else(|| Rc::new(Type::Variant))),
            T::Tuple(_) => Type::Array(Rc::new(Type::Variant)),
            T::Class(name) => Type::Class(self.class_named(name)),
            T::Enum(e) => return Some(self.enum_of(e)),
            T::Set(e) => Type::Set(self.enum_of(e)),
            T::Record(r) => {
                let name = r.name_for(Pas::NAME);
                if let Some(t) = self.type_named(name) {
                    return Some(t);
                }
                let fields = r
                    .fields
                    .iter()
                    .map(|f| (Rc::from(pascal_name(&f.snake)), self.declared_type(&f.ty).unwrap_or_else(|| Rc::new(Type::Variant))))
                    .collect();
                let t = Rc::new(Type::Record(Rc::new(RecordType { name: name.into(), fields })));
                self.add_type(name, t.clone());
                return Some(t);
            }
        }))
    }

    /// A parameter of a bound function.
    fn param_of(&mut self, name: &str, mode: Mode, optional: bool, ty: &signature::Type) -> SigParam {
        // `Option<T>` that may be left out takes a `T` when it is passed.
        let ty = match (ty, optional) {
            (signature::Type::Option(t), true) => &**t,
            _ => ty,
        };
        SigParam {
            name: pascal_name(name).into(),
            mode: match mode {
                Mode::Value => ParamMode::Const,
                Mode::Var => ParamMode::Var,
                Mode::Out => ParamMode::Out,
            },
            ty: self.declared_type(ty),
            optional: optional && mode == Mode::Value,
        }
    }

    /// The signature of a function of a native module, as its signatures say.
    pub fn declared_sig(&mut self, f: &signature::Function) -> Sig {
        let params = f.named().map(|p| self.param_of(&p.name, p.mode, p.optional(), &p.ty)).collect();
        Sig { params, ret: self.declared_type(&f.ret) }
    }

    /// The signature of a bound function, without its receiver.
    pub fn sig_of(&mut self, d: &'static FnDesc) -> Sig {
        let params = d
            .named()
            .map(|p| {
                let ty = (p.ty)();
                self.declare_classes(&ty);
                self.param_of(p.name, p.mode, p.optional(), &signature::Type::of(&ty))
            })
            .collect();
        let ret = match d.role {
            Role::Constructor => d.class().map(|c| Rc::new(Type::Class(self.class_id(c)))),
            _ => self.type_of(&(d.ret)()),
        };
        Sig { params, ret }
    }

    /// `ty` as it is written in a script.
    pub fn type_name(&self, ty: &Type) -> String {
        match ty {
            Type::Bool => "Boolean".into(),
            Type::Int(t) => match t {
                IntTy::U8 => "Byte",
                IntTy::I8 => "ShortInt",
                IntTy::U16 => "Word",
                IntTy::I16 => "SmallInt",
                IntTy::U32 => "Cardinal",
                IntTy::I32 => "Integer",
                IntTy::I64 => "Int64",
                IntTy::U64 => "UInt64",
            }
            .into(),
            Type::Real(RealTy::Single) => "Single".into(),
            Type::Real(RealTy::Double) => "Double".into(),
            Type::Real(RealTy::Currency) => "Currency".into(),
            Type::Char => "Char".into(),
            Type::Str => "String".into(),
            Type::Variant => "Variant".into(),
            Type::Enum(e) => if e.name.is_empty() { "enumeration".into() } else { e.name.to_string() },
            Type::Record(r) => if r.name.is_empty() { "record".into() } else { r.name.to_string() },
            Type::Set(t) => format!("set of {}", self.type_name(t)),
            Type::Array(t) => format!("array of {}", self.type_name(t)),
            Type::ConstArray => "array of const".into(),
            Type::StaticArray { lo, hi, elem } => format!("array[{lo}..{hi}] of {}", self.type_name(elem)),
            Type::Class(c) => self.classes[*c as usize].name.to_string(),
            Type::Proc(s) => self.sig_text("", s),
            Type::Nil => "nil".into(),
        }
    }

    /// `procedure Name(var A: T; B: U)`.
    pub fn sig_text(&self, name: &str, s: &Sig) -> String {
        let params: Vec<String> = s
            .params
            .iter()
            .map(|p| {
                let mode = match p.mode {
                    ParamMode::Var => "var ",
                    ParamMode::Out => "out ",
                    ParamMode::Value | ParamMode::Const => "",
                };
                match &p.ty {
                    Some(t) => format!("{mode}{}: {}", p.name, self.type_name(t)),
                    None => format!("{mode}{}", p.name),
                }
            })
            .collect();
        let mut out = if s.ret.is_some() { "function" } else { "procedure" }.to_string();
        if !name.is_empty() {
            out += &format!(" {name}");
        }
        if !params.is_empty() {
            out += &format!("({})", params.join("; "));
        }
        if let Some(t) = &s.ret {
            out += &format!(": {}", self.type_name(t));
        }
        out
    }
}

/// `str_to_int` -> `StrToInt`.
pub fn pascal_name(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut up = true;
    for c in s.chars() {
        if c == '_' {
            up = true;
        } else if up {
            out.extend(c.to_uppercase());
            up = false;
        } else {
            out.push(c);
        }
    }
    out
}
