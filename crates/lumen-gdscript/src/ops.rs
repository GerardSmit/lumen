//! Variant semantics: construction helpers, truthiness, equality and hashing, stringification,
//! operators, and the conversions typed assignments make.

use std::rc::Rc;

use lumen_common::float::format::fixed;
use lumen_common::rounding::Mode;
use lumen_vm::heap::Gc;
use lumen_vm::table::OrderedMap;

use crate::class::{class_ref, instance_ref};
use crate::obj::{alloc, payload, ArrayObj, CallableObj, DictObj, Obj, ObjKind, PackedKind, PackedObj, SignalObj};
use crate::runtime::Runtime;
use crate::types::TypeSpec;
use crate::value::{mix, vt, GStr, Value};

pub type R<T> = Result<T, Value>;

/// A runtime error value (the message Godot's `>> SCRIPT ERROR` line shows).
#[inline]
pub fn err(msg: impl Into<String>) -> Value {
    Value::string(msg.into())
}

pub fn new_array(items: Vec<Value>, elem: Option<Rc<TypeSpec>>) -> Value {
    Value::Array(alloc(ObjKind::Array(ArrayObj { items, elem, read_only: false })))
}

pub fn new_dict(key: Option<Rc<TypeSpec>>, val: Option<Rc<TypeSpec>>) -> Value {
    Value::Dict(alloc(ObjKind::Dict(DictObj { map: OrderedMap::new(), key, val, read_only: false })))
}

pub fn new_packed(p: PackedObj) -> Value {
    Value::Packed(alloc(ObjKind::Packed(p)))
}

pub fn new_signal(obj: Value, name: &str) -> Value {
    Value::Signal(alloc(ObjKind::Signal(SignalObj { obj, name: name.into() })))
}

pub fn new_callable(c: CallableObj) -> Value {
    Value::Callable(alloc(ObjKind::Callable(c)))
}

/// The items of an array (cloned).
pub fn array_items(v: &Value) -> Option<Vec<Value>> {
    match v {
        Value::Array(g) => match &g.borrow().kind {
            ObjKind::Array(a) => Some(a.items.clone()),
            _ => None,
        },
        _ => None,
    }
}

/// Borrow an array's object.
pub fn with_array<T>(g: &Gc<Obj>, f: impl FnOnce(&ArrayObj) -> T) -> T {
    match &g.borrow().kind {
        ObjKind::Array(a) => f(a),
        _ => unreachable!("not an array"),
    }
}

pub fn with_array_mut<T>(g: &Gc<Obj>, f: impl FnOnce(&mut ArrayObj) -> T) -> T {
    match &mut g.borrow_mut().kind {
        ObjKind::Array(a) => f(a),
        _ => unreachable!("not an array"),
    }
}

pub fn with_dict<T>(g: &Gc<Obj>, f: impl FnOnce(&DictObj) -> T) -> T {
    match &g.borrow().kind {
        ObjKind::Dict(d) => f(d),
        _ => unreachable!("not a dictionary"),
    }
}

pub fn with_dict_mut<T>(g: &Gc<Obj>, f: impl FnOnce(&mut DictObj) -> T) -> T {
    match &mut g.borrow_mut().kind {
        ObjKind::Dict(d) => f(d),
        _ => unreachable!("not a dictionary"),
    }
}

pub fn with_packed<T>(g: &Gc<Obj>, f: impl FnOnce(&PackedObj) -> T) -> T {
    match &g.borrow().kind {
        ObjKind::Packed(p) => f(p),
        _ => unreachable!("not a packed array"),
    }
}

pub fn with_packed_mut<T>(g: &Gc<Obj>, f: impl FnOnce(&mut PackedObj) -> T) -> T {
    match &mut g.borrow_mut().kind {
        ObjKind::Packed(p) => f(p),
        _ => unreachable!("not a packed array"),
    }
}

// ---- objects ------------------------------------------------------------------------------------

/// Whether `v` is an object that was freed.
pub fn is_freed(v: &Value) -> bool {
    match v {
        // SAFETY: instances are borrowed mutably only for short field writes.
        Value::Object(g) => unsafe { instance_ref(g) }.is_some_and(|i| i.freed),
        _ => false,
    }
}

/// The class of an object value (script instances, native objects).
pub fn class_of(v: &Value) -> Option<Gc<Obj>> {
    match v {
        // SAFETY: as above.
        Value::Object(g) => unsafe { instance_ref(g) }.map(|i| i.class.clone()),
        _ => None,
    }
}

/// The native class name of an object (`RefCounted`, `Node`, ...).
pub fn native_name(v: &Value) -> Rc<str> {
    match class_of(v) {
        // SAFETY: classes are not mutably borrowed once built.
        Some(c) => unsafe { class_ref(&c) }.native.clone(),
        None => match v {
            Value::Object(g) => match unsafe { &payload(g).kind } {
                ObjKind::State(_) => "GDScriptFunctionState".into(),
                _ => "Object".into(),
            },
            Value::Class(g) => {
                // SAFETY: as above.
                if unsafe { class_ref(g) }.is_script {
                    "GDScript".into()
                } else {
                    "GDScriptNativeClass".into()
                }
            }
            _ => "Object".into(),
        },
    }
}

/// A type name for messages: the Variant type, or for objects their class (`RefCounted (MyObj)`
/// style is built by callers that need it).
pub fn type_name(v: &Value) -> String {
    match v {
        Value::Object(_) => {
            if is_freed(v) {
                return "previously freed".into();
            }
            match class_of(v) {
                // SAFETY: as above.
                Some(c) => {
                    let k = unsafe { class_ref(&c) };
                    match &k.global_name {
                        Some(n) if k.is_script => n.to_string(),
                        _ => k.native.to_string(),
                    }
                }
                None => native_name(v).to_string(),
            }
        }
        Value::Class(_) => native_name(v).to_string(),
        v => v.variant_name(),
    }
}

/// `RefCounted (MyObj)` for script instances, `Node` for native ones (base names in errors).
pub fn base_desc(v: &Value) -> String {
    match v {
        Value::Object(_) => match class_of(v) {
            Some(c) => {
                // SAFETY: as above.
                let k = unsafe { class_ref(&c) };
                if k.is_script {
                    format!("{} ({})", k.native, k.name)
                } else {
                    k.native.to_string()
                }
            }
            None => native_name(v).to_string(),
        },
        Value::Class(g) => {
            // SAFETY: as above.
            let k = unsafe { class_ref(g) };
            if k.is_script {
                "GDScript".into()
            } else {
                k.name.to_string()
            }
        }
        v => v.variant_name(),
    }
}

// ---- truthiness, equality, hashing ---------------------------------------------------------------

/// Whether `v` is immutable data, or copied before it is changed: one value can serve every
/// evaluation of a constant expression.
pub fn is_plain(v: &Value) -> bool {
    matches!(
        v,
        Value::Nil | Value::Bool(_) | Value::Int(_) | Value::Float(_) | Value::Str(_) | Value::StrName(_) | Value::NodePath(_) | Value::Host(_)
    )
}

/// `Variant::booleanize`: false for null, zero, empty strings and containers, null objects.
pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Nil => false,
        Value::Bool(b) => *b,
        Value::Int(i) => *i != 0,
        Value::Float(f) => *f != 0.0,
        Value::Str(s) | Value::StrName(s) | Value::NodePath(s) => !s.is_empty(),
        Value::Array(g) => with_array(g, |a| !a.items.is_empty()),
        Value::Dict(g) => with_dict(g, |d| !d.map.is_empty()),
        Value::Packed(g) => with_packed(g, |p| !p.is_empty()),
        Value::Object(_) => !is_freed(v),
        Value::Callable(g) => !matches!(&g.borrow().kind, ObjKind::Callable(CallableObj::Null)),
        Value::Signal(g) => match &g.borrow().kind {
            ObjKind::Signal(s) => !s.obj.is_nil(),
            _ => true,
        },
        Value::Host(g) => !crate::bind::host_is_zero(g),
        _ => true,
    }
}

/// The hash of a dictionary key (consistent with [`key_eq`]).
pub fn key_hash(v: &Value) -> u64 {
    match v {
        Value::Nil => 0x9e37,
        Value::Bool(b) => mix(*b as u64 + 1),
        Value::Int(i) => mix(*i as u64),
        Value::Float(f) => {
            let f = if *f == 0.0 { 0.0 } else { *f };
            mix(f.to_bits() ^ 0x5555)
        }
        Value::Str(s) | Value::StrName(s) => s.cached_hash() as u64,
        Value::NodePath(s) => mix(s.cached_hash() as u64 ^ 7),
        Value::Array(g) => with_array(g, |a| a.items.iter().fold(0xa11, |h, x| mix(h ^ key_hash(x)))),
        Value::Dict(g) => with_dict(g, |d| d.map.iter().fold(0xd1c, |h, e| mix(h ^ e.hash ^ key_hash(&e.val)))),
        Value::Packed(g) => with_packed(g, |p| p.to_values().iter().fold(0xbac, |h, x| mix(h ^ key_hash(x)))),
        Value::Host(g) => crate::bind::host_hash(g),
        v => mix(v.identity() as u64),
    }
}

/// Dictionary key identity: same type (String and StringName count as one) and equal value.
pub fn key_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Nil, Value::Nil) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Int(x), Value::Int(y)) => x == y,
        (Value::Float(x), Value::Float(y)) => x == y || (x.is_nan() && y.is_nan()),
        (Value::Str(x) | Value::StrName(x), Value::Str(y) | Value::StrName(y)) => x.as_str() == y.as_str(),
        (Value::NodePath(x), Value::NodePath(y)) => x.as_str() == y.as_str(),
        (Value::Array(_), Value::Array(_)) | (Value::Dict(_), Value::Dict(_)) | (Value::Packed(_), Value::Packed(_)) => {
            deep_eq(a, b)
        }
        (Value::Host(_), Value::Host(_)) => deep_eq(a, b),
        _ => a.tag() == b.tag() && a.identity() == b.identity() && a.identity() != 0,
    }
}

/// Structural equality for values whose types match (no errors; numbers compare across int
/// and float).
pub fn deep_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Int(x), Value::Float(y)) | (Value::Float(y), Value::Int(x)) => *x as f64 == *y,
        (Value::Array(x), Value::Array(y)) => {
            if Gc::ptr_eq(x, y) {
                return true;
            }
            let (xs, ys) = (with_array(x, |a| a.items.clone()), with_array(y, |a| a.items.clone()));
            xs.len() == ys.len() && xs.iter().zip(&ys).all(|(p, q)| elem_eq(p, q))
        }
        (Value::Dict(x), Value::Dict(y)) => {
            if Gc::ptr_eq(x, y) {
                return true;
            }
            let xs: Vec<(Value, Value)> = with_dict(x, |d| d.map.iter().map(|e| (e.key.clone(), e.val.clone())).collect());
            if xs.len() != with_dict(y, |d| d.map.len()) {
                return false;
            }
            xs.iter().all(|(k, v)| match dict_get(y, k) {
                Some(w) => variant_eq(v, &w),
                None => false,
            })
        }
        (Value::Packed(x), Value::Packed(y)) => {
            let (xs, ys) = (with_packed(x, |p| p.to_values()), with_packed(y, |p| p.to_values()));
            xs.len() == ys.len() && xs.iter().zip(&ys).all(|(p, q)| variant_eq(p, q))
        }
        (Value::Host(x), Value::Host(y)) => crate::bind::host_eq(x, y),
        _ => key_eq(a, b),
    }
}

/// `==` without type errors (null and different types compare unequal).
pub fn variant_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Nil, Value::Nil) => true,
        (Value::Nil, Value::Object(_)) | (Value::Object(_), Value::Nil) => is_freed(a) || is_freed(b),
        (Value::Nil, _) | (_, Value::Nil) => false,
        (Value::Callable(x), Value::Callable(y)) => callable_eq(x, y),
        (Value::Signal(x), Value::Signal(y)) => match (&x.borrow().kind, &y.borrow().kind) {
            (ObjKind::Signal(p), ObjKind::Signal(q)) => p.name.as_str() == q.name.as_str() && variant_eq(&p.obj, &q.obj),
            _ => false,
        },
        _ => deep_eq(a, b),
    }
}

fn callable_eq(x: &Gc<Obj>, y: &Gc<Obj>) -> bool {
    if Gc::ptr_eq(x, y) {
        return true;
    }
    match (&x.borrow().kind, &y.borrow().kind) {
        (ObjKind::Callable(p), ObjKind::Callable(q)) => match (p, q) {
            (CallableObj::Null, CallableObj::Null) => true,
            (CallableObj::Method { obj: a, name: n }, CallableObj::Method { obj: b, name: m }) => {
                n.as_str() == m.as_str() && a.identity() == b.identity()
            }
            (CallableObj::Lambda { func: a, .. }, CallableObj::Lambda { func: b, .. }) => a.identity() == b.identity(),
            (CallableObj::Native { name: n, this: a, .. }, CallableObj::Native { name: m, this: b, .. }) => {
                n.as_str() == m.as_str() && a.as_ref().map(|v| v.identity()) == b.as_ref().map(|v| v.identity())
            }
            _ => false,
        },
        _ => false,
    }
}

/// Whether `==` is defined between the types of `a` and `b` (Godot registers equality per type
/// pair; anything compares with null).
pub fn eq_defined(a: &Value, b: &Value) -> bool {
    if a.is_nil() || b.is_nil() {
        return true;
    }
    let (x, y) = (a.type_id(), b.type_id());
    if x == y {
        return true;
    }
    let num = |t| t == vt::INT || t == vt::FLOAT;
    let strish = |t| t == vt::STRING || t == vt::STRING_NAME || t == vt::NODE_PATH;
    (num(x) && num(y)) || (strish(x) && strish(y)) || (x == vt::BOOL && num(y)) || (num(x) && y == vt::BOOL) || crate::bind::host_eq_defined(a, b)
}

pub fn dict_get(g: &Gc<Obj>, k: &Value) -> Option<Value> {
    let h = key_hash(k);
    with_dict(g, |d| d.map.find(h, |x| key_eq(x, k)).and_then(|p| d.map.get(p)).map(|e| e.val.clone()))
}

pub fn dict_set(g: &Gc<Obj>, k: Value, v: Value) {
    let h = key_hash(&k);
    with_dict_mut(g, |d| match d.map.find_or_vacant(h, |x| key_eq(x, &k)) {
        Ok(p) => {
            if let Some(slot) = d.map.val_mut(p) {
                *slot = v;
            }
        }
        Err(vac) => {
            d.map.insert_vacant(vac, h, k, v);
        }
    })
}

pub fn dict_remove(g: &Gc<Obj>, k: &Value) -> bool {
    let h = key_hash(k);
    with_dict_mut(g, |d| match d.map.find(h, |x| key_eq(x, k)) {
        Some(p) => {
            d.map.remove(p);
            true
        }
        None => false,
    })
}

pub fn dict_entries(g: &Gc<Obj>) -> Vec<(Value, Value)> {
    with_dict(g, |d| d.map.iter().map(|e| (e.key.clone(), e.val.clone())).collect())
}

// ---- strings ------------------------------------------------------------------------------------

/// Godot's `String::num_real(x, true)`: integral values keep a `.0`, others print up to 14
/// significant decimals without trailing zeros.
pub fn fmt_float(x: f64) -> String {
    if x.is_nan() {
        return "nan".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "inf".into() } else { "-inf".into() };
    }
    // Godot's `String::num_real(x, true)`: whole numbers in the int64 range through int64 (so
    // `-0.0` prints as `0.0`), the rest as `String::num` with 14 digits less the magnitude.
    if x == x.trunc() && (-9.223372036854775808e18..9.223372036854775808e18).contains(&x) {
        return format!("{}.0", x as i64);
    }
    let mut decimals: i32 = 14;
    let a = x.abs();
    if a > 10.0 {
        decimals -= a.log10().floor() as i32;
    }
    let mut s = if decimals >= 0 {
        fixed(x, decimals as usize, Mode::HalfUp)
    } else {
        // `%lf` with fewer than zero decimals asked: Windows' C runtime prints 17 significant
        // digits padded with zeros, and six fraction digits.
        let (digits, exp) = lumen_common::float::format::significant(x, 17, Mode::HalfUp);
        let int_len = exp as usize + 1;
        let mut s = String::with_capacity(int_len + 8);
        if int_len >= digits.len() {
            s.push_str(&digits);
            s.push_str(&"0".repeat(int_len - digits.len()));
            s.push_str(".000000");
        } else {
            s.push_str(&digits[..int_len]);
            s.push('.');
            s.push_str(&digits[int_len..]);
        }
        s
    };
    if s.contains('.') {
        while s.ends_with('0') {
            s.pop();
        }
        if s.ends_with('.') {
            s.push('0');
        }
    }
    if x < 0.0 {
        s.insert(0, '-');
    }
    s
}

/// Godot's `String::num(x, decimals)`: fixed notation with trailing zeros removed.
pub fn fmt_decimals(x: f64, decimals: usize) -> String {
    let mut s = fixed(x, decimals, Mode::HalfEven);
    if s.contains('.') {
        while s.ends_with('0') {
            s.pop();
        }
        if s.ends_with('.') {
            s.pop();
        }
    }
    if x < 0.0 && s.bytes().any(|b| b != b'0' && b != b'.') {
        s.insert(0, '-');
    }
    s
}

/// `String.c_escape()`.
pub fn c_escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => o.push_str("\\\\"),
            '\x07' => o.push_str("\\a"),
            '\x08' => o.push_str("\\b"),
            '\x0c' => o.push_str("\\f"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            '\x0b' => o.push_str("\\v"),
            '\'' => o.push_str("\\'"),
            '"' => o.push_str("\\\""),
            c => o.push(c),
        }
    }
    o
}

/// `str(v)` / `print` text.
pub fn stringify(rt: &mut Runtime, v: &Value) -> String {
    let mut out = String::new();
    write_value(rt, v, &mut out, false, 0);
    out
}

fn write_value(rt: &mut Runtime, v: &Value, out: &mut String, nested: bool, depth: usize) {
    if depth > 64 {
        out.push_str("...");
        return;
    }
    match v {
        Value::Nil => out.push_str("<null>"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Int(i) => out.push_str(&i.to_string()),
        Value::Float(f) => out.push_str(&fmt_float(*f)),
        Value::Str(s) => {
            if nested {
                out.push('"');
                out.push_str(&c_escape(s));
                out.push('"');
            } else {
                out.push_str(s)
            }
        }
        Value::StrName(s) => {
            if nested {
                out.push_str("&\"");
                out.push_str(&c_escape(s));
                out.push('"');
            } else {
                out.push_str(s)
            }
        }
        Value::NodePath(s) => {
            if nested {
                out.push_str("^\"");
                out.push_str(&c_escape(s));
                out.push('"');
            } else {
                out.push_str(s)
            }
        }
        Value::Array(g) => {
            let items = with_array(g, |a| a.items.clone());
            out.push('[');
            for (i, x) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_value(rt, x, out, true, depth + 1);
            }
            out.push(']');
        }
        Value::Packed(g) => {
            let items = with_packed(g, |p| p.to_values());
            out.push('[');
            for (i, x) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_value(rt, x, out, true, depth + 1);
            }
            out.push(']');
        }
        Value::Dict(g) => {
            let es = dict_entries(g);
            out.push_str("{ ");
            for (i, (k, x)) in es.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_value(rt, k, out, true, depth + 1);
                out.push_str(": ");
                write_value(rt, x, out, true, depth + 1);
            }
            out.push_str(" }");
        }
        Value::Object(_) => out.push_str(&object_str(rt, v)),
        Value::Class(g) => {
            // SAFETY: classes are not mutably borrowed once built.
            let k = unsafe { class_ref(g) };
            if k.is_script {
                out.push_str(&format!("<GDScript#{}>", g.identity_id()));
            } else {
                out.push_str(&format!("<GDScriptNativeClass#{}>", g.identity_id()));
            }
        }
        Value::Callable(g) => out.push_str(&callable_str(g)),
        Value::Signal(g) => {
            if let ObjKind::Signal(s) = &g.borrow().kind {
                if s.obj.is_nil() {
                    out.push_str("null::null");
                } else {
                    out.push_str(&format!("{}::[signal]{}", native_name(&s.obj), s.name.as_str()));
                }
            }
        }
        Value::Func(g) => match unsafe { &payload(g).kind } {
            ObjKind::Native(n) => out.push_str(&n.name),
            _ => out.push_str("<anonymous lambda>"),
        },
        Value::Cell(_) => out.push_str("<cell>"),
        Value::Host(g) => out.push_str(&crate::bind::host_str(rt, g)),
    }
}

trait IdentityId {
    fn identity_id(&self) -> i64;
}

impl IdentityId for Gc<Obj> {
    fn identity_id(&self) -> i64 {
        -(((Gc::as_ptr(self) as usize) >> 3) as i64 & 0xffff_ffff)
    }
}

/// `<RefCounted#-922...>`, or the script's `_to_string()`.
pub fn object_str(rt: &mut Runtime, v: &Value) -> String {
    if is_freed(v) {
        return "<Freed Object>".into();
    }
    if let Some(c) = class_of(v) {
        // SAFETY: as above.
        let has = unsafe { class_ref(&c) }.methods.get("_to_string").is_some_and(|m| m.script);
        if has {
            if let Ok(r) = rt.call_method(v, "_to_string", &[]) {
                return stringify(rt, &r);
            }
        }
        let id = match v {
            // SAFETY: as above.
            Value::Object(g) => unsafe { instance_ref(g) }.map_or(0, |i| i.id),
            _ => 0,
        };
        return format!("<{}#{}>", native_name(v), id);
    }
    format!("<{}#{}>", native_name(v), v.as_obj().map_or(0, |g| g.identity_id()))
}

fn callable_str(g: &Gc<Obj>) -> String {
    match &g.borrow().kind {
        ObjKind::Callable(c) => match c {
            CallableObj::Null => "null::null".into(),
            CallableObj::Method { obj, name } => {
                let cls = match obj {
                    Value::Class(_) => "GDScript".to_string(),
                    o => {
                        if let Some(c) = class_of(o) {
                            // SAFETY: as above.
                            let k = unsafe { class_ref(&c) };
                            if k.is_script {
                                k.name.to_string()
                            } else {
                                k.native.to_string()
                            }
                        } else {
                            native_name(o).to_string()
                        }
                    }
                };
                format!("{cls}::{}", name.as_str())
            }
            CallableObj::Lambda { name, .. } => {
                if name.is_empty() {
                    "<anonymous lambda>".into()
                } else {
                    format!("{}(lambda)", name.as_str())
                }
            }
            CallableObj::Native { name, .. } => name.to_string(),
            CallableObj::Bound { inner, .. } | CallableObj::Unbound { inner, .. } => match inner {
                Value::Callable(i) => callable_str(i),
                _ => "?".into(),
            },
        },
        _ => "?".into(),
    }
}

// ---- operators ----------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    Shl,
    Shr,
    BitAnd,
    BitOr,
    BitXor,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    In,
}

impl Op {
    pub fn text(self) -> &'static str {
        match self {
            Op::Add => "+",
            Op::Sub => "-",
            Op::Mul => "*",
            Op::Div => "/",
            Op::Mod => "%",
            Op::Pow => "**",
            Op::Shl => "<<",
            Op::Shr => ">>",
            Op::BitAnd => "&",
            Op::BitOr => "|",
            Op::BitXor => "^",
            Op::Eq => "==",
            Op::Ne => "!=",
            Op::Lt => "<",
            Op::Le => "<=",
            Op::Gt => ">",
            Op::Ge => ">=",
            Op::In => "in",
        }
    }
}

pub fn invalid_operands(op: Op, a: &Value, b: &Value) -> Value {
    err(format!("Invalid operands '{}' and '{}' in operator '{}'.", type_name(a), type_name(b), op.text()))
}

fn int_pow(mut b: i64, mut e: i64) -> i64 {
    if e < 0 {
        return 0;
    }
    let mut r: i64 = 1;
    while e > 0 {
        if e & 1 == 1 {
            r = r.wrapping_mul(b);
        }
        b = b.wrapping_mul(b);
        e >>= 1;
    }
    r
}

/// A binary operator on two values.
pub fn binop(rt: &mut Runtime, op: Op, a: &Value, b: &Value) -> R<Value> {
    use Value::*;
    match (op, a, b) {
        (Op::Eq, ..) => return eq_op(a, b).map(Bool),
        (Op::Ne, ..) => return eq_op(a, b).map(|x| Bool(!x)),
        (Op::In, ..) => return contains(rt, b, a).map(Bool),
        _ => {}
    }
    Ok(match (a, b) {
        (Int(x), Int(y)) => {
            let (x, y) = (*x, *y);
            match op {
                Op::Add => Int(x.wrapping_add(y)),
                Op::Sub => Int(x.wrapping_sub(y)),
                Op::Mul => Int(x.wrapping_mul(y)),
                Op::Div => {
                    if y == 0 {
                        return Err(err("Division by zero error in operator '/'."));
                    }
                    Int(x.wrapping_div(y))
                }
                Op::Mod => {
                    if y == 0 {
                        return Err(err("Modulo by zero error in operator '%'."));
                    }
                    Int(x.wrapping_rem(y))
                }
                Op::Pow => Int(int_pow(x, y)),
                Op::Shl => {
                    if y < 0 {
                        return Err(err("Invalid operands for bit shifting. Only positive operands are supported."));
                    }
                    Int(if y >= 64 { 0 } else { x.wrapping_shl(y as u32) })
                }
                Op::Shr => {
                    if y < 0 {
                        return Err(err("Invalid operands for bit shifting. Only positive operands are supported."));
                    }
                    Int(if y >= 64 { if x < 0 { -1 } else { 0 } } else { x >> y })
                }
                Op::BitAnd => Int(x & y),
                Op::BitOr => Int(x | y),
                Op::BitXor => Int(x ^ y),
                Op::Lt => Bool(x < y),
                Op::Le => Bool(x <= y),
                Op::Gt => Bool(x > y),
                Op::Ge => Bool(x >= y),
                _ => unreachable!(),
            }
        }
        (Int(_) | Float(_), Int(_) | Float(_)) => {
            let (x, y) = (a.as_f64().unwrap(), b.as_f64().unwrap());
            match op {
                Op::Add => Float(x + y),
                Op::Sub => Float(x - y),
                Op::Mul => Float(x * y),
                Op::Div => Float(x / y),
                Op::Pow => Float(x.powf(y)),
                Op::Lt => Bool(x < y),
                Op::Le => Bool(x <= y),
                Op::Gt => Bool(x > y),
                Op::Ge => Bool(x >= y),
                _ => return Err(invalid_operands(op, a, b)),
            }
        }
        (Bool(x), Bool(y)) => match op {
            Op::Lt => Bool(!*x & *y),
            Op::Le => Bool(x <= y),
            Op::Gt => Bool(*x & !*y),
            Op::Ge => Bool(x >= y),
            _ => return Err(invalid_operands(op, a, b)),
        },
        (Str(x) | StrName(x), _) if op == Op::Mod => return crate::format::format_op(rt, x, b),
        (Str(x) | StrName(x), Str(y) | StrName(y)) => match op {
            Op::Add => Value::Str(GStr::concat2(x, y)),
            Op::Lt => Bool(x.as_str() < y.as_str()),
            Op::Le => Bool(x.as_str() <= y.as_str()),
            Op::Gt => Bool(x.as_str() > y.as_str()),
            Op::Ge => Bool(x.as_str() >= y.as_str()),
            _ => return Err(invalid_operands(op, a, b)),
        },
        (Array(x), Array(y)) => match op {
            Op::Add => {
                let (mut items, elem) = with_array(x, |a| (a.items.clone(), a.elem.clone()));
                let (more, elem2) = with_array(y, |a| (a.items.clone(), a.elem.clone()));
                items.extend(more);
                let elem = if elem == elem2 { elem } else { None };
                new_array(items, elem)
            }
            Op::Lt | Op::Le | Op::Gt | Op::Ge => {
                let (xs, ys) = (with_array(x, |a| a.items.clone()), with_array(y, |a| a.items.clone()));
                for (p, q) in xs.iter().zip(&ys) {
                    if !variant_eq(p, q) {
                        let lt = truthy(&binop(rt, Op::Lt, p, q)?);
                        return Ok(Bool(match op {
                            Op::Lt | Op::Le => lt,
                            _ => !lt,
                        }));
                    }
                }
                Bool(match op {
                    Op::Lt => xs.len() < ys.len(),
                    Op::Le => xs.len() <= ys.len(),
                    Op::Gt => xs.len() > ys.len(),
                    _ => xs.len() >= ys.len(),
                })
            }
            _ => return Err(invalid_operands(op, a, b)),
        },
        (Packed(x), Packed(y)) if op == Op::Add => {
            let (kx, ky) = (with_packed(x, |p| p.kind()), with_packed(y, |p| p.kind()));
            if kx != ky {
                return Err(invalid_operands(op, a, b));
            }
            let mut items = with_packed(x, |p| p.to_values());
            items.extend(with_packed(y, |p| p.to_values()));
            new_packed(crate::builtins::packed::from_values(rt, kx, &items)?)
        }
        (Object(_), Object(_)) | (Object(_), Nil) | (Nil, Object(_)) if matches!(op, Op::Lt | Op::Le | Op::Gt | Op::Ge) => {
            return Err(invalid_operands(op, a, b));
        }
        _ => {
            if let Some(r) = crate::bind::host_binop(rt, op, a, b) {
                return r;
            }
            return Err(invalid_operands(op, a, b));
        }
    })
}

/// `==` with Godot's errors for type pairs without equality.
pub fn eq_op(a: &Value, b: &Value) -> R<bool> {
    if !eq_defined(a, b) {
        return Err(invalid_operands(Op::Eq, a, b));
    }
    Ok(match (a, b) {
        (Value::Bool(x), _) if !matches!(b, Value::Bool(_)) => b.as_f64().is_some_and(|y| (*x as i64 as f64) == y),
        (_, Value::Bool(y)) if !matches!(a, Value::Bool(_)) => a.as_f64().is_some_and(|x| (*y as i64 as f64) == x),
        (Value::Str(x) | Value::StrName(x) | Value::NodePath(x), Value::Str(y) | Value::StrName(y) | Value::NodePath(y)) => {
            x.as_str() == y.as_str()
        }
        _ => variant_eq(a, b),
    })
}

pub fn neg(a: &Value) -> R<Value> {
    Ok(match a {
        Value::Int(i) => Value::Int(i.wrapping_neg()),
        Value::Float(f) => Value::Float(-f),
        _ => match crate::bind::host_unop(a, "neg") {
            Some(r) => return r,
            None => return Err(err(format!("Invalid operand of type '{}' in unary operator '-'.", type_name(a)))),
        },
    })
}

pub fn pos(a: &Value) -> R<Value> {
    match a {
        Value::Int(_) | Value::Float(_) => Ok(a.clone()),
        Value::Host(_) => Ok(a.clone()),
        _ => Err(err(format!("Invalid operand of type '{}' in unary operator '+'.", type_name(a)))),
    }
}

pub fn bit_not(a: &Value) -> R<Value> {
    match a {
        Value::Int(i) => Ok(Value::Int(!i)),
        _ => Err(err(format!("Invalid operand of type '{}' in unary operator '~'.", type_name(a)))),
    }
}

/// `needle in hay`.
pub fn contains(rt: &mut Runtime, hay: &Value, needle: &Value) -> R<bool> {
    Ok(match hay {
        Value::Array(g) => with_array(g, |a| a.items.clone()).iter().any(|x| eq_defined(x, needle) && variant_eq(x, needle) || matches!((x, needle), (Value::Str(_) | Value::StrName(_), Value::Str(_) | Value::StrName(_)) if x.as_text() == needle.as_text())),
        Value::Dict(g) => dict_get(g, needle).is_some(),
        Value::Packed(g) => with_packed(g, |p| p.to_values()).iter().any(|x| variant_eq(x, needle)),
        Value::Str(s) | Value::StrName(s) => match needle.as_text() {
            Some(n) => s.contains(n),
            None => return Err(invalid_operands(Op::In, needle, hay)),
        },
        Value::Object(_) => match needle.as_text() {
            Some(n) => crate::lang::has_property(rt, hay, n),
            None => return Err(invalid_operands(Op::In, needle, hay)),
        },
        _ => return Err(invalid_operands(Op::In, needle, hay)),
    })
}

// ---- conversions --------------------------------------------------------------------------------

/// `Variant::can_convert_strict(from, to)` for the types GDScript assignments convert between.
pub fn can_convert_strict(from: i64, to: i64) -> bool {
    use vt::*;
    let packed = |t: i64| (29..39).contains(&t);
    match to {
        BOOL => matches!(from, INT | FLOAT),
        INT => matches!(from, BOOL | FLOAT),
        FLOAT => matches!(from, BOOL | INT),
        STRING => matches!(from, NODE_PATH | STRING_NAME),
        STRING_NAME => from == STRING,
        NODE_PATH => matches!(from, STRING),
        ARRAY => packed(from),
        t if packed(t) => from == ARRAY,
        COLOR => matches!(from, STRING | INT),
        _ => crate::bind::host_can_convert(from, to),
    }
}

/// The conversion `Variant::construct(to, [v])` does for the pairs [`can_convert_strict`]
/// allows.
pub fn convert_to(rt: &mut Runtime, v: &Value, to: i64) -> R<Value> {
    use vt::*;
    Ok(match (to, v) {
        (BOOL, _) => Value::Bool(truthy(v)),
        (INT, Value::Float(f)) => Value::Int(float_to_int(*f)),
        (INT, Value::Bool(b)) => Value::Int(*b as i64),
        (FLOAT, Value::Int(i)) => Value::Float(*i as f64),
        (FLOAT, Value::Bool(b)) => Value::Float(*b as i64 as f64),
        (STRING, _) => Value::Str(v.as_text().map(GStr::from).unwrap_or_else(|| GStr::from(stringify(rt, v)))),
        (STRING_NAME, _) => Value::StrName(v.as_text().map(GStr::from).unwrap_or_else(|| GStr::from(stringify(rt, v)))),
        (NODE_PATH, _) => Value::NodePath(v.as_text().map(GStr::from).unwrap_or_else(|| GStr::from(stringify(rt, v)))),
        (ARRAY, Value::Packed(g)) => new_array(with_packed(g, |p| p.to_values()), None),
        (t, Value::Array(g)) if (29..39).contains(&t) => {
            let items = with_array(g, |a| a.items.clone());
            new_packed(crate::builtins::packed::from_values(rt, PackedKind::ALL[(t - 29) as usize], &items)?)
        }
        _ => match crate::bind::host_convert(rt, v, to) {
            Some(r) => return r,
            None => v.clone(),
        },
    })
}

/// C++'s `(int64_t)double` as Godot's targets do it (saturating, NaN to the minimum).
pub fn float_to_int(f: f64) -> i64 {
    if f.is_nan() {
        return i64::MIN;
    }
    f as i64
}

/// Whether `v` satisfies type `t` exactly (no conversion).
pub fn type_matches(rt: &Runtime, v: &Value, t: &TypeSpec) -> bool {
    match t {
        TypeSpec::Variant => true,
        TypeSpec::Void | TypeSpec::Nil => v.is_nil(),
        TypeSpec::Builtin(id) => v.type_id() == *id,
        TypeSpec::Enum(_) => matches!(v, Value::Int(_)),
        TypeSpec::Array(e) => match v {
            Value::Array(g) => with_array(g, |a| a.elem.as_deref() == Some(&**e) || (e.is_variant() && a.elem.is_none())),
            _ => false,
        },
        TypeSpec::Dict(k, w) => match v {
            Value::Dict(g) => with_dict(g, |d| {
                let kk = d.key.as_deref().cloned().unwrap_or(TypeSpec::Variant);
                let vv = d.val.as_deref().cloned().unwrap_or(TypeSpec::Variant);
                kk == **k && vv == **w
            }),
            _ => false,
        },
        TypeSpec::Object(c) => match v {
            Value::Nil => true,
            Value::Object(_) => class_of(v).is_some_and(|k| crate::types::class_inherits(&k, c)) || object_is_native(rt, v, c),
            Value::Class(_) => {
                // SAFETY: as above.
                let n = &*unsafe { class_ref(c) }.name;
                n == "Object" || n == "RefCounted" || n == "Resource" || n == "Script" || n == "GDScript"
            }
            _ => false,
        },
        TypeSpec::Meta(_) => matches!(v, Value::Class(_)),
    }
}

/// Native objects without a class object of their own (coroutine states) against `Object`.
fn object_is_native(_rt: &Runtime, v: &Value, c: &Gc<Obj>) -> bool {
    // SAFETY: as above.
    let n = &*unsafe { class_ref(c) }.name;
    class_of(v).is_none() && (n == "Object" || (n == "RefCounted" && matches!(v, Value::Object(_))))
}

/// The value a typed variable, parameter or return stores for `v`: `v` itself, a strict
/// conversion of it, or an error with Godot's message.
pub fn coerce(rt: &mut Runtime, v: Value, t: &TypeSpec, what: Coerce) -> R<Value> {
    if type_matches(rt, &v, t) {
        return Ok(v);
    }
    match t {
        TypeSpec::Builtin(id) => {
            let from = v.type_id();
            if can_convert_strict(from, *id) {
                return convert_to(rt, &v, *id);
            }
        }
        TypeSpec::Enum(_) if matches!(v, Value::Float(_)) => return convert_to(rt, &v, vt::INT),
        TypeSpec::Array(e) => {
            if let Value::Array(g) = &v {
                let untyped = with_array(g, |a| a.elem.is_none());
                if untyped && what == Coerce::Literal {
                    let items = with_array(g, |a| a.items.clone());
                    let mut out = Vec::with_capacity(items.len());
                    for x in items {
                        out.push(coerce(rt, x, e, Coerce::Literal)?);
                    }
                    return Ok(new_array(out, Some(e.clone())));
                }
                let have = with_array(g, |a| a.elem.as_deref().map_or("Array".to_string(), |t| format!("Array[{}]", t.name())));
                return Err(err(what.typed_container_msg(&have, &t.name())));
            }
        }
        TypeSpec::Dict(k, w) => {
            if let Value::Dict(g) = &v {
                let untyped = with_dict(g, |d| d.key.is_none() && d.val.is_none());
                if untyped && what == Coerce::Literal {
                    let es = dict_entries(g);
                    let out = new_dict(Some(k.clone()), Some(w.clone()));
                    let Value::Dict(og) = &out else { unreachable!() };
                    for (kk, vv) in es {
                        let kk = coerce(rt, kk, k, Coerce::Literal)?;
                        let vv = coerce(rt, vv, w, Coerce::Literal)?;
                        dict_set(og, kk, vv);
                    }
                    return Ok(out);
                }
                let have = with_dict(g, |d| {
                    if d.key.is_none() && d.val.is_none() {
                        return "Dictionary".to_string();
                    }
                    format!(
                        "Dictionary[{}, {}]",
                        d.key.as_deref().map_or("Variant".to_string(), |t| t.name()),
                        d.val.as_deref().map_or("Variant".to_string(), |t| t.name())
                    )
                });
                return Err(err(what.typed_container_msg(&have, &t.name())));
            }
        }
        _ => {}
    }
    if is_freed(&v) && matches!(t, TypeSpec::Object(_)) {
        return Err(err("Trying to assign invalid previously freed instance."));
    }
    Err(err(what.msg(&type_name(&v), &t.name())))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Coerce {
    Assign,
    /// An array / dictionary literal or untyped container assigned to a typed one (converted).
    Literal,
}

impl Coerce {
    fn msg(self, from: &str, to: &str) -> String {
        format!("Trying to assign value of type '{from}' to a variable of type '{to}'.")
    }
    fn typed_container_msg(self, from: &str, to: &str) -> String {
        format!("Trying to assign an array of type \"{from}\" to a variable of type \"{to}\".")
            .replace("an array of type \"Dictionary", "a dictionary of type \"Dictionary")
    }
}

/// Element equality inside containers: like `==`, but a String never equals a StringName.
fn elem_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Str(_), Value::StrName(_)) | (Value::StrName(_), Value::Str(_)) => false,
        _ => variant_eq(a, b),
    }
}
