//! The language built-ins: utility functions (`@GlobalScope`, `@GDScript`), the builtin types'
//! constructors and methods, the `Object` / `RefCounted` base classes, global constants.
//! Every native is a `lumen_bind` declaration; the tables here only say where each lives.

pub mod array;
pub mod callable;
pub mod dict;
pub mod object;
pub mod packed;
pub mod string;
pub mod utility;

use std::collections::HashMap;
use std::rc::Rc;

use lumen_vm::heap::Gc;

use crate::bind;
use crate::class::{class_ref, ClassObj};
use crate::obj::{CallableObj, Obj, PackedKind};
use crate::ops::{self, err, R};
use crate::runtime::Runtime;
use crate::types::{self, TypeSpec};
use crate::value::{vt, Value};

pub const CONNECT_DEFERRED: i64 = 1;
pub const CONNECT_ONE_SHOT: i64 = 4;

/// Install the built-ins into a fresh runtime.
pub fn install(rt: &mut Runtime) {
    bind::install_globals::<utility::gd_utility::Module>(rt);
    let tables: [(i64, HashMap<Rc<str>, Value>); 4] = [
        (vt::STRING, bind::method_table::<string::string_methods::Module>()),
        (vt::ARRAY, bind::method_table::<array::array_methods::Module>()),
        (vt::DICTIONARY, bind::method_table::<dict::dict_methods::Module>()),
        (vt::CALLABLE, bind::method_table::<callable::callable_methods::Module>()),
    ];
    for (id, t) in tables {
        rt.builtin_methods.insert(id, t);
    }
    let s = rt.builtin_methods[&vt::STRING].clone();
    rt.builtin_methods.insert(vt::STRING_NAME, s.clone());
    rt.builtin_methods.insert(vt::NODE_PATH, s);
    rt.builtin_methods.insert(vt::SIGNAL, bind::method_table::<callable::signal_methods::Module>());
    let p = bind::method_table::<packed::packed_methods::Module>();
    for k in PackedKind::ALL {
        rt.builtin_methods.insert(k.type_id(), p.clone());
    }
    let objm = bind::method_table::<object::object_methods::Module>();
    rt.builtin_methods.insert(vt::OBJECT, objm.clone());
    rt.string_statics = bind::method_table::<string::string_statics::Module>();

    // Native base classes.
    let mut o = ClassObj::native("Object", None);
    o.natives = objm.clone();
    let og = rt.add_class(o);
    let mut r = ClassObj::native("RefCounted", Some(og.clone()));
    r.ref_counted = true;
    for (n, f) in bind::method_table::<object::refcounted_methods::Module>() {
        r.natives.insert(n, f);
    }
    let rg = rt.add_class(r);
    rt.add_class(ClassObj::native("Resource", Some(rg)));
    let mut node = ClassObj::native("Node", Some(og.clone()));
    for (n, f) in bind::method_table::<object::node_methods::Module>() {
        node.natives.insert(n, f);
    }
    rt.add_class(node);
    // Builtin types as classes (constructors and static methods).
    for name in [
        "bool", "int", "float", "String", "StringName", "NodePath", "Array", "Dictionary", "Callable", "Signal", "PackedByteArray", "PackedInt32Array",
        "PackedInt64Array", "PackedFloat32Array", "PackedFloat64Array", "PackedStringArray", "PackedVector2Array", "PackedVector3Array",
        "PackedColorArray", "PackedVector4Array",
    ] {
        let mut k = ClassObj::native(name, None);
        k.is_script = false;
        let g = rt.add_class(k);
        rt.set_global(name, Value::Class(g));
    }
    for name in ["Object", "RefCounted", "Resource", "Node"] {
        if let Some(c) = rt.class(name) {
            rt.set_global(name, Value::Class(c));
        }
    }
}

/// Make a constant container (and the containers in it) read-only.
pub fn make_read_only(v: &Value) {
    match v {
        Value::Array(g) => {
            let items = ops::with_array_mut(g, |a| {
                a.read_only = true;
                a.items.clone()
            });
            items.iter().for_each(make_read_only);
        }
        Value::Dict(g) => {
            let es = ops::with_dict_mut(g, |d| {
                d.read_only = true;
                d.map.iter().map(|e| e.val.clone()).collect::<Vec<_>>()
            });
            es.iter().for_each(make_read_only);
        }
        _ => {}
    }
}

/// Whether `name` is a global identifier (utility function, global class or constant).
pub fn is_global_name(rt: &Runtime, name: &str) -> bool {
    rt.global_map.contains_key(name) || global_constant(name).is_some() || rt.classes.contains_key(name) || rt.global_scripts.contains_key(name)
}

/// How `SHADOWED_GLOBAL_IDENTIFIER` names a global.
pub fn global_kind(rt: &Runtime, name: &str) -> &'static str {
    if rt.global_scripts.contains_key(name) {
        return "global class";
    }
    if vt::by_name(name).is_some() || matches!(name, "Array" | "Dictionary") {
        return "built-in type";
    }
    if rt.classes.contains_key(name) {
        return "native class";
    }
    if utility_info(name).is_some() || rt.global_map.contains_key(name) {
        return "built-in function";
    }
    "global constant"
}

/// Properties of native base classes (`Object`, `Node`).
pub type NativeGetter = fn(&mut Runtime, &Value) -> R<Value>;

pub fn native_property(native: &str, name: &str) -> Option<NativeGetter> {
    let _ = native;
    match name {
        "script" => Some(|_, obj| Ok(ops::class_of(obj).map(Value::Class).unwrap_or_default())),
        _ => None,
    }
}

pub fn native_property_set(_rt: &mut Runtime, _obj: &Value, _name: &str, _val: Value) -> R<bool> {
    Ok(false)
}

/// Global constants (`@GlobalScope` and `@GDScript`).
pub fn global_constant(name: &str) -> Option<Value> {
    Some(match name {
        "PI" => Value::Float(std::f64::consts::PI),
        "TAU" => Value::Float(std::f64::consts::TAU),
        "INF" => Value::Float(f64::INFINITY),
        "NAN" => Value::Float(f64::NAN),
        "TYPE_MAX" => Value::Int(vt::MAX),
        "OK" => Value::Int(0),
        "CONNECT_DEFERRED" => Value::Int(1),
        "CONNECT_PERSIST" => Value::Int(2),
        "CONNECT_ONE_SHOT" => Value::Int(4),
        "CONNECT_REFERENCE_COUNTED" => Value::Int(8),
        "CONNECT_APPEND_SOURCE_OBJECT" => Value::Int(16),
        "NOTIFICATION_POSTINITIALIZE" => Value::Int(0),
        "NOTIFICATION_PREDELETE" => Value::Int(1),
        "METHOD_FLAG_NORMAL" => Value::Int(1),
        "METHOD_FLAG_EDITOR" => Value::Int(2),
        "METHOD_FLAG_CONST" => Value::Int(4),
        "METHOD_FLAG_VIRTUAL" => Value::Int(8),
        "METHOD_FLAG_VARARG" => Value::Int(16),
        "METHOD_FLAG_STATIC" => Value::Int(32),
        "METHOD_FLAG_OBJECT_CORE" => Value::Int(64),
        "METHOD_FLAG_VIRTUAL_REQUIRED" => Value::Int(128),
        "METHOD_FLAGS_DEFAULT" => Value::Int(1),
        "CLOCKWISE" => Value::Int(0),
        "COUNTERCLOCKWISE" => Value::Int(1),
        "HORIZONTAL" => Value::Int(0),
        "VERTICAL" => Value::Int(1),
        n => {
            for (prefix, names) in ENUM_TABLES {
                if let Some(rest) = n.strip_prefix(prefix) {
                    if let Some(i) = names.iter().position(|x| *x == rest) {
                        return Some(Value::Int(i as i64));
                    }
                }
            }
            if let Some(t) = n.strip_prefix("TYPE_") {
                let i = vt::NAMES.iter().position(|x| type_const_name(x) == t)?;
                return Some(Value::Int(i as i64));
            }
            if let Some(h) = n.strip_prefix("PROPERTY_HINT_") {
                return PROPERTY_HINTS.iter().position(|x| *x == h).map(|i| Value::Int(i as i64));
            }
            if let Some(u) = n.strip_prefix("PROPERTY_USAGE_") {
                return property_usage(u).map(Value::Int);
            }
            return None;
        }
    })
}

/// `TYPE_*` constant suffix of a type name (`PackedInt32Array` → `PACKED_INT32_ARRAY`).
fn type_const_name(n: &str) -> String {
    match n {
        "Nil" => return "NIL".into(),
        "Vector2i" => return "VECTOR2I".into(),
        "Vector3i" => return "VECTOR3I".into(),
        "Vector4i" => return "VECTOR4I".into(),
        "Rect2i" => return "RECT2I".into(),
        "Transform2D" => return "TRANSFORM2D".into(),
        "Transform3D" => return "TRANSFORM3D".into(),
        "AABB" => return "AABB".into(),
        "RID" => return "RID".into(),
        "StringName" => return "STRING_NAME".into(),
        "NodePath" => return "NODE_PATH".into(),
        _ => {}
    }
    let mut out = String::new();
    let cs: Vec<char> = n.chars().collect();
    for (i, c) in cs.iter().enumerate() {
        if c.is_uppercase() && i > 0 && (cs[i - 1].is_lowercase() || cs[i - 1].is_ascii_digit()) {
            out.push('_');
        }
        out.push(c.to_ascii_uppercase());
    }
    out
}

pub const PROPERTY_HINTS: &[&str] = &[
    "NONE", "RANGE", "ENUM", "ENUM_SUGGESTION", "EXP_EASING", "LINK", "FLAGS", "LAYERS_2D_RENDER", "LAYERS_2D_PHYSICS", "LAYERS_2D_NAVIGATION",
    "LAYERS_3D_RENDER", "LAYERS_3D_PHYSICS", "LAYERS_3D_NAVIGATION", "FILE", "DIR", "GLOBAL_FILE", "GLOBAL_DIR", "RESOURCE_TYPE", "MULTILINE_TEXT",
    "EXPRESSION", "PLACEHOLDER_TEXT", "COLOR_NO_ALPHA", "OBJECT_ID", "TYPE_STRING", "NODE_PATH_TO_EDITED_NODE", "OBJECT_TOO_BIG",
    "NODE_PATH_VALID_TYPES", "SAVE_FILE", "GLOBAL_SAVE_FILE", "INT_IS_OBJECTID", "INT_IS_POINTER", "ARRAY_TYPE", "LOCALE_ID", "LOCALIZABLE_STRING",
    "NODE_TYPE", "HIDE_QUATERNION_EDIT", "PASSWORD", "LAYERS_AVOIDANCE", "DICTIONARY_TYPE", "TOOL_BUTTON", "ONESHOT", "NO_NODEPATH", "GROUP_ENABLE",
    "INPUT_NAME", "FILE_PATH", "AUDIO_BUS", "MAX",
];

fn property_usage(n: &str) -> Option<i64> {
    const FLAGS: &[&str] = &[
        "", "STORAGE", "EDITOR", "INTERNAL", "CHECKABLE", "CHECKED", "GROUP", "CATEGORY", "SUBGROUP", "CLASS_IS_BITFIELD", "NO_INSTANCE_STATE",
        "RESTART_IF_CHANGED", "SCRIPT_VARIABLE", "STORE_IF_NULL", "UPDATE_ALL_IF_MODIFIED", "SCRIPT_DEFAULT_VALUE", "CLASS_IS_ENUM", "NIL_IS_VARIANT",
        "ARRAY", "ALWAYS_DUPLICATE", "NEVER_DUPLICATE", "HIGH_END_GFX", "NODE_PATH_FROM_SCENE_ROOT", "RESOURCE_NOT_PERSISTENT", "KEYING_INCREMENTS",
        "DEFERRED_SET_RESOURCE", "EDITOR_INSTANTIATE_OBJECT", "EDITOR_BASIC_SETTING", "READ_ONLY", "SECRET",
    ];
    match n {
        "NONE" => Some(0),
        "DEFAULT" => Some(6),
        "NO_EDITOR" => Some(2),
        _ => FLAGS.iter().position(|f| *f == n && !f.is_empty()).map(|i| 1i64 << i),
    }
}

/// Arity and return type of the utility functions the analyzer checks: (min, max, return).
pub fn utility_info(name: &str) -> Option<(usize, Option<usize>, TypeSpec)> {
    let v = TypeSpec::Variant;
    Some(match name {
        "print" | "prints" | "printt" | "printraw" | "printerr" | "print_rich" | "push_error" | "push_warning" | "print_verbose" => (0, None, TypeSpec::Void),
        "str" => (0, None, types::STRING),
        "len" => (1, Some(1), types::INT),
        "range" => (1, Some(3), TypeSpec::Builtin(vt::ARRAY)),
        "typeof" => (1, Some(1), types::INT),
        "type_string" => (1, Some(1), types::STRING),
        "floor" | "ceil" | "round" | "abs" | "sign" => (1, Some(1), v),
        "floori" | "ceili" | "roundi" | "absi" | "signi" | "posmod" | "randi" | "randi_range" | "wrapi" | "mini" | "maxi" | "clampi" | "snappedi" | "nearest_po2" | "hash" | "ord" => {
            (0, None, types::INT)
        }
        "floorf" | "ceilf" | "roundf" | "absf" | "signf" | "sqrt" | "fmod" | "fposmod" | "randf" | "randf_range" | "wrapf" | "minf" | "maxf" | "clampf" | "snappedf"
        | "lerpf" | "deg_to_rad" | "rad_to_deg" | "sin" | "cos" | "tan" | "asin" | "acos" | "atan" | "atan2" | "exp" | "log" | "pow" | "inverse_lerp" | "remap"
        | "ease" | "smoothstep" | "move_toward" | "lerp_angle" | "pingpong" | "cubic_interpolate" | "sinh" | "cosh" | "tanh" => (0, None, types::FLOAT),
        "is_nan" | "is_inf" | "is_finite" | "is_zero_approx" | "is_equal_approx" | "is_instance_valid" | "is_instance_of" | "is_same" | "type_exists" => (0, None, types::BOOL),
        "char" | "var_to_str" | "error_string" => (1, Some(1), types::STRING),
        _ => return None,
    })
}

/// Builtin constructors evaluated at compile time for constants.
pub fn is_const_constructor(name: &str) -> bool {
    vt::by_name(name).is_some_and(|i| i != vt::OBJECT && i != vt::CALLABLE && i != vt::SIGNAL && i != vt::RID) || matches!(name, "Array" | "Dictionary")
}

/// Utility functions whose calls with constant arguments are constants: they compute a value from
/// their arguments and do nothing else.
pub fn is_const_utility(name: &str) -> bool {
    matches!(
        name,
        "abs" | "absf" | "absi" | "sign" | "signf" | "signi" | "floor" | "floorf" | "floori" | "ceil" | "ceilf" | "ceili" | "round" | "roundf" | "roundi"
            | "sqrt" | "pow" | "exp" | "log" | "sin" | "cos" | "tan" | "sinh" | "cosh" | "tanh" | "asin" | "acos" | "atan" | "atan2" | "fmod" | "fposmod"
            | "deg_to_rad" | "rad_to_deg" | "lerp" | "lerpf" | "inverse_lerp" | "remap" | "smoothstep" | "move_toward" | "ease" | "snapped" | "snappedf"
            | "snappedi" | "wrapf" | "min" | "minf" | "mini" | "max" | "maxf" | "maxi" | "clamp" | "clampf" | "clampi" | "is_nan" | "is_inf" | "is_finite"
            | "is_zero_approx" | "is_equal_approx" | "nearest_po2" | "step_decimals" | "char" | "ord" | "Color8"
    )
}

/// A constant of a builtin or host type (`Vector2.ZERO`, `Color.RED`) at compile time.
pub fn type_constant(rt: &mut Runtime, ty: &str, name: &str) -> Option<Value> {
    let c = rt.class(ty)?;
    // SAFETY: classes are immutable once built.
    let k = unsafe { class_ref(&c) };
    if k.is_script {
        return None;
    }
    k.constants.get(name).cloned()
}

/// Whether `name` is a static method of a non-script class.
pub fn class_static_exists(_rt: &mut Runtime, c: &Gc<Obj>, name: &str) -> bool {
    // SAFETY: as above.
    let k = unsafe { class_ref(c) };
    if name == "new" {
        return true;
    }
    if k.host.as_ref().is_some_and(|h| h.statics.contains_key(name)) {
        return true;
    }
    k.natives.contains_key(name)
}

/// The return type of builtin method `name` on a value of static type `t`.
pub fn builtin_method_ret(t: &TypeSpec, name: &str) -> Option<TypeSpec> {
    let id = match t {
        TypeSpec::Builtin(i) => *i,
        TypeSpec::Array(e) => {
            return Some(match name {
                "size" | "find" | "count" | "rfind" | "bsearch" => types::INT,
                "is_empty" | "has" | "is_read_only" | "is_typed" => types::BOOL,
                "pop_back" | "pop_front" | "front" | "back" | "pick_random" | "get" | "max" | "min" => (**e).clone(),
                "duplicate" | "slice" | "filter" => t.clone(),
                "push_back" | "append" | "clear" | "sort" | "reverse" | "insert" | "remove_at" | "erase" | "fill" | "resize" | "shuffle" => TypeSpec::Void,
                _ => return None,
            })
        }
        TypeSpec::Dict(_, _) => vt::DICTIONARY,
        _ => return None,
    };
    Some(match (id, name) {
        (vt::STRING | vt::STRING_NAME, "length" | "find" | "rfind" | "count" | "to_int" | "hash" | "unicode_at" | "casecmp_to" | "nocasecmp_to") => types::INT,
        (vt::STRING | vt::STRING_NAME, "to_float") => types::FLOAT,
        (vt::STRING | vt::STRING_NAME, "is_empty" | "begins_with" | "ends_with" | "contains" | "is_valid_int" | "is_valid_float" | "is_valid_identifier") => types::BOOL,
        (vt::STRING | vt::STRING_NAME, "split" | "rsplit") => TypeSpec::Builtin(vt::PACKED_BYTE_ARRAY + 5),
        (vt::STRING | vt::STRING_NAME, _) => types::STRING,
        (vt::ARRAY, "size" | "find" | "count") => types::INT,
        (vt::ARRAY, "is_empty" | "has") => types::BOOL,
        (vt::ARRAY, "push_back" | "append" | "clear" | "sort" | "reverse" | "insert" | "remove_at" | "erase") => TypeSpec::Void,
        (vt::ARRAY, "duplicate" | "slice" | "filter" | "map") => TypeSpec::Builtin(vt::ARRAY),
        (vt::DICTIONARY, "size") => types::INT,
        (vt::DICTIONARY, "is_empty" | "has" | "has_all" | "erase") => types::BOOL,
        (vt::DICTIONARY, "keys" | "values") => TypeSpec::Builtin(vt::ARRAY),
        (vt::DICTIONARY, "duplicate") => TypeSpec::Builtin(vt::DICTIONARY),
        (vt::INT, _) | (vt::FLOAT, _) => return None,
        _ => return None,
    })
}

/// The static type of a builtin member (`Vector2.x`).
pub fn builtin_member_type(t: &TypeSpec, name: &str) -> Option<TypeSpec> {
    let TypeSpec::Builtin(id) = t else { return None };
    let n = vt::NAMES.get(*id as usize)?;
    match (*n, name) {
        ("Vector2" | "Vector3" | "Vector4", "x" | "y" | "z" | "w") => Some(types::FLOAT),
        ("Vector2i" | "Vector3i" | "Vector4i", "x" | "y" | "z" | "w") => Some(types::INT),
        ("Color", "r" | "g" | "b" | "a" | "h" | "s" | "v") => Some(types::FLOAT),
        ("Color", "r8" | "g8" | "b8" | "a8") => Some(types::INT),
        _ => None,
    }
}

/// A native method of an object that is not a script instance (a coroutine state).
pub fn object_native(rt: &mut Runtime, obj: &Value, name: &str) -> Option<Value> {
    rt.builtin_methods.get(&vt::OBJECT)?.get(name).cloned().or_else(|| {
        let _ = obj;
        None
    })
}

/// Members of non-instance objects (a coroutine state's `completed` signal).
pub fn object_get(_rt: &mut Runtime, obj: &Value, name: &str) -> R<Value> {
    if name == "completed" {
        return Ok(ops::new_signal(obj.clone(), "completed"));
    }
    Err(err(format!("Invalid access to property or key '{name}' on a base object of type '{}'.", ops::base_desc(obj))))
}

/// A function a class value answers for `name`: `new`, static natives, host statics.
pub fn class_native(rt: &mut Runtime, g: &Gc<Obj>, name: &str) -> Option<Value> {
    // SAFETY: as above.
    let k = unsafe { class_ref(g) };
    if name == "new" {
        if k.host.is_some() || vt::by_name(&k.name).is_some_and(|i| i != vt::OBJECT) || matches!(&*k.name, "Array" | "Dictionary") {
            return None;
        }
        return Some(rt.native("new", class_new, vec![Value::Class(g.clone())]));
    }
    if let Some(h) = &k.host {
        if let Some(f) = h.statics.get(name) {
            return Some(rt.native(name, drop_receiver, vec![f.clone()]));
        }
    }
    if let Some(f) = static_builtin(rt, &k.name, name) {
        return Some(f);
    }
    // Script classes: `get_global_name`, `new` handled; Object methods on the script resource.
    if k.is_script {
        return script_native(rt, name);
    }
    None
}

/// A static function called as a method of its class: the class (argument 0) is dropped.
pub(crate) fn drop_receiver(rt: &mut Runtime, args: &[Value]) -> R<Value> {
    let ups = rt.callee_upvals();
    rt.call_fn(&ups[0], args.get(1..).unwrap_or(&[]))
}

pub(crate) fn class_new(rt: &mut Runtime, args: &[Value]) -> R<Value> {
    let ups = rt.callee_upvals();
    let Some(Value::Class(g)) = ups.first() else { return Err(err("bad class")) };
    // `Class.new` is called as a method: the class itself is argument 0.
    let args = args.get(1..).unwrap_or(&[]);
    // SAFETY: as above.
    if !unsafe { class_ref(g) }.instantiable {
        return Err(err(format!("Cannot construct native class \"{}\".", unsafe { class_ref(g) }.name)));
    }
    crate::lang::instantiate(rt, g, args)
}

fn static_builtin(rt: &mut Runtime, class: &str, name: &str) -> Option<Value> {
    let table = match class {
        "String" => &rt.string_statics,
        _ => return None,
    };
    table.get(name).cloned()
}

fn script_native(rt: &mut Runtime, name: &str) -> Option<Value> {
    rt.builtin_methods.get(&vt::OBJECT)?.get(name).cloned()
}

/// The method `name` of a builtin value (strings, arrays, ...).
pub fn builtin_method(rt: &mut Runtime, v: &Value, name: &str) -> Option<Value> {
    if let Value::Host(_) = v {
        return bind::host_method(v, name);
    }
    let id = v.type_id();
    rt.builtin_methods.get(&id)?.get(name).cloned()
}

/// A property of a class value (`Class.resource_path`).
pub fn class_property(_rt: &mut Runtime, g: &Gc<Obj>, name: &str) -> Option<Value> {
    // SAFETY: as above.
    let k = unsafe { class_ref(g) };
    match name {
        "resource_path" if k.is_script => Some(Value::string(crate::compile::path_display(&k.path))),
        _ => None,
    }
}

/// A property of a builtin value.
pub fn builtin_property(_rt: &mut Runtime, _v: &Value, _name: &str) -> Option<Value> {
    None
}

/// `int(v)` (`None`: no such constructor).
pub fn to_int(v: &Value) -> Option<Value> {
    Some(match v {
        Value::Int(i) => Value::Int(*i),
        Value::Float(f) => Value::Int(ops::float_to_int(*f)),
        Value::Bool(b) => Value::Int(*b as i64),
        Value::Str(s) | Value::StrName(s) => Value::Int(string::to_int(s)),
        _ => return None,
    })
}

/// `float(v)` (`None`: no such constructor).
pub fn to_float(v: &Value) -> Option<Value> {
    Some(match v {
        Value::Int(i) => Value::Float(*i as f64),
        Value::Float(f) => Value::Float(*f),
        Value::Bool(b) => Value::Float(*b as i64 as f64),
        Value::Str(s) | Value::StrName(s) => Value::Float(string::to_float(s)),
        _ => return None,
    })
}

/// `Type(args)` for builtin and host types.
pub fn construct(rt: &mut Runtime, g: &Gc<Obj>, args: &[Value]) -> R<Value> {
    if let Some(r) = bind::host_construct(rt, g, args) {
        return r;
    }
    // SAFETY: as above.
    let name = unsafe { class_ref(g) }.name.clone();
    let bad = || err(format!("Invalid call. Nonexistent constructor of \"{}\" for the given arguments.", name));
    let a0 = args.first();
    Ok(match (&*name, args.len()) {
        ("bool", 0) => Value::Bool(false),
        ("bool", 1) => Value::Bool(ops::truthy(&args[0])),
        ("int", 0) => Value::Int(0),
        ("int", 1) => to_int(&args[0]).ok_or_else(bad)?,
        ("float", 0) => Value::Float(0.0),
        ("float", 1) => to_float(&args[0]).ok_or_else(bad)?,
        ("String", 0) => Value::str(""),
        ("String", 1) => Value::string(ops::stringify(rt, &args[0])),
        ("StringName", 0) => Value::name(""),
        ("StringName", 1) => match a0.and_then(|v| v.as_text()) {
            Some(s) => Value::name(s),
            None => return Err(bad()),
        },
        ("NodePath", 0) => Value::NodePath("".into()),
        ("NodePath", 1) => match a0.and_then(|v| v.as_text()) {
            Some(s) => Value::NodePath(s.into()),
            None => return Err(bad()),
        },
        ("Array", 0) => ops::new_array(Vec::new(), None),
        ("Array", 1) => match &args[0] {
            Value::Array(a) => ops::new_array(ops::with_array(a, |x| x.items.clone()), None),
            Value::Packed(p) => ops::new_array(ops::with_packed(p, |x| x.to_values()), None),
            _ => return Err(bad()),
        },
        ("Array", 4) => {
            let items = ops::array_items(&args[0]).ok_or_else(bad)?;
            let ty = typed_spec(rt, &args[1], &args[2], &args[3]);
            let arr = ops::new_array(Vec::new(), ty.clone().map(Rc::new));
            let Value::Array(g2) = &arr else { unreachable!() };
            for it in items {
                let v = match &ty {
                    Some(t) => array::typed_value(rt, it, t)?,
                    None => it,
                };
                ops::with_array_mut(g2, |a| a.items.push(v));
            }
            arr
        }
        ("Dictionary", 0) => ops::new_dict(None, None),
        ("Dictionary", 1) => match &args[0] {
            Value::Dict(d) => {
                let out = ops::new_dict(None, None);
                let Value::Dict(og) = &out else { unreachable!() };
                for (k, v) in ops::dict_entries(d) {
                    ops::dict_set(og, k, v);
                }
                out
            }
            _ => return Err(bad()),
        },
        ("Callable", 0) => ops::new_callable(CallableObj::Null),
        ("Callable", 2) => match args[1].as_text() {
            Some(n) => ops::new_callable(CallableObj::Method { obj: args[0].clone(), name: n.into() }),
            None => return Err(bad()),
        },
        ("Signal", 0) => ops::new_signal(Value::Nil, ""),
        ("Signal", 2) => match args[1].as_text() {
            Some(n) => ops::new_signal(args[0].clone(), n),
            None => return Err(bad()),
        },
        (n, _) if PackedKind::by_name(n).is_some() => {
            let k = PackedKind::by_name(n).unwrap();
            match args.len() {
                0 => ops::new_packed(crate::obj::PackedObj::empty(k)),
                1 => {
                    let items = match &args[0] {
                        Value::Array(a) => ops::with_array(a, |x| x.items.clone()),
                        Value::Packed(p) => ops::with_packed(p, |x| x.to_values()),
                        _ => return Err(bad()),
                    };
                    ops::new_packed(packed::from_values(rt, k, &items)?)
                }
                _ => return Err(bad()),
            }
        }
        ("Object" | "RefCounted", _) => return Err(err("Invalid constructor \"Object()\", use \"Object.new()\" instead.")),
        _ => return Err(bad()),
    })
}

/// The element type of `Array(base, type, class_name, script)`.
fn typed_spec(rt: &mut Runtime, ty: &Value, class_name: &Value, script: &Value) -> Option<TypeSpec> {
    let id = ty.as_int()?;
    if id == vt::NIL {
        return None;
    }
    if id == vt::OBJECT {
        if let Value::Class(c) = script {
            return Some(TypeSpec::Object(c.clone()));
        }
        let n = class_name.as_text()?;
        return rt.class(n).map(TypeSpec::Object);
    }
    Some(TypeSpec::Builtin(id))
}

/// Casts `as` allows beyond strict conversions (numbers and strings).
pub fn can_cast(from: i64, to: i64) -> bool {
    let num = |t| t == vt::INT || t == vt::FLOAT || t == vt::BOOL;
    (num(from) && num(to)) || (to == vt::STRING && from != vt::OBJECT && from != vt::NIL)
}

pub fn convert_any(rt: &mut Runtime, v: &Value, to: i64) -> R<Value> {
    ops::convert_to(rt, v, to)
}

/// `@GlobalScope` enums whose values count up from 0: (constant prefix, value names).
const ENUM_TABLES: &[(&str, &[&str])] = &[
    ("SIDE_", &["LEFT", "TOP", "RIGHT", "BOTTOM"]),
    ("CORNER_", &["TOP_LEFT", "TOP_RIGHT", "BOTTOM_RIGHT", "BOTTOM_LEFT"]),
    ("HORIZONTAL_ALIGNMENT_", &["LEFT", "CENTER", "RIGHT", "FILL"]),
    ("VERTICAL_ALIGNMENT_", &["TOP", "CENTER", "BOTTOM", "FILL"]),
    ("EULER_ORDER_", &["XYZ", "XZY", "YXZ", "YZX", "ZXY", "ZYX"]),
    (
        "OP_",
        &[
            "EQUAL", "NOT_EQUAL", "LESS", "LESS_EQUAL", "GREATER", "GREATER_EQUAL", "ADD", "SUBTRACT", "MULTIPLY", "DIVIDE", "NEGATE", "POSITIVE", "MODULE",
            "POWER", "SHIFT_LEFT", "SHIFT_RIGHT", "BIT_AND", "BIT_OR", "BIT_XOR", "BIT_NEGATE", "AND", "OR", "XOR", "NOT", "IN", "MAX",
        ],
    ),
    (
        "",
        &[
            "OK", "FAILED", "ERR_UNAVAILABLE", "ERR_UNCONFIGURED", "ERR_UNAUTHORIZED", "ERR_PARAMETER_RANGE_ERROR", "ERR_OUT_OF_MEMORY", "ERR_FILE_NOT_FOUND",
            "ERR_FILE_BAD_DRIVE", "ERR_FILE_BAD_PATH", "ERR_FILE_NO_PERMISSION", "ERR_FILE_ALREADY_IN_USE", "ERR_FILE_CANT_OPEN", "ERR_FILE_CANT_WRITE",
            "ERR_FILE_CANT_READ", "ERR_FILE_UNRECOGNIZED", "ERR_FILE_CORRUPT", "ERR_FILE_MISSING_DEPENDENCIES", "ERR_FILE_EOF", "ERR_CANT_OPEN", "ERR_CANT_CREATE",
            "ERR_QUERY_FAILED", "ERR_ALREADY_IN_USE", "ERR_LOCKED", "ERR_TIMEOUT", "ERR_CANT_CONNECT", "ERR_CANT_RESOLVE", "ERR_CONNECTION_ERROR",
            "ERR_CANT_ACQUIRE_RESOURCE", "ERR_CANT_FORK", "ERR_INVALID_DATA", "ERR_INVALID_PARAMETER", "ERR_ALREADY_EXISTS", "ERR_DOES_NOT_EXIST",
            "ERR_DATABASE_CANT_READ", "ERR_DATABASE_CANT_WRITE", "ERR_COMPILATION_FAILED", "ERR_METHOD_NOT_FOUND", "ERR_LINK_FAILED", "ERR_SCRIPT_FAILED",
            "ERR_CYCLIC_LINK", "ERR_INVALID_DECLARATION", "ERR_DUPLICATE_SYMBOL", "ERR_PARSE_ERROR", "ERR_BUSY", "ERR_SKIP", "ERR_HELP", "ERR_BUG",
            "ERR_PRINTER_ON_FIRE",
        ],
    ),
];

/// Whether a type annotation names an engine enum: one of `@GlobalScope`, `Variant.Type`,
/// `Variant.Operator` or `VectorN.Axis`. Their values are plain `int`s here.
pub fn is_engine_enum(path: &[std::rc::Rc<str>]) -> bool {
    match path {
        [name] => is_global_enum(name),
        [first, second] => (&**first == "Variant" && matches!(&**second, "Type" | "Operator")) || (&**second == "Axis" && first.starts_with("Vector")),
        _ => false,
    }
}

/// Names of `@GlobalScope` enum types (their values are plain `int`s here).
pub fn is_global_enum(name: &str) -> bool {
    matches!(
        name,
        "Side"
            | "Corner"
            | "Orientation"
            | "ClockDirection"
            | "HorizontalAlignment"
            | "VerticalAlignment"
            | "InlineAlignment"
            | "EulerOrder"
            | "Key"
            | "KeyModifierMask"
            | "KeyLocation"
            | "MouseButton"
            | "MouseButtonMask"
            | "JoyButton"
            | "JoyAxis"
            | "MIDIMessage"
            | "Error"
            | "PropertyHint"
            | "PropertyUsageFlags"
            | "MethodFlags"
    )
}

/// The Callable for a global utility function value (`var f = absf`).
/// The scope Godot prints before the name of a utility function used as a value.
pub fn utility_scope(name: &str) -> &'static str {
    const GDSCRIPT: &[&str] = &[
        "Color8", "assert", "char", "convert", "dict_to_inst", "get_stack", "inst_to_dict", "is_instance_of", "len", "load",
        "ord", "preload", "print_debug", "print_stack", "range", "type_exists",
    ];
    if GDSCRIPT.contains(&name) { "@GDScript" } else { "@GlobalScope" }
}

pub fn utility_callable(name: &str, f: Value) -> Value {
    match &f {
        Value::Func(_) => {
            let scope = utility_scope(name);
            ops::new_callable(CallableObj::Native { func: f, this: None, name: format!("{scope}::{name}").as_str().into() })
        }
        _ => f,
    }
}
