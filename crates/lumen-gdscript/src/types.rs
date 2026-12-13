//! GDScript types: what the analyzer infers for expressions, and what typed variables,
//! parameters, returns and collections check at run time.

use std::rc::Rc;

use lumen_vm::heap::Gc;

use crate::obj::{Obj, ObjKind, PackedKind};
use crate::value::{vt, Value};

#[derive(Clone)]
pub enum TypeSpec {
    /// Untyped (`Variant`).
    Variant,
    /// `void` (a function result only).
    Void,
    /// The type of the `null` literal (static only).
    Nil,
    /// A Variant type by id (`int`, `String`, `Vector2`, untyped `Array`, ...).
    Builtin(i64),
    /// `Array[T]`.
    Array(Rc<TypeSpec>),
    /// `Dictionary[K, V]`.
    Dict(Rc<TypeSpec>, Rc<TypeSpec>),
    /// An object type: a script class or a native class.
    Object(Gc<Obj>),
    /// A named enum (values are ints): its qualified name.
    Enum(Rc<str>),
    /// The type of a class used as a value (`MyClass`, a preloaded script).
    Meta(Gc<Obj>),
}

impl PartialEq for TypeSpec {
    fn eq(&self, o: &TypeSpec) -> bool {
        use TypeSpec::*;
        match (self, o) {
            (Variant, Variant) | (Void, Void) | (Nil, Nil) => true,
            (Builtin(a), Builtin(b)) => a == b,
            (Array(a), Array(b)) => a == b,
            (Dict(a, b), Dict(c, d)) => a == c && b == d,
            (Object(a), Object(b)) | (Meta(a), Meta(b)) => Gc::ptr_eq(a, b),
            (Enum(a), Enum(b)) => a == b,
            _ => false,
        }
    }
}

impl std::fmt::Debug for TypeSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.name())
    }
}

pub const INT: TypeSpec = TypeSpec::Builtin(vt::INT);
pub const FLOAT: TypeSpec = TypeSpec::Builtin(vt::FLOAT);
pub const BOOL: TypeSpec = TypeSpec::Builtin(vt::BOOL);
pub const STRING: TypeSpec = TypeSpec::Builtin(vt::STRING);

impl TypeSpec {
    pub fn is_variant(&self) -> bool {
        matches!(self, TypeSpec::Variant)
    }

    /// The Variant type id values of this type have (`None`: several).
    pub fn builtin_id(&self) -> Option<i64> {
        match self {
            TypeSpec::Builtin(i) => Some(*i),
            TypeSpec::Array(_) => Some(vt::ARRAY),
            TypeSpec::Dict(..) => Some(vt::DICTIONARY),
            TypeSpec::Enum(_) => Some(vt::INT),
            TypeSpec::Object(_) | TypeSpec::Meta(_) => Some(vt::OBJECT),
            TypeSpec::Nil => Some(vt::NIL),
            _ => None,
        }
    }

    pub fn is_int(&self) -> bool {
        matches!(self, TypeSpec::Builtin(vt::INT) | TypeSpec::Enum(_))
    }
    pub fn is_float(&self) -> bool {
        matches!(self, TypeSpec::Builtin(vt::FLOAT))
    }
    pub fn is_numeric(&self) -> bool {
        self.is_int() || self.is_float()
    }

    /// The name Godot's messages use.
    pub fn name(&self) -> String {
        match self {
            TypeSpec::Variant => "Variant".into(),
            TypeSpec::Void => "void".into(),
            TypeSpec::Nil => "null".into(),
            TypeSpec::Builtin(i) => vt::NAMES.get(*i as usize).copied().unwrap_or("Variant").into(),
            TypeSpec::Array(t) => format!("Array[{}]", t.name()),
            TypeSpec::Dict(k, v) => format!("Dictionary[{}, {}]", k.name(), v.name()),
            TypeSpec::Object(c) => class_name(c),
            TypeSpec::Enum(n) => n.to_string(),
            TypeSpec::Meta(c) => class_name(c),
        }
    }
}

/// The name of a class object.
pub fn class_name(c: &Gc<Obj>) -> String {
    match &c.borrow().kind {
        ObjKind::Class(k) => k.name.to_string(),
        _ => "?".into(),
    }
}

/// `true` when class `c` is `of` or inherits it.
pub fn class_inherits(c: &Gc<Obj>, of: &Gc<Obj>) -> bool {
    let mut cur = Some(c.clone());
    while let Some(k) = cur {
        if Gc::ptr_eq(&k, of) {
            return true;
        }
        cur = match &k.borrow().kind {
            ObjKind::Class(x) => x.base.clone(),
            _ => None,
        };
    }
    false
}

/// Whether a value of static type `from` may be assigned to `to` without a run-time check.
pub fn assignable(from: &TypeSpec, to: &TypeSpec) -> bool {
    use TypeSpec::*;
    match (from, to) {
        (_, Variant) => true,
        (Nil, Object(_)) => true,
        (Enum(_), Builtin(vt::INT)) => true,
        (Builtin(vt::INT), Enum(_)) => true,
        (Object(a), Object(b)) => class_inherits(a, b),
        (Array(_), Builtin(vt::ARRAY)) => true,
        (Dict(..), Builtin(vt::DICTIONARY)) => true,
        (a, b) => a == b,
    }
}

/// The value a variable of type `t` holds before it is assigned.
pub fn default_value(t: &TypeSpec) -> Value {
    match t {
        TypeSpec::Builtin(id) => match *id {
            vt::BOOL => Value::Bool(false),
            vt::INT => Value::Int(0),
            vt::FLOAT => Value::Float(0.0),
            vt::STRING => Value::str(""),
            vt::STRING_NAME => Value::name(""),
            vt::NODE_PATH => Value::NodePath("".into()),
            vt::ARRAY => crate::ops::new_array(Vec::new(), None),
            vt::DICTIONARY => crate::ops::new_dict(None, None),
            vt::CALLABLE => Value::Callable(crate::obj::alloc(ObjKind::Callable(crate::obj::CallableObj::Null))),
            vt::SIGNAL => crate::ops::new_signal(Value::Nil, ""),
            id if (29..39).contains(&id) => {
                Value::Packed(crate::obj::alloc(ObjKind::Packed(crate::obj::PackedObj::empty(PackedKind::ALL[(id - 29) as usize]))))
            }
            id => crate::bind::host_default(id).unwrap_or(Value::Nil),
        },
        TypeSpec::Array(e) => crate::ops::new_array(Vec::new(), Some(e.clone())),
        TypeSpec::Dict(k, v) => crate::ops::new_dict(Some(k.clone()), Some(v.clone())),
        TypeSpec::Enum(_) => Value::Int(0),
        _ => Value::Nil,
    }
}
