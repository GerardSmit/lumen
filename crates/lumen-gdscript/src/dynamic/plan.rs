//! The class graph of a compiled script as the dynamic tier needs it: every script class with
//! its own members, the prototypes that become functions, and the constants prototypes load that
//! are not plain scalars (they become module globals).

use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

use lumen_vm::aot_abi::dynamic::Intrinsic;
use lumen_vm::bytecode::Proto;
use lumen_vm::heap::Gc;

use crate::class::{class_ref, FieldInfo};
use crate::host::math::{vector2, vector2i, vector3, vector3i, vector4, vector4i, VectorShape};
use crate::host::shape_table::{self, Kind, Shape};
use crate::obj::{payload, CallableObj, Obj, ObjKind};
use crate::runtime::Runtime;
use crate::types::TypeSpec;
use crate::value::{vt, Value};

pub struct ValueType {
    pub name: &'static str,
    pub fields: &'static [&'static str],
    pub int: bool,
    pub shape: Option<&'static Shape>,
}

const fn vector<T: VectorShape>() -> ValueType {
    ValueType { name: T::NAME, fields: T::FIELDS, int: T::INTEGER, shape: None }
}

const fn compound(shape: &'static Shape) -> ValueType {
    ValueType { name: shape.name, fields: shape.names, int: false, shape: Some(shape) }
}

pub const VALUE_TYPES: &[ValueType] = &[
    vector::<vector2::Vector2>(),
    vector::<vector2i::Vector2i>(),
    vector::<vector3::Vector3>(),
    vector::<vector3i::Vector3i>(),
    vector::<vector4::Vector4>(),
    vector::<vector4i::Vector4i>(),
    compound(&shape_table::color::SHAPE),
    compound(&shape_table::rect2::SHAPE),
    compound(&shape_table::rect2i::SHAPE),
    compound(&shape_table::plane::SHAPE),
    compound(&shape_table::quaternion::SHAPE),
    compound(&shape_table::aabb::SHAPE),
    compound(&shape_table::basis::SHAPE),
    compound(&shape_table::transform2d::SHAPE),
    compound(&shape_table::transform3d::SHAPE),
    compound(&shape_table::projection::SHAPE),
];

pub fn value_type_named(name: &str) -> Option<usize> {
    VALUE_TYPES.iter().position(|t| t.name == name)
}

pub fn value_type_of_id(id: i64) -> Option<usize> {
    vt::NAMES.get(usize::try_from(id).ok()?).and_then(|n| value_type_named(n))
}

/// Named constants of a value type with their values.
pub fn value_constants(ty: usize) -> Vec<(&'static str, ConstSpec)> {
    let t = &VALUE_TYPES[ty];
    if let Some(shape) = t.shape {
        let mut out = Vec::new();
        if shape.name == "Color" {
            for name in shape_table::COLOR_CONSTANTS {
                let key = name.to_lowercase();
                if let Some(c) = shape_table::named_color(&key) {
                    out.push((*name, ConstSpec::Vector { ty, comps: c.iter().map(|&v| ConstSpec::Num(v)).collect() }));
                }
            }
        }
        for name in shape_table::identity_constants(shape.name) {
            out.push((*name, zero_vector(ty)));
        }
        return out;
    }
    let as_spec = |c: i64| if t.int { ConstSpec::Int(c) } else { ConstSpec::Num(c as f64) };
    let n = t.fields.len();
    let make = |c: Vec<i64>| ConstSpec::Vector { ty, comps: c.into_iter().map(as_spec).collect() };
    let mut out = vec![("ZERO", make(vec![0; n])), ("ONE", make(vec![1; n]))];
    if n <= 3 {
        let axis = |i: usize, v: i64| (0..n).map(|k| if k == i { v } else { 0 }).collect::<Vec<_>>();
        let up = if n == 2 { -1 } else { 1 };
        out.push(("LEFT", make(axis(0, -1))));
        out.push(("RIGHT", make(axis(0, 1))));
        out.push(("UP", make(axis(1, up))));
        out.push(("DOWN", make(axis(1, -up))));
        if n == 3 {
            out.push(("FORWARD", make(axis(2, -1))));
            out.push(("BACK", make(axis(2, 1))));
        }
    }
    out
}

/// Where a program-visible value that is not a scalar lives.
#[derive(Clone, Debug)]
pub enum Handle {
    Global(String),
    Intrinsic(Intrinsic),
}

#[derive(Clone, Debug)]
pub enum ConstSpec {
    Nil,
    Bool(bool),
    Int(i64),
    Num(f64),
    Text(Vec<u8>),
    Symbol(Vec<u8>),
    List(Vec<ConstSpec>),
    Map(Vec<(ConstSpec, ConstSpec)>),
    Handle(Handle),
    Vector { ty: usize, comps: Vec<ConstSpec> },
}

pub fn default_spec(t: &TypeSpec) -> ConstSpec {
    match t {
        TypeSpec::Builtin(id) => match *id {
            vt::BOOL => ConstSpec::Bool(false),
            vt::INT => ConstSpec::Int(0),
            vt::FLOAT => ConstSpec::Num(0.0),
            vt::STRING | vt::STRING_NAME | vt::NODE_PATH => ConstSpec::Text(Vec::new()),
            vt::ARRAY => ConstSpec::List(Vec::new()),
            vt::DICTIONARY => ConstSpec::Map(Vec::new()),
            29..=38 => ConstSpec::List(Vec::new()),
            id => match value_type_of_id(id) {
                Some(ty) => zero_vector(ty),
                None => ConstSpec::Nil,
            },
        },
        TypeSpec::Array(_) => ConstSpec::List(Vec::new()),
        TypeSpec::Dict(..) => ConstSpec::Map(Vec::new()),
        TypeSpec::Enum(_) => ConstSpec::Int(0),
        _ => ConstSpec::Nil,
    }
}

pub fn zero_vector(ty: usize) -> ConstSpec {
    let t = &VALUE_TYPES[ty];
    let Some(shape) = t.shape else {
        let zero = if t.int { ConstSpec::Int(0) } else { ConstSpec::Num(0.0) };
        return ConstSpec::Vector { ty, comps: vec![zero; t.fields.len()] };
    };
    ConstSpec::Vector { ty, comps: shape.fields.iter().map(field_default).collect() }
}

/// The default of one field of a compound type.
fn field_default(f: &shape_table::Field) -> ConstSpec {
    match f.kind {
        Kind::Num => ConstSpec::Num(f.default.first().copied().unwrap_or(0.0)),
        Kind::Of(name) => {
            let Some(ty) = value_type_named(name) else { return ConstSpec::Nil };
            if f.default.is_empty() {
                return zero_vector(ty);
            }
            ConstSpec::Vector { ty, comps: f.default.iter().map(|&c| if VALUE_TYPES[ty].int { ConstSpec::Int(c as i64) } else { ConstSpec::Num(c) }).collect() }
        }
    }
}

#[derive(Clone, Debug)]
pub enum ClassRef {
    Script(usize),
    Native(String),
}

pub struct StaticPlan {
    pub name: String,
    pub default: ConstSpec,
    pub accessors: bool,
}

#[derive(Default)]
pub struct ClassPlan {
    pub name: String,
    pub base: Option<ClassRef>,
    /// The class this one is declared in.
    pub outer: Option<usize>,
    /// Own methods by name with their function index.
    pub methods: Vec<(String, usize)>,
    pub init: Option<usize>,
    pub static_init: Option<usize>,
    /// Every instance field, base fields first.
    pub fields: Vec<FieldInfo>,
    pub statics: Vec<StaticPlan>,
    pub constants: Vec<(String, ConstSpec)>,
    pub signals: Vec<String>,
    /// `(property, accessor method, is setter)` of own fields and statics.
    pub accessors: Vec<(String, String, bool)>,
    pub init_params: Option<usize>,
    /// Every callable method name with whether it is static, inherited ones included.
    pub exports: Vec<(String, bool)>,
}

#[derive(Default)]
pub struct Plan {
    pub classes: Vec<ClassPlan>,
    /// Creation order: bases and dependencies before their users.
    pub order: Vec<usize>,
    pub funcs: Vec<Rc<Proto<Runtime>>>,
    /// Prototype address to the class of the code it belongs to.
    pub proto_class: HashMap<usize, usize>,
    pub refs: HashMap<usize, Handle>,
    /// Constants to define as globals `@k<index>`.
    pub consts: Vec<ConstSpec>,
    /// Native classes with their base, bases first.
    pub natives: Vec<(String, Option<String>)>,
    pub main: usize,
    pub new_funcs: Vec<usize>,
    pub value_funcs: Vec<usize>,
    /// The iteration hook of each class that defines `_iter_init`, by class.
    pub iter_funcs: Vec<Option<usize>>,
    /// `(class, property, function)`: the reader of a property that only has a setter.
    pub raw_getters: Vec<(usize, String, usize)>,
    /// The `new` of the natively named classes.
    pub native_new: Option<usize>,
    /// `(utility name, function)`: the callable values of utility functions.
    pub callable_names: Vec<String>,
    pub callable_funcs: Vec<(String, usize)>,
    /// `(class global, function)`: `get_class` of each native class and each script class without a base.
    pub class_name_funcs: Vec<(String, usize)>,
    pub object_names: Vec<String>,
    pub free_func: Option<usize>,
    pub freed_text_func: Option<usize>,
    /// `(value type, name, function)`: the static functions of a value type.
    pub value_statics: Vec<(usize, String, usize)>,
    /// Global utility functions by name.
    pub util_funcs: Vec<(String, usize)>,
    /// Methods of each value type: value type, name, function index.
    pub vector_funcs: Vec<(usize, String, usize)>,
    /// The geometry methods the functions of `vector_funcs` and `value_statics` stand for, by their number in `SHAPE_METHOD` calls.
    pub shape_methods: Vec<lumen_common::geometry::Method>,
    /// The `String` constructor and its static functions.
    pub string_ctor: Option<usize>,
    pub string_statics: Vec<(String, usize)>,
    /// Functions that take their receiver in register 0 without belonging to a script class.
    pub receiver_funcs: std::collections::HashSet<usize>,
    class_ids: HashMap<usize, usize>,
}

fn ptr(g: &Gc<Obj>) -> usize {
    Gc::as_ptr(g) as usize
}

pub fn accessor_key(name: &str) -> String {
    format!("@raw.{name}")
}

impl Plan {
    pub fn defines(&self, class: usize, name: &str) -> bool {
        let mut cur = Some(class);
        while let Some(c) = cur {
            if self.classes[c].methods.iter().any(|(n, _)| n == name) { return true; }
            cur = match &self.classes[c].base { Some(ClassRef::Script(b)) => Some(*b), _ => None };
        }
        false
    }

    pub fn collect(main: &Value) -> Result<Plan, String> {
        let Value::Class(g) = main else { return Err("the script did not produce a class".into()) };
        let mut plan = Plan::default();
        plan.ensure_native("Object");
        plan.main = match plan.class_value(g)? {
            ClassRef::Script(i) => i,
            ClassRef::Native(n) => return Err(format!("the main class {n} is not a script class")),
        };
        Ok(plan)
    }

    pub fn ref_of(&self, g: &Gc<Obj>) -> Option<&Handle> {
        self.refs.get(&ptr(g))
    }

    pub fn proto_key(p: &Proto<Runtime>) -> usize {
        p as *const Proto<Runtime> as usize
    }

    fn ensure_native(&mut self, name: &str) {
        if self.natives.iter().any(|(n, _)| n == name) {
            return;
        }
        self.natives.push((name.to_owned(), None));
    }

    fn native(&mut self, g: &Gc<Obj>, name: &str) -> Result<ClassRef, String> {
        // SAFETY: classes are immutable once built.
        let k = unsafe { class_ref(g) };
        if k.host.is_some() && value_type_named(name).is_none() {
            return Err(format!("the host value type {name} is not supported by the dynamic tier"));
        }
        let handle = match name {
            "int" => Handle::Intrinsic(Intrinsic::ToInteger),
            "float" => Handle::Intrinsic(Intrinsic::ToNumber),
            "bool" => Handle::Intrinsic(Intrinsic::ToBool),
            "String" => Handle::Global("@t.String".to_owned()),
            "StringName" | "NodePath" => Handle::Intrinsic(Intrinsic::ToText),
            "Array" => Handle::Intrinsic(Intrinsic::ListFrom),
            "Dictionary" => Handle::Intrinsic(Intrinsic::MapFrom),
            _ if value_type_named(name).is_some() => Handle::Global(format!("@t.{name}")),
            _ => {
                let mut base = k.base.clone();
                let mut chain = vec![name.to_owned()];
                while let Some(b) = base {
                    // SAFETY: as above.
                    let bk = unsafe { class_ref(&b) };
                    chain.push(bk.name.to_string());
                    base = bk.base.clone();
                }
                for pair in chain.windows(2).rev() {
                    if !self.natives.iter().any(|(n, _)| *n == pair[0]) {
                        self.ensure_native(&pair[1]);
                        self.natives.push((pair[0].clone(), Some(pair[1].clone())));
                    }
                }
                if chain.len() == 1 {
                    self.ensure_native(name);
                }
                Handle::Global(format!("@n.{name}"))
            }
        };
        self.refs.insert(ptr(g), handle);
        Ok(ClassRef::Native(name.to_owned()))
    }

    pub fn class_value(&mut self, g: &Gc<Obj>) -> Result<ClassRef, String> {
        if let Some(&i) = self.class_ids.get(&ptr(g)) {
            return Ok(ClassRef::Script(i));
        }
        // SAFETY: classes are immutable once built.
        let k = unsafe { class_ref(g) };
        if !k.is_script {
            let name = k.name.to_string();
            return self.native(g, &name);
        }
        self.script_class(g)
    }

    fn script_class(&mut self, g: &Gc<Obj>) -> Result<ClassRef, String> {
        let idx = self.classes.len();
        self.classes.push(ClassPlan::default());
        self.class_ids.insert(ptr(g), idx);
        self.refs.insert(ptr(g), Handle::Global(format!("@c{idx}")));
        // SAFETY: classes are immutable once built.
        let k = unsafe { class_ref(g) };
        let mut cp = ClassPlan { name: k.name.to_string(), ..Default::default() };
        let mut inherited_fields = 0;
        if let Some(b) = &k.base {
            let r = self.class_value(b)?;
            if let ClassRef::Script(bi) = &r {
                inherited_fields = self.classes[*bi].fields.len();
            }
            if let ClassRef::Native(n) = &r {
                if value_type_named(n).is_some() {
                    return Err(format!("class {} extends the value type {n}", cp.name));
                }
            }
            cp.base = Some(r);
        }
        cp.fields = k.fields.clone();
        for f in &k.fields[inherited_fields.min(k.fields.len())..] {
            if let Some(s) = &f.setter {
                cp.accessors.push((f.name.to_string(), s.to_string(), true));
            }
            if let Some(s) = &f.getter {
                cp.accessors.push((f.name.to_string(), s.to_string(), false));
            }
        }
        for (name, m) in sorted(&k.methods) {
            let Some((proto, owner)) = closure_of(&m.func) else { continue };
            if !m.is_abstract && !name.starts_with('@') {
                cp.exports.push((name.to_string(), m.is_static));
            }
            let own = matches!(&owner, Some(Value::Class(o)) if Gc::ptr_eq(o, g));
            if !own {
                continue;
            }
            let f = self.function(&proto, idx)?;
            if &**name == "_init" && m.script {
                cp.init_params = Some(m.params.len());
            }
            cp.methods.push((name.to_string(), f));
        }
        if cp.init_params.is_none() {
            if let Some(ClassRef::Script(b)) = &cp.base {
                cp.init_params = self.classes[*b].init_params;
            }
        }
        if let Some((proto, _)) = k.init.as_ref().and_then(closure_of) {
            cp.init = Some(self.function(&proto, idx)?);
        }
        for s in &k.statics {
            let accessors = s.setter.is_some() || s.getter.is_some();
            if let Some(m) = &s.setter {
                cp.accessors.push((s.name.to_string(), m.to_string(), true));
            }
            if let Some(m) = &s.getter {
                cp.accessors.push((s.name.to_string(), m.to_string(), false));
            }
            cp.statics.push(StaticPlan { name: s.name.to_string(), default: default_spec(&s.ty), accessors });
        }
        for (name, v) in sorted(&k.constants) {
            if &**name == "@static_init" {
                if let Some((proto, _)) = closure_of(v) {
                    cp.static_init = Some(self.function(&proto, idx)?);
                }
                continue;
            }
            let spec = self.spec(v, 0)?;
            cp.constants.push((name.to_string(), spec));
        }
        cp.signals = k.signals.keys().map(|s| s.to_string()).collect();
        cp.signals.sort();
        let mut inners = Vec::new();
        for inner in &k.inner {
            if let ClassRef::Script(i) = self.class_value(inner)? {
                inners.push(i);
            }
        }
        self.classes[idx] = cp;
        for i in inners {
            self.classes[i].outer = Some(idx);
        }
        self.order.push(idx);
        Ok(ClassRef::Script(idx))
    }

    fn function(&mut self, p: &Rc<Proto<Runtime>>, class: usize) -> Result<usize, String> {
        self.register(p, class)?;
        self.funcs.push(p.clone());
        Ok(self.funcs.len() - 1)
    }

    fn register(&mut self, p: &Rc<Proto<Runtime>>, class: usize) -> Result<(), String> {
        self.proto_class.insert(Self::proto_key(p), class);
        for t in &p.data.types {
            if let TypeSpec::Object(g) | TypeSpec::Meta(g) = t {
                self.class_value(g)?;
            }
        }
        for v in p.consts.iter() {
            match v {
                Value::Class(g) => {
                    self.class_value(g)?;
                }
                Value::Array(g) | Value::Dict(g) | Value::Host(g) => {
                    if !self.refs.contains_key(&ptr(g)) {
                        let spec = self.spec(v, 0)?;
                        self.consts.push(spec);
                        let name = format!("@k{}", self.consts.len() - 1);
                        self.refs.insert(ptr(g), Handle::Global(name));
                    }
                }
                Value::Packed(_) => return Err("a packed array constant is not supported by the dynamic tier".into()),
                Value::Callable(_) if utility_callable(v).is_some_and(|n| super::library::is_global(&n)) => {
                    if let Some(n) = utility_callable(v) {
                        if !self.callable_names.contains(&n) {
                            self.callable_names.push(n);
                        }
                    }
                }
                Value::Func(_) | Value::Callable(_) | Value::Signal(_) | Value::Object(_) => {
                    return Err("a function or object constant is not supported by the dynamic tier".into());
                }
                _ => {}
            }
        }
        for child in p.protos.iter() {
            self.register(child, class)?;
        }
        Ok(())
    }

    fn spec(&mut self, v: &Value, depth: usize) -> Result<ConstSpec, String> {
        if depth > 32 {
            return Err("a constant is nested too deeply".into());
        }
        Ok(match v {
            Value::Nil => ConstSpec::Nil,
            Value::Bool(b) => ConstSpec::Bool(*b),
            Value::Int(i) => ConstSpec::Int(*i),
            Value::Float(f) => ConstSpec::Num(*f),
            Value::StrName(s) => ConstSpec::Symbol(s.as_str().as_bytes().to_vec()),
            Value::Str(s) | Value::NodePath(s) => ConstSpec::Text(s.as_str().as_bytes().to_vec()),
            Value::Array(g) => {
                let items = crate::ops::array_items(&Value::Array(g.clone())).unwrap_or_default();
                ConstSpec::List(items.iter().map(|x| self.spec(x, depth + 1)).collect::<Result<_, _>>()?)
            }
            Value::Dict(g) => {
                let mut out = Vec::new();
                for (k, x) in crate::ops::dict_entries(g) {
                    out.push((self.spec(&k, depth + 1)?, self.spec(&x, depth + 1)?));
                }
                ConstSpec::Map(out)
            }
            Value::Class(g) => {
                self.class_value(g)?;
                match self.refs.get(&ptr(g)) {
                    Some(h) => ConstSpec::Handle(h.clone()),
                    None => return Err("a class constant was not registered".into()),
                }
            }
            Value::Host(g) => {
                let name = {
                    let o = g.borrow();
                    let ObjKind::Host(h) = &o.kind else { return Err("bad host value".into()) };
                    // SAFETY: classes are immutable once built.
                    unsafe { class_ref(&h.class) }.name.to_string()
                };
                let ty = value_type_named(&name).ok_or_else(|| format!("the host value type {name} is not supported by the dynamic tier"))?;
                let comps = crate::bind::host_fields(v, VALUE_TYPES[ty].fields).ok_or("a value type without its fields")?;
                let comps = comps.iter().map(|c| self.spec(c, depth + 1)).collect::<Result<Vec<_>, _>>()?;
                ConstSpec::Vector { ty, comps }
            }
            other => return Err(format!("a constant of type {} is not supported by the dynamic tier", crate::ops::type_name(other))),
        })
    }
}

fn sorted<T>(m: &HashMap<Rc<str>, T>) -> BTreeMap<&Rc<str>, &T> {
    m.iter().collect()
}

/// The utility function a callable constant names, when it stands for one with no receiver.
pub fn utility_callable(v: &Value) -> Option<String> {
    let Value::Callable(g) = v else { return None };
    // SAFETY: callable objects are immutable.
    match unsafe { &payload(g).kind } {
        ObjKind::Callable(CallableObj::Native { this: None, name, .. }) => Some(name.as_str().to_owned()),
        _ => None,
    }
}

fn closure_of(v: &Value) -> Option<(Rc<Proto<Runtime>>, Option<Value>)> {
    let Value::Func(g) = v else { return None };
    // SAFETY: function objects are immutable.
    match unsafe { &payload(g).kind } {
        ObjKind::Closure(f) | ObjKind::CoClosure(f) => Some((f.cl.proto.clone(), f.cl.upvals.first().cloned())),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vector_constants_follow_the_dimension() {
        let names = |n: usize| value_constants(n).iter().map(|c| c.0).collect::<Vec<_>>();
        assert_eq!(names(0), ["ZERO", "ONE", "LEFT", "RIGHT", "UP", "DOWN"]);
        assert_eq!(names(2).len(), 8);
        assert_eq!(names(4), ["ZERO", "ONE"]);
        assert_eq!(value_type_of_id(6), Some(1));
    }
}
