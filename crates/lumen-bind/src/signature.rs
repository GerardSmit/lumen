//! The signatures of a `#[module]` as text: the functions a host may call, with their parameters
//! and results, the module's constants, and the records and enumerations they name. A build that
//! links the module writes them ([`of`]); a compiler reads them ([`Module::parse`]) to resolve a
//! language's names and check its calls before the module exists, as the descriptors do for an
//! interpreter that installs it.
//!
//! The text is JSON:
//!
//! ```text
//! {"module": "vecmath",
//!  "types": [{"record": "Vec3", "fields": [{"name": "x", "camel": "x", "type": "f64"}, ...]}],
//!  "functions": [{"name": "add", "params": [{"name": "a", "type": {"record": "Vec3"}}, ...],
//!                 "result": {"record": "Vec3"}}, ...],
//!  "constants": [{"name": "LIMIT", "type": "u8"}]}
//! ```
//!
//! A type is a string for a scalar (`any`, `void`, `bool`, `i8` to `i128`, `u8` to `u128`, `isize`,
//! `usize`, `f32`, `f64`, `bigint`, `char`, `str`, `bytes`, `index`) or an object of one member:
//! `{"option": T}`, `{"list": T}`, `{"tuple": [T, ...]}`, `{"class": NAME}`, and `{"record": NAME}`,
//! `{"enum": NAME}` or `{"set": NAME}` naming an entry of `types` that comes before it. A
//! declaration keeps its `explicit` name, its `renames` (`{"host": "name"}`) and a function its
//! `only`, `skip` and `body` (`#[op(inline)]`), so each host derives its own names and exposure from them. A parameter
//! has a `kind` (`positional` when absent, `keyword`, `keyword-only`, `varargs`, `varkw`), a `mode`
//! (`value` when absent, `var`, `out`) and the `default` it was declared with when it is optional.

use alloc::{boxed::Box, format, rc::Rc, string::String, vec, vec::Vec};

use lumen_common::json::{self, Value as Json};
use lumen_common::native::body::Body;

use crate::desc::{exposed, fixed, ParamKind, Role};
use crate::host::{Host, IntKind, Module as Declared, ModuleItems};
use crate::types::{EnumDesc, Mode, RecordDesc, Ty};

/// The static type of a parameter, a result, a record field or a constant.
#[derive(Clone, Debug, PartialEq)]
pub enum Type {
    Any,
    Void,
    Bool,
    Int(IntKind),
    /// `32` or `64`.
    Float(u8),
    BigInt,
    Char,
    Str,
    Bytes,
    Index,
    Option(Box<Type>),
    List(Box<Type>),
    Tuple(Vec<Type>),
    /// A `#[class]`, by its Rust name.
    Class(String),
    Enum(Rc<Enumeration>),
    Set(Rc<Enumeration>),
    Record(Rc<Record>),
}

/// A `#[record]`: its fields in declaration order.
#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    pub name: String,
    pub explicit: Option<String>,
    pub renames: Vec<(String, String)>,
    pub fields: Vec<RecordField>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RecordField {
    /// The name snake_case hosts use.
    pub snake: String,
    /// The name camelCase hosts use.
    pub camel: String,
    pub ty: Type,
}

/// An `#[enumeration]`: the shown name and ordinal of each value.
#[derive(Clone, Debug, PartialEq)]
pub struct Enumeration {
    pub name: String,
    pub explicit: Option<String>,
    pub renames: Vec<(String, String)>,
    pub values: Vec<(String, u8)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Param {
    pub name: String,
    pub kind: ParamKind,
    /// The default as written; absent for a required parameter.
    pub default: Option<String>,
    pub mode: Mode,
    /// The static type (of `T` for a `Var<T>` / `Out<T>`).
    pub ty: Type,
}

/// A free function (`#[op]`) of the module.
#[derive(Clone, Debug, PartialEq)]
pub struct Function {
    /// The Rust name.
    pub name: String,
    pub explicit: Option<String>,
    pub renames: Vec<(String, String)>,
    pub only: Vec<String>,
    pub skip: Vec<String>,
    pub params: Vec<Param>,
    pub ret: Type,
    /// Its steps, for a compiler that puts them in place of a call.
    pub body: Option<Body>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Constant {
    pub name: String,
    pub ty: Type,
}

/// What a `#[module]` declares, as its signatures say.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Module {
    /// The Rust name.
    pub name: String,
    pub explicit: Option<String>,
    pub renames: Vec<(String, String)>,
    /// The records and enumerations the module declares or its functions name, each after the
    /// ones it names.
    pub types: Vec<Type>,
    pub functions: Vec<Function>,
    pub constants: Vec<Constant>,
}

/// The signatures of what `M` declares to host `H`, as text.
pub fn of<H: Host, M: Declared<H>>() -> String {
    Module::of::<H, M>().to_json()
}

impl Param {
    pub fn optional(&self) -> bool {
        self.default.is_some()
    }

    pub fn named(&self) -> bool {
        !matches!(self.kind, ParamKind::VarArgs | ParamKind::VarKw)
    }
}

impl Function {
    pub fn exposed_to(&self, host: &str) -> bool {
        exposed(&self.only[..], &self.skip[..], host)
    }

    /// The name a host must use when it does not derive one (`rename` for this host, else
    /// `name = ".."`).
    pub fn fixed_name(&self, host: &str) -> Option<&str> {
        fixed(&self.renames[..], self.explicit.as_deref(), host)
    }

    /// The name the module object holds the function under for `host`.
    pub fn member(&self, host: &str) -> &str {
        self.fixed_name(host).unwrap_or(&self.name)
    }

    /// Named parameters (not `*args` / `**kwargs`), in order.
    pub fn named(&self) -> impl Iterator<Item = &Param> {
        self.params.iter().filter(|p| p.named())
    }

    pub fn has_varargs(&self) -> bool {
        self.params.iter().any(|p| p.kind == ParamKind::VarArgs)
    }
}

impl Record {
    pub fn name_for(&self, host: &str) -> &str {
        fixed(&self.renames[..], self.explicit.as_deref(), host).unwrap_or(&self.name)
    }
}

impl Enumeration {
    pub fn name_for(&self, host: &str) -> &str {
        fixed(&self.renames[..], self.explicit.as_deref(), host).unwrap_or(&self.name)
    }
}

impl Type {
    /// The type a descriptor holds, with the records and enumerations it names.
    pub fn of(ty: &Ty) -> Type {
        Collect::default().of(ty)
    }
}

impl Module {
    /// What `M` declares to host `H`: the free functions `H` sees, with the exposure lists every
    /// host applies itself, the constants, and the records and enumerations either names.
    pub fn of<H: Host, M: Declared<H>>() -> Module {
        let items = ModuleItems::<H>::of::<M>();
        let mut types = Collect::default();
        let mut functions = Vec::new();
        for f in items.functions.iter().map(|f| f.desc).filter(|d| d.role == Role::Function) {
            let params = f
                .params
                .iter()
                .map(|p| Param {
                    name: p.name.into(),
                    kind: p.kind,
                    default: p.default.map(Into::into),
                    mode: p.mode,
                    ty: types.of(&(p.ty)()),
                })
                .collect();
            functions.push(Function {
                name: f.name.into(),
                explicit: f.explicit.map(Into::into),
                renames: pairs(f.renames),
                only: f.only.iter().map(|&h| h.into()).collect(),
                skip: f.skip.iter().map(|&h| h.into()).collect(),
                params,
                ret: types.of(&(f.ret)()),
                body: f.body.and_then(Body::parse),
            });
        }
        let constants = items.constants.iter().map(|k| Constant { name: k.name.into(), ty: types.of(&(k.ty)()) }).collect();
        for t in &items.types {
            types.of(t);
        }
        let d = M::DESC;
        Module { name: d.name.into(), explicit: d.explicit.map(Into::into), renames: pairs(d.renames), types: types.0, functions, constants }
    }

    /// The name of the module for a host: `rename` for it, `name = ".."`, or the Rust name.
    pub fn name_for(&self, host: &str) -> &str {
        fixed(&self.renames[..], self.explicit.as_deref(), host).unwrap_or(&self.name)
    }

    /// The function `host` calls `member`, when the module has one it exposes to `host`.
    pub fn function(&self, host: &str, member: &str) -> Option<&Function> {
        self.functions.iter().find(|f| f.exposed_to(host) && f.member(host) == member)
    }

    /// The signatures as text.
    pub fn to_json(&self) -> String {
        let mut o = vec![("module".into(), Json::Str(self.name.clone()))];
        names(&mut o, &self.explicit, &self.renames);
        o.push(("types".into(), Json::Arr(self.types.iter().filter_map(declaration_json).collect())));
        o.push(("functions".into(), Json::Arr(self.functions.iter().map(function_json).collect())));
        let constants = self.constants.iter().map(|k| object(vec![("name", Json::Str(k.name.clone())), ("type", type_json(&k.ty))]));
        o.push(("constants".into(), Json::Arr(constants.collect())));
        let mut out = Json::Obj(o).to_text(2);
        out.push('\n');
        out
    }

    /// Read signatures written by [`Module::to_json`].
    pub fn parse(source: &str) -> Result<Module, String> {
        let doc = json::parse(source).map_err(|e| bad(&format!("{e}")))?;
        let mut types = Vec::new();
        for t in list(&doc, "types")? {
            let declared = declaration(t, &types)?;
            types.push(declared);
        }
        let functions = list(&doc, "functions")?.iter().map(|f| function(f, &types)).collect::<Res<_>>()?;
        let constants = list(&doc, "constants")?
            .iter()
            .map(|k| Ok(Constant { name: text(k, "name")?, ty: type_at(k, "type", &types)? }))
            .collect::<Res<_>>()?;
        Ok(Module { name: text(&doc, "module")?, explicit: optional(&doc, "explicit")?, renames: renames(&doc)?, types, functions, constants })
    }

    /// The signatures in `source` of the module a program names `name`, named as `host` names
    /// modules. Signatures of another module are an error.
    pub fn parse_named(name: &str, source: &str, host: &str) -> Result<Module, String> {
        let module = Module::parse(source).map_err(|e| format!("native module {name}: {e}"))?;
        if module.name_for(host) != name {
            return Err(format!("native module {name}: the signatures are those of module {}", module.name_for(host)));
        }
        Ok(module)
    }
}

/// The records and enumerations met so far, each after those it names.
#[derive(Default)]
struct Collect(Vec<Type>);

impl Collect {
    fn of(&mut self, ty: &Ty) -> Type {
        match *ty {
            Ty::Any => Type::Any,
            Ty::Void => Type::Void,
            Ty::Bool => Type::Bool,
            Ty::Int(k) => Type::Int(k),
            Ty::Float(bits) => Type::Float(bits),
            Ty::BigInt => Type::BigInt,
            Ty::Char => Type::Char,
            Ty::Str => Type::Str,
            Ty::Bytes => Type::Bytes,
            Ty::Index => Type::Index,
            Ty::Option(t) => Type::Option(Box::new(self.of(t))),
            Ty::List(t) => Type::List(Box::new(self.of(t))),
            Ty::Tuple(ts) => Type::Tuple(ts.iter().map(|t| self.of(t)).collect()),
            Ty::Class(c) => Type::Class(c.name.into()),
            Ty::Enum(e) => Type::Enum(self.enumeration(e)),
            Ty::Set(e) => Type::Set(self.enumeration(e)),
            Ty::Record(r) => Type::Record(self.record(r)),
        }
    }

    fn enumeration(&mut self, d: &EnumDesc) -> Rc<Enumeration> {
        if let Some(e) = find_enum(&self.0, d.name) {
            return e;
        }
        let values = d.values.iter().map(|&(n, o)| (n.into(), o)).collect();
        let e = Rc::new(Enumeration { name: d.name.into(), explicit: d.explicit.map(Into::into), renames: pairs(d.renames), values });
        self.0.push(Type::Enum(e.clone()));
        e
    }

    fn record(&mut self, d: &RecordDesc) -> Rc<Record> {
        if let Some(r) = find_record(&self.0, d.name) {
            return r;
        }
        let fields = d
            .fields
            .iter()
            .map(|f| RecordField { snake: f.name.snake.into(), camel: f.name.camel.into(), ty: self.of(&(f.ty)()) })
            .collect();
        let r = Rc::new(Record { name: d.name.into(), explicit: d.explicit.map(Into::into), renames: pairs(d.renames), fields });
        self.0.push(Type::Record(r.clone()));
        r
    }
}

fn pairs(renames: &[(&str, &str)]) -> Vec<(String, String)> {
    renames.iter().map(|&(h, n)| (h.into(), n.into())).collect()
}

fn find_record(types: &[Type], name: &str) -> Option<Rc<Record>> {
    types.iter().find_map(|t| match t {
        Type::Record(r) if r.name == name => Some(r.clone()),
        _ => None,
    })
}

fn find_enum(types: &[Type], name: &str) -> Option<Rc<Enumeration>> {
    types.iter().find_map(|t| match t {
        Type::Enum(e) if e.name == name => Some(e.clone()),
        _ => None,
    })
}

// ---- writing ------------------------------------------------------------------------------------

fn object(members: Vec<(&str, Json)>) -> Json {
    Json::Obj(members.into_iter().map(|(k, v)| (k.into(), v)).collect())
}

fn names(o: &mut Vec<(String, Json)>, explicit: &Option<String>, renames: &[(String, String)]) {
    if let Some(e) = explicit {
        o.push(("explicit".into(), Json::Str(e.clone())));
    }
    if !renames.is_empty() {
        o.push(("renames".into(), Json::Obj(renames.iter().map(|(h, n)| (h.clone(), Json::Str(n.clone()))).collect())));
    }
}

fn texts(items: &[String]) -> Json {
    Json::Arr(items.iter().map(|s| Json::Str(s.clone())).collect())
}

fn scalar_name(t: &Type) -> Option<String> {
    Some(match t {
        Type::Any => "any".into(),
        Type::Void => "void".into(),
        Type::Bool => "bool".into(),
        Type::Int(k) if k.size => (if k.signed { "isize" } else { "usize" }).into(),
        Type::Int(k) => format!("{}{}", if k.signed { 'i' } else { 'u' }, k.bits),
        Type::Float(bits) => format!("f{bits}"),
        Type::BigInt => "bigint".into(),
        Type::Char => "char".into(),
        Type::Str => "str".into(),
        Type::Bytes => "bytes".into(),
        Type::Index => "index".into(),
        _ => return None,
    })
}

fn type_json(t: &Type) -> Json {
    if let Some(name) = scalar_name(t) {
        return Json::Str(name);
    }
    let (key, value) = match t {
        Type::Option(t) => ("option", type_json(t)),
        Type::List(t) => ("list", type_json(t)),
        Type::Tuple(ts) => ("tuple", Json::Arr(ts.iter().map(type_json).collect())),
        Type::Class(name) => ("class", Json::Str(name.clone())),
        Type::Enum(e) => ("enum", Json::Str(e.name.clone())),
        Type::Set(e) => ("set", Json::Str(e.name.clone())),
        Type::Record(r) => ("record", Json::Str(r.name.clone())),
        _ => return Json::Str("any".into()),
    };
    object(vec![(key, value)])
}

fn declaration_json(t: &Type) -> Option<Json> {
    let mut o = Vec::new();
    match t {
        Type::Record(r) => {
            o.push(("record".into(), Json::Str(r.name.clone())));
            names(&mut o, &r.explicit, &r.renames);
            let fields = r.fields.iter().map(|f| {
                object(vec![("name", Json::Str(f.snake.clone())), ("camel", Json::Str(f.camel.clone())), ("type", type_json(&f.ty))])
            });
            o.push(("fields".into(), Json::Arr(fields.collect())));
        }
        Type::Enum(e) | Type::Set(e) => {
            o.push(("enum".into(), Json::Str(e.name.clone())));
            names(&mut o, &e.explicit, &e.renames);
            let values = e.values.iter().map(|(n, v)| Json::Arr(vec![Json::Str(n.clone()), Json::Num(f64::from(*v))]));
            o.push(("values".into(), Json::Arr(values.collect())));
        }
        _ => return None,
    }
    Some(Json::Obj(o))
}

fn function_json(f: &Function) -> Json {
    let mut o = vec![("name".into(), Json::Str(f.name.clone()))];
    names(&mut o, &f.explicit, &f.renames);
    if !f.only.is_empty() {
        o.push(("only".into(), texts(&f.only)));
    }
    if !f.skip.is_empty() {
        o.push(("skip".into(), texts(&f.skip)));
    }
    let params = f.params.iter().map(|p| {
        let mut q = vec![("name".into(), Json::Str(p.name.clone()))];
        if p.kind != ParamKind::PosOnly {
            q.push(("kind".into(), Json::Str(kind_name(p.kind).into())));
        }
        if let Some(d) = &p.default {
            q.push(("default".into(), Json::Str(d.clone())));
        }
        if p.mode != Mode::Value {
            q.push(("mode".into(), Json::Str((if p.mode == Mode::Var { "var" } else { "out" }).into())));
        }
        q.push(("type".into(), type_json(&p.ty)));
        Json::Obj(q)
    });
    o.push(("params".into(), Json::Arr(params.collect())));
    o.push(("result".into(), type_json(&f.ret)));
    if let Some(body) = &f.body {
        o.push(("body".into(), Json::Str(body.into())));
    }
    Json::Obj(o)
}

fn kind_name(kind: ParamKind) -> &'static str {
    match kind {
        ParamKind::PosOnly => "positional",
        ParamKind::PosOrKw => "keyword",
        ParamKind::KwOnly => "keyword-only",
        ParamKind::VarArgs => "varargs",
        ParamKind::VarKw => "varkw",
    }
}


// ---- reading ------------------------------------------------------------------------------------

type Res<T> = Result<T, String>;

fn bad(what: &str) -> String {
    format!("bad native module signatures: {what}")
}

fn member<'a>(v: &'a Json, key: &str) -> Option<&'a Json> {
    v.get(key).filter(|v| !matches!(v, Json::Null))
}

fn text(v: &Json, key: &str) -> Res<String> {
    member(v, key).and_then(Json::as_str).map(String::from).ok_or_else(|| bad(&format!("\"{key}\" must be a string")))
}

fn optional(v: &Json, key: &str) -> Res<Option<String>> {
    match member(v, key) {
        None => Ok(None),
        Some(Json::Str(s)) => Ok(Some(s.clone())),
        Some(_) => Err(bad(&format!("\"{key}\" must be a string"))),
    }
}

fn list<'a>(v: &'a Json, key: &str) -> Res<&'a [Json]> {
    match member(v, key) {
        None => Ok(&[]),
        Some(Json::Arr(items)) => Ok(&items[..]),
        Some(_) => Err(bad(&format!("\"{key}\" must be a list"))),
    }
}

fn strings(v: &Json, key: &str) -> Res<Vec<String>> {
    list(v, key)?.iter().map(|s| s.as_str().map(String::from).ok_or_else(|| bad(&format!("\"{key}\" lists strings")))).collect()
}

fn renames(v: &Json) -> Res<Vec<(String, String)>> {
    match member(v, "renames") {
        None => Ok(Vec::new()),
        Some(Json::Obj(m)) => m
            .iter()
            .map(|(h, n)| Ok((h.clone(), n.as_str().ok_or_else(|| bad("\"renames\" maps hosts to strings"))?.into())))
            .collect(),
        Some(_) => Err(bad("\"renames\" must be an object")),
    }
}

fn scalar_of(s: &str) -> Option<Type> {
    Some(match s {
        "any" => Type::Any,
        "void" => Type::Void,
        "bool" => Type::Bool,
        "bigint" => Type::BigInt,
        "char" => Type::Char,
        "str" => Type::Str,
        "bytes" => Type::Bytes,
        "index" => Type::Index,
        "f32" => Type::Float(32),
        "f64" => Type::Float(64),
        "isize" | "usize" => Type::Int(IntKind::new(64, s == "isize", true)),
        _ => {
            let (signed, bits) = match s.strip_prefix('i') {
                Some(bits) => (true, bits),
                None => (false, s.strip_prefix('u')?),
            };
            let bits: u8 = bits.parse().ok().filter(|b| matches!(b, 8 | 16 | 32 | 64 | 128))?;
            Type::Int(IntKind::new(bits, signed, false))
        }
    })
}

fn ty(v: &Json, known: &[Type]) -> Res<Type> {
    if let Json::Str(s) = v {
        return scalar_of(s).ok_or_else(|| bad(&format!("unknown type \"{s}\"")));
    }
    let Json::Obj(m) = v else { return Err(bad("a type must be a string or an object")) };
    let [(key, inner)] = &m[..] else { return Err(bad("a type object has one member")) };
    let named = || inner.as_str().ok_or_else(|| bad(&format!("\"{key}\" must name a declaration")));
    let unknown = |name: &str| bad(&format!("{key} {name} is not declared before it is named"));
    Ok(match key.as_str() {
        "option" => Type::Option(Box::new(ty(inner, known)?)),
        "list" => Type::List(Box::new(ty(inner, known)?)),
        "tuple" => match inner {
            Json::Arr(ts) => Type::Tuple(ts.iter().map(|t| ty(t, known)).collect::<Res<_>>()?),
            _ => return Err(bad("\"tuple\" must list types")),
        },
        "class" => Type::Class(named()?.into()),
        "record" => Type::Record(find_record(known, named()?).ok_or_else(|| unknown(inner.as_str().unwrap_or("")))?),
        "enum" => Type::Enum(find_enum(known, named()?).ok_or_else(|| unknown(inner.as_str().unwrap_or("")))?),
        "set" => Type::Set(find_enum(known, named()?).ok_or_else(|| unknown(inner.as_str().unwrap_or("")))?),
        other => return Err(bad(&format!("unknown type \"{other}\""))),
    })
}

fn type_at(v: &Json, key: &str, known: &[Type]) -> Res<Type> {
    member(v, key).map_or(Ok(Type::Any), |t| ty(t, known))
}

fn declaration(v: &Json, known: &[Type]) -> Res<Type> {
    if member(v, "record").is_some() {
        let fields = list(v, "fields")?
            .iter()
            .map(|f| {
                let snake = text(f, "name")?;
                let camel = optional(f, "camel")?.unwrap_or_else(|| snake.clone());
                Ok(RecordField { snake, camel, ty: type_at(f, "type", known)? })
            })
            .collect::<Res<_>>()?;
        let r = Record { name: text(v, "record")?, explicit: optional(v, "explicit")?, renames: renames(v)?, fields };
        return Ok(Type::Record(Rc::new(r)));
    }
    let values = list(v, "values")?
        .iter()
        .map(|pair| match pair {
            Json::Arr(p) => match &p[..] {
                [Json::Str(n), Json::Num(o)] if f64::from(*o as u8) == *o => Ok((n.clone(), *o as u8)),
                _ => Err(bad("an enumeration value is [name, ordinal]")),
            },
            _ => Err(bad("an enumeration value is [name, ordinal]")),
        })
        .collect::<Res<_>>()?;
    let e = Enumeration { name: text(v, "enum")?, explicit: optional(v, "explicit")?, renames: renames(v)?, values };
    Ok(Type::Enum(Rc::new(e)))
}

fn param(v: &Json, known: &[Type]) -> Res<Param> {
    let kind = match optional(v, "kind")?.as_deref() {
        None | Some("positional") => ParamKind::PosOnly,
        Some("keyword") => ParamKind::PosOrKw,
        Some("keyword-only") => ParamKind::KwOnly,
        Some("varargs") => ParamKind::VarArgs,
        Some("varkw") => ParamKind::VarKw,
        Some(other) => return Err(bad(&format!("unknown parameter kind \"{other}\""))),
    };
    let mode = match optional(v, "mode")?.as_deref() {
        None | Some("value") => Mode::Value,
        Some("var") => Mode::Var,
        Some("out") => Mode::Out,
        Some(other) => return Err(bad(&format!("unknown parameter mode \"{other}\""))),
    };
    Ok(Param { name: text(v, "name")?, kind, default: optional(v, "default")?, mode, ty: type_at(v, "type", known)? })
}

fn function(v: &Json, known: &[Type]) -> Res<Function> {
    Ok(Function {
        name: text(v, "name")?,
        explicit: optional(v, "explicit")?,
        renames: renames(v)?,
        only: strings(v, "only")?,
        skip: strings(v, "skip")?,
        params: list(v, "params")?.iter().map(|p| param(p, known)).collect::<Res<_>>()?,
        ret: type_at(v, "result", known)?,
        body: optional(v, "body")?.as_deref().and_then(Body::parse),
    })
}
