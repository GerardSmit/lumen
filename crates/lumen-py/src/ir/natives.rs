//! The runtime services Lumen IR names, as the interpreter's own functions. Each is a thin
//! adapter over a function the interpreter already has.

use lumen_vm::aot_abi::dynamic::{self as abi, Intrinsic};

use crate::bytecode::{
    INTRINSIC1_INTERPOLATION, INTRINSIC1_PARAMSPEC, INTRINSIC1_SUBSCRIPT_GENERIC, INTRINSIC1_TYPEALIAS,
    INTRINSIC1_TYPEVAR, INTRINSIC1_TYPEVARTUPLE, INTRINSIC2_SET_FUNCTION_TYPE_PARAMS, INTRINSIC2_TEMPLATE,
    INTRINSIC2_TYPEVAR_WITH_BOUND, INTRINSIC2_TYPEVAR_WITH_CONSTRAINTS,
};
use crate::builtins::{excgroup, typingm};
use crate::object::{Kind, NativeData, NativeFn, Obj, Object, Value, R};
use crate::vm::{dict_del_name, Interp};

fn arg(a: &[Value], i: usize) -> Value {
    a.get(i).cloned().unwrap_or(Value::None)
}

fn text(it: &mut Interp, v: &Value) -> R<Obj> {
    match v {
        Value::Obj(o) if matches!(o.kind, Kind::Str(_)) => Ok(o.clone()),
        _ => Err(it.type_error("attribute name must be string")),
    }
}

fn count(v: &Value) -> usize {
    match v {
        Value::Int(i) => (*i).max(0) as usize,
        _ => 0,
    }
}

fn get_attribute(it: &mut Interp, a: &[Value], _: &[(Obj, Value)]) -> R<Value> {
    let name = text(it, &arg(a, 1))?;
    it.get_attr(&arg(a, 0), &name)
}

fn set_attribute(it: &mut Interp, a: &[Value], _: &[(Obj, Value)]) -> R<Value> {
    let name = text(it, &arg(a, 1))?;
    it.set_attr(&arg(a, 0), &name, arg(a, 2))?;
    Ok(Value::None)
}

fn has_own(it: &mut Interp, a: &[Value], _: &[(Obj, Value)]) -> R<Value> {
    let key = text(it, &arg(a, 1))?;
    Ok(Value::Bool(it.mapping_lookup(&arg(a, 0), &key)?.is_some()))
}

fn raw_get(it: &mut Interp, a: &[Value], _: &[(Obj, Value)]) -> R<Value> {
    let key = text(it, &arg(a, 1))?;
    Ok(it.mapping_lookup(&arg(a, 0), &key)?.unwrap_or_default())
}

fn raw_remove(it: &mut Interp, a: &[Value], _: &[(Obj, Value)]) -> R<Value> {
    let key = text(it, &arg(a, 1))?;
    Ok(Value::Bool(match arg(a, 0) {
        Value::Obj(d) if matches!(d.kind, Kind::Dict(_)) => dict_del_name(&d, &key).is_some(),
        _ => false,
    }))
}

fn globals(it: &mut Interp, _: &[Value], _: &[(Obj, Value)]) -> R<Value> {
    Ok(Value::Obj(it.module_globals()))
}

fn to_tuple(it: &mut Interp, a: &[Value], _: &[(Obj, Value)]) -> R<Value> {
    Ok(Value::tuple(it.iterate_to_vec(&arg(a, 0))?))
}

fn list_from(it: &mut Interp, a: &[Value], _: &[(Obj, Value)]) -> R<Value> {
    Ok(Value::list(it.iterate_to_vec(&arg(a, 0))?))
}

fn raise(it: &mut Interp, a: &[Value], _: &[(Obj, Value)]) -> R<Value> {
    Ok(Value::Obj(it.do_raise(Some(arg(a, 0)), None)?))
}

fn raise_from(it: &mut Interp, a: &[Value], _: &[(Obj, Value)]) -> R<Value> {
    Ok(Value::Obj(it.do_raise(Some(arg(a, 0)), Some(arg(a, 1)))?))
}

fn reraise(it: &mut Interp, _: &[Value], _: &[(Obj, Value)]) -> R<Value> {
    Ok(Value::Obj(it.do_raise(None, None)?))
}

fn fail(it: &mut Interp, a: &[Value], _: &[(Obj, Value)]) -> R<Value> {
    let (class, msg) = match arg(a, 0) {
        Value::Int(c) if c as u32 == abi::MISSING_NAME => ("NameError", "name is not defined"),
        Value::Int(c) if c as u32 == abi::MISSING_KEY => ("KeyError", "key not found"),
        _ => ("TypeError", "wrong argument"),
    };
    Err(it.new_exc_str(class, msg))
}

fn nothing(_: &mut Interp, _: &[Value], _: &[(Obj, Value)]) -> R<Value> {
    Ok(Value::None)
}

fn get_handled(it: &mut Interp, _: &[Value], _: &[(Obj, Value)]) -> R<Value> {
    Ok(it.handled.clone().map_or(Value::None, Value::Obj))
}

fn set_handled(it: &mut Interp, a: &[Value], _: &[(Obj, Value)]) -> R<Value> {
    it.handled = match arg(a, 0) {
        Value::Obj(o) => Some(o),
        _ => None,
    };
    Ok(Value::None)
}

fn with_exit(it: &mut Interp, a: &[Value], _: &[(Obj, Value)]) -> R<Value> {
    let exc = arg(a, 1);
    let ty = match &exc {
        Value::Obj(o) => Value::Obj(it.type_of_obj(o)),
        _ => Value::None,
    };
    let tb = match &exc {
        Value::Obj(e) => match &e.kind {
            Kind::Exception(d) => it.exc_tb(d),
            _ => Value::None,
        },
        _ => Value::None,
    };
    let saved = it.handled.take();
    it.handled = exc.as_obj().cloned();
    let r = it.call(&arg(a, 0), vec![ty, exc, tb], Vec::new());
    it.handled = saved;
    r
}

/// The bound `__exit__` and `__enter__` (or their asynchronous forms) of a context manager.
fn context(it: &mut Interp, a: &[Value], _: &[(Obj, Value)]) -> R<Value> {
    let is_async = matches!(arg(a, 1), Value::Bool(true));
    let (enter, exit) = it.lookup_context_methods(&arg(a, 0), is_async)?;
    Ok(Value::tuple(vec![exit, enter]))
}

/// Adds the mapping `a[1]` to the keyword arguments `a[0]` of a call of `a[2]`.
fn kw_merge(it: &mut Interp, a: &[Value], _: &[(Obj, Value)]) -> R<Value> {
    if let Value::Obj(d) = arg(a, 0) {
        it.kw_merge(&d, &arg(a, 1), &arg(a, 2))?;
    }
    Ok(Value::None)
}

fn del_attribute(it: &mut Interp, a: &[Value], _: &[(Obj, Value)]) -> R<Value> {
    let name = text(it, &arg(a, 1))?;
    it.del_attr(&arg(a, 0), &name)?;
    it.drain_pending();
    Ok(Value::None)
}

fn import_name(it: &mut Interp, a: &[Value], _: &[(Obj, Value)]) -> R<Value> {
    let name = arg(a, 0);
    let name = name.as_str().unwrap_or("").to_owned();
    it.import_name(&name, count(&arg(a, 1)), &arg(a, 2))
}

fn import_from(it: &mut Interp, a: &[Value], _: &[(Obj, Value)]) -> R<Value> {
    let name = text(it, &arg(a, 1))?;
    it.import_from(&arg(a, 0), &name)
}

fn import_star(it: &mut Interp, a: &[Value], _: &[(Obj, Value)]) -> R<Value> {
    let Value::Obj(ns) = arg(a, 1) else { return Err(it.type_error("import * needs a namespace")) };
    it.import_star(&arg(a, 0), &ns)?;
    Ok(Value::None)
}

fn match_seq(it: &mut Interp, a: &[Value], _: &[(Obj, Value)]) -> R<Value> {
    Ok(Value::Bool(it.match_is_sequence(&arg(a, 0))))
}

fn match_map(it: &mut Interp, a: &[Value], _: &[(Obj, Value)]) -> R<Value> {
    Ok(Value::Bool(it.match_is_mapping(&arg(a, 0))))
}

fn items(v: &Value) -> Vec<Value> {
    v.tuple_items().map(<[Value]>::to_vec).unwrap_or_default()
}

fn match_keys(it: &mut Interp, a: &[Value], _: &[(Obj, Value)]) -> R<Value> {
    it.match_keys(&arg(a, 0), &items(&arg(a, 1)))
}

fn match_rest(it: &mut Interp, a: &[Value], _: &[(Obj, Value)]) -> R<Value> {
    it.match_rest(&arg(a, 0), &items(&arg(a, 1)))
}

fn match_class(it: &mut Interp, a: &[Value], _: &[(Obj, Value)]) -> R<Value> {
    it.match_class(&arg(a, 0), &arg(a, 1), count(&arg(a, 3)), count(&arg(a, 4)), &arg(a, 2))
}

fn star_wrap(it: &mut Interp, a: &[Value], _: &[(Obj, Value)]) -> R<Value> {
    excgroup::star_wrap(it, &arg(a, 0))
}

fn star_match(it: &mut Interp, a: &[Value], _: &[(Obj, Value)]) -> R<Value> {
    Ok(excgroup::star_split(it, &arg(a, 0), &arg(a, 1))?.1)
}

fn star_rest(it: &mut Interp, a: &[Value], _: &[(Obj, Value)]) -> R<Value> {
    Ok(excgroup::star_split(it, &arg(a, 0), &arg(a, 1))?.0)
}

fn star_end(_: &mut Interp, a: &[Value], _: &[(Obj, Value)]) -> R<Value> {
    Ok(excgroup::star_unwrap(arg(a, 0)))
}

fn format_spec(it: &mut Interp, a: &[Value], _: &[(Obj, Value)]) -> R<Value> {
    let spec = arg(a, 1);
    let s = it.format_value(&arg(a, 0), spec.as_str().unwrap_or(""))?;
    Ok(Value::string(s))
}

fn defaults(it: &mut Interp, a: &[Value], _: &[(Obj, Value)]) -> R<Value> {
    let Value::Obj(f) = arg(a, 0) else { return Err(it.type_error("not a function")) };
    if let Kind::Function(func) = &f.kind {
        if let Some(d) = arg(a, 1).tuple_items() {
            *func.defaults.borrow_mut() = d.to_vec();
        }
        if let Value::Obj(k) = arg(a, 2) {
            if let Kind::Dict(d) = &k.kind {
                let mut out = Vec::new();
                for e in d.borrow().iter() {
                    if let Value::Obj(name) = &e.key {
                        out.push((name.clone(), e.val.clone()));
                    }
                }
                *func.kwdefaults.borrow_mut() = out;
            }
        }
    }
    Ok(arg(a, 0))
}

macro_rules! one {
    ($name:ident, $k:expr) => {
        fn $name(it: &mut Interp, a: &[Value], _: &[(Obj, Value)]) -> R<Value> {
            typingm::intrinsic1(it, $k, arg(a, 0))
        }
    };
}

macro_rules! two {
    ($name:ident, $k:expr) => {
        fn $name(it: &mut Interp, a: &[Value], _: &[(Obj, Value)]) -> R<Value> {
            typingm::intrinsic2(it, $k, arg(a, 0), arg(a, 1))
        }
    };
}

one!(typevar, INTRINSIC1_TYPEVAR);
one!(paramspec, INTRINSIC1_PARAMSPEC);
one!(typevartuple, INTRINSIC1_TYPEVARTUPLE);
one!(subscript_generic, INTRINSIC1_SUBSCRIPT_GENERIC);
one!(typealias, INTRINSIC1_TYPEALIAS);
one!(interpolation, INTRINSIC1_INTERPOLATION);
two!(typevar_bound, INTRINSIC2_TYPEVAR_WITH_BOUND);
two!(typevar_constraints, INTRINSIC2_TYPEVAR_WITH_CONSTRAINTS);
two!(set_type_params, INTRINSIC2_SET_FUNCTION_TYPE_PARAMS);
two!(template, INTRINSIC2_TEMPLATE);

fn matmul(it: &mut Interp, a: &[Value], _: &[(Obj, Value)]) -> R<Value> {
    it.binary_op(crate::ast::BinOp::MatMult, &arg(a, 0), &arg(a, 1))
}

fn imatmul(it: &mut Interp, a: &[Value], _: &[(Obj, Value)]) -> R<Value> {
    it.inplace_op(crate::ast::BinOp::MatMult, arg(a, 0), &arg(a, 1))
}

fn display(it: &mut Interp, a: &[Value], _: &[(Obj, Value)]) -> R<Value> {
    it.display_hook(arg(a, 0))
}

fn positive(it: &mut Interp, a: &[Value], _: &[(Obj, Value)]) -> R<Value> {
    it.unary_op(crate::bytecode::UnOp::Pos, &arg(a, 0))
}

/// The native a runtime service name stands for.
fn by_name(name: &str) -> Option<(&'static str, NativeFn)> {
    Some(match name {
        "__exc" => ("__exc", raise),
        "__raise_from" => ("__raise_from", raise_from),
        "__fail" => ("__fail", fail),
        "__reraise" => ("__reraise", reraise),
        "__chain" => ("__chain", nothing),
        "__restore_builtin" => ("__restore_builtin", nothing),
        "__fallback" => ("__fallback", nothing),
        "__get_handled" => ("__get_handled", get_handled),
        "__set_handled" => ("__set_handled", set_handled),
        "__with_exit" => ("__with_exit", with_exit),
        "__context" => ("__context", context),
        "__kw_merge" => ("__kw_merge", kw_merge),
        "__delattr" => ("__delattr", del_attribute),
        "__import_name" => ("__import_name", import_name),
        "__import_from" => ("__import_from", import_from),
        "__import_star" => ("__import_star", import_star),
        "__match_seq" => ("__match_seq", match_seq),
        "__match_map" => ("__match_map", match_map),
        "__match_keys" => ("__match_keys", match_keys),
        "__match_rest" => ("__match_rest", match_rest),
        "__match_class" => ("__match_class", match_class),
        "__set_defaults" => ("__set_defaults", defaults),
        "__matmul" => ("__matmul", matmul),
        "__imatmul" => ("__imatmul", imatmul),
        "__pos" => ("__pos", positive),
        "__display" => ("__display", display),
        "_star_wrap" => ("_star_wrap", star_wrap),
        "_star_match" => ("_star_match", star_match),
        "_star_rest" => ("_star_rest", star_rest),
        "_star_end" => ("_star_end", star_end),
        "_format_spec" => ("_format_spec", format_spec),
        "_typevar" => ("_typevar", typevar),
        "_typevar_bound" => ("_typevar_bound", typevar_bound),
        "_typevar_constraints" => ("_typevar_constraints", typevar_constraints),
        "_paramspec" => ("_paramspec", paramspec),
        "_typevartuple" => ("_typevartuple", typevartuple),
        "_typealias" => ("_typealias", typealias),
        "_set_type_params" => ("_set_type_params", set_type_params),
        "_subscript_generic" => ("_subscript_generic", subscript_generic),
        "_interpolation" => ("_interpolation", interpolation),
        "_template" => ("_template", template),
        _ => return None,
    })
}

/// Whether the interpreter provides the service `name` itself.
pub(super) fn provides(name: &str) -> bool {
    by_name(name).is_some()
}

fn value(name: &'static str, f: NativeFn) -> Value {
    Value::Obj(Object::new(Kind::Native(NativeData { name, f, method: false, desc: None, owner: None, leaf: false })))
}

/// The function value of the service `name`.
pub(super) fn named(name: &str) -> Option<Value> {
    by_name(name).map(|(n, f)| value(n, f))
}

/// The native of a library service of the IR by its name.
fn library(name: &str) -> Option<(&'static str, NativeFn)> {
    Some(match name {
        "getattr" => ("getattr", get_attribute),
        "setattr" => ("setattr", set_attribute),
        "has_own" => ("has_own", has_own),
        "raw_get" => ("raw_get", raw_get),
        "raw_remove" => ("raw_remove", raw_remove),
        "globals" => ("globals", globals),
        "tuple" => ("tuple", to_tuple),
        "list" => ("list", list_from),
        _ => return None,
    })
}

/// The function value of a library service of the IR.
pub(super) fn service(id: Intrinsic) -> Option<Value> {
    let name = match id {
        Intrinsic::GetAttribute => "getattr",
        Intrinsic::SetAttribute => "setattr",
        Intrinsic::HasOwn => "has_own",
        Intrinsic::RawGet => "raw_get",
        Intrinsic::RawRemove => "raw_remove",
        Intrinsic::Globals => "globals",
        Intrinsic::ToTuple => "tuple",
        Intrinsic::ListFrom => "list",
        _ => return None,
    };
    library(name).map(|(n, f)| value(n, f))
}

/// The function value a native of this name stands for, runtime service or library service.
pub(crate) fn lookup(name: &str) -> Option<Value> {
    by_name(name).or_else(|| library(name)).map(|(n, f)| value(n, f))
}

/// Whether `id` is an ordinary function of the interpreter.
pub(super) fn serves(id: Intrinsic) -> bool {
    service(id).is_some()
}
