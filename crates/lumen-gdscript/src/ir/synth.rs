//! Functions the language defines without source code: the global utilities, the `String`
//! constructor, the value types' constants and methods, the `Color` and geometry functions, and
//! the methods every native class has.

use lumen_common::geometry::{Method, Ret};
use lumen_vm::aot_abi::dynamic::{self as abi, Intrinsic};
use lumen_vm::ir::{Arith, Args, Compare, Const, FuncId, Narrow, Op, Operand, Part, Reg, Results};

use super::function::Body;
use super::plan::Ty;
use super::value::{ctor_global, value_ctor, value_type_named, VALUE_TYPES};
use super::{expr::kind_code, Lower, UTILITIES};
use crate::host::shape_table::{self, Kind};
use crate::value::vt;

/// Build a function of `params` parameters with the body `build` writes, and return its number.
fn synth(lower: &mut Lower<'_>, name: &str, params: usize, variadic: bool, build: impl FnOnce(&mut Lower<'_>) -> Result<(), String>) -> Result<FuncId, String> {
    let main = lower.plan.main;
    lower.bodies.push(Body::new(name, params, main, true, false, Ty::Any));
    lower.b().function().traits.variadic = variadic;
    build(lower)?;
    lower.end_body()
}

/// A method: parameter 0 is the receiver.
fn method(lower: &mut Lower<'_>, name: &str, params: usize, build: impl FnOnce(&mut Lower<'_>) -> Result<(), String>) -> Result<FuncId, String> {
    synth(lower, name, params, false, |l| {
        l.b().function().traits.method = true;
        build(l)
    })
}

/// Store the closure of `id` as field `name` of the object in register `on`.
pub fn field_closure(lower: &mut Lower<'_>, on: Reg, name: &str, id: FuncId) {
    let r = lower.b().reg();
    lower.b().emit(Op::Closure { dst: r, function: id, captures: vec![] });
    lower.b().set_field(on, Const::text(name), r);
}

/// The value types: their classes, constructors, constants and methods.
pub fn value_types(lower: &mut Lower<'_>) -> Result<(), String> {
    colors(lower);
    // Constructors run below and test for the classes of other value types.
    let classes: Vec<Reg> = VALUE_TYPES.iter().map(|t| {
        let class = lower.b().reg();
        lower.b().emit(Op::NewClass { dst: class, name: Const::text(t.name), bases: vec![], members: None });
        lower.b().set_global(format!("@v.{}", t.name), class);
        class
    }).collect();
    for (ty, &class) in classes.iter().enumerate() {
        let ctor_id = lower.reserve();
        let f = value_ctor(ty)?;
        lower.finish_function(ctor_id, f);
        let ctor = lower.b().reg();
        lower.b().emit(Op::Closure { dst: ctor, function: ctor_id, captures: vec![] });
        lower.b().set_global(ctor_global(ty), ctor);
        for (name, comps) in value_constants(ty) {
            let callee = lower.b().reg();
            lower.b().get_global(callee, ctor_global(ty));
            let args: Vec<Reg> = comps.iter().map(|c| {
                let r = lower.b().reg();
                lower.b().constant(r, c.clone());
                r
            }).collect();
            let value = lower.b().reg();
            lower.b().emit(Op::Call { callee, receiver: None, args: Args::from(args), results: Results::one(value) });
            lower.b().set_field(ctor, Const::text(name), value);
        }
        for (name, id) in shape_methods(lower, ty)? {
            field_closure(lower, class, &name, id);
        }
        derived(lower, ty, class)?;
        for (name, id) in shape_statics(lower, ty)? {
            field_closure(lower, ctor, &name, id);
        }
    }
    Ok(())
}

/// The named constants of value type `ty` with their component values. Compound types take the
/// named colors and the identity value; vectors take the axes.
fn value_constants(ty: usize) -> Vec<(&'static str, Vec<Const>)> {
    let t = &VALUE_TYPES[ty];
    if let Some(shape) = t.shape {
        let mut out = Vec::new();
        if shape.name == "Color" {
            for name in shape_table::COLOR_CONSTANTS {
                if let Some(c) = shape_table::named_color(&name.to_lowercase()) {
                    out.push((*name, c.iter().map(|&v| Const::Num(v)).collect()));
                }
            }
        }
        for name in shape_table::identity_constants(shape.name) {
            out.push((*name, Vec::new()));
        }
        return out;
    }
    let n = t.fields.len();
    let make = |c: Vec<i64>| c.into_iter().map(|v| if t.int { Const::Int(v) } else { Const::Num(v as f64) }).collect::<Vec<_>>();
    let mut out = vec![("ZERO", make(vec![0; n])), ("ONE", make(vec![1; n]))];
    if n <= 3 {
        let axis = |i: usize, v: i64| (0..n).map(|k| if k == i { v } else { 0 }).collect::<Vec<_>>();
        out.push(("LEFT", make(axis(0, -1))));
        out.push(("RIGHT", make(axis(0, 1))));
        out.push(("UP", make(axis(1, if n == 2 { -1 } else { 1 }))));
        out.push(("DOWN", make(axis(1, if n == 2 { 1 } else { -1 }))));
        if n == 3 {
            out.push(("FORWARD", make(axis(2, -1))));
            out.push(("BACK", make(axis(2, 1))));
        }
    }
    out
}

/// The instance methods of value type `ty`: the geometry methods and `_to_string`.
fn shape_methods(lower: &mut Lower<'_>, ty: usize) -> Result<Vec<(String, FuncId)>, String> {
    let mut out = Vec::new();
    for m in lumen_common::geometry::methods() {
        if value_type_named(m.on) != Some(ty) || m.is_static {
            continue;
        }
        let params = m.args.len() + 1;
        let id = method(lower, m.name, params, |l| {
            let operands: Vec<Reg> = (0..params).collect();
            shape_op(l, &m, &operands)
        })?;
        out.push((m.name.to_owned(), id));
    }
    let text = method(lower, "_to_string", 1, |l| {
        let out = l.b().reg();
        if let Some(shape) = VALUE_TYPES[ty].shape {
            let f = l.b().regs(1 + shape.args.len());
            l.b().constant(f, Const::text(shape.template));
            for (k, path) in shape.args.iter().enumerate() {
                read_path(l, f + 1 + k, 0, path);
            }
            l.b().library(out, Intrinsic::TextFormatBraces, Args::run(f, 1 + shape.args.len()));
        } else {
            l.b().library(out, Intrinsic::ComponentsText, [0]);
        }
        l.b().ret(Args::one(out));
        Ok(())
    })?;
    out.push(("_to_string".to_owned(), text));
    Ok(out)
}

/// The properties of value type `ty` that are computed from its fields.
fn derived(lower: &mut Lower<'_>, ty: usize, class: Reg) -> Result<(), String> {
    for (type_name, name, from) in [("Rect2", "end", "size"), ("Rect2i", "end", "size"), ("Color", "r8", "r"), ("Color", "g8", "g"), ("Color", "b8", "b"), ("Color", "a8", "a")] {
        if type_name != VALUE_TYPES[ty].name { continue; }
        let id = method(lower, name, 1, |l| {
            let (a, b) = (l.b().reg(), l.b().reg());
            l.b().get_field(a, 0, from);
            if name == "end" {
                l.b().get_field(b, 0, "position");
                l.b().binary(a, Arith::Add, b, Operand::Reg(a));
            } else {
                l.b().binary(a, Arith::Mul, a, Const::Num(255.0));
                l.b().library(a, Intrinsic::RoundAway, [a]);
                l.b().convert(a, a, abi::INT, Narrow::Wrap);
            }
            l.b().ret(Args::one(a));
            Ok(())
        })?;
        let (key, function) = (lower.b().reg(), lower.b().reg());
        lower.b().constant(key, Const::text(name));
        lower.b().emit(Op::Closure { dst: function, function: id, captures: vec![] });
        lower.b().emit(Op::Accessor { on: class, key, function, setter: false, enumerable: false });
    }
    Ok(())
}

/// The static functions of value type `ty`: the geometry statics and the `Color` helpers.
/// Like instance methods, they take the class in register 0 and their arguments from register 1.
fn shape_statics(lower: &mut Lower<'_>, ty: usize) -> Result<Vec<(String, FuncId)>, String> {
    let mut out = Vec::new();
    for m in lumen_common::geometry::methods() {
        if value_type_named(m.on) != Some(ty) || !m.is_static {
            continue;
        }
        let params = m.args.len() + 1;
        let id = method(lower, m.name, params, |l| {
            let operands: Vec<Reg> = (1..params).collect();
            shape_op(l, &m, &operands)
        })?;
        out.push((m.name.to_owned(), id));
    }
    if VALUE_TYPES[ty].name == "Color" {
        for (name, params) in [("html_is_valid", 2usize), ("html", 2), ("hex", 2), ("from_string", 3)] {
            let id = method(lower, name, params, |l| color_static(l, name))?;
            out.push((name.to_owned(), id));
        }
    }
    Ok(out)
}

/// Read the components at `path` of the value in register `from` into register `dst`.
fn read_path(l: &mut Lower<'_>, dst: Reg, from: Reg, path: &[&str]) {
    l.b().get_field(dst, from, Const::text(path[0]));
    for step in &path[1..] {
        l.b().get_field(dst, dst, Const::text(step));
    }
}

/// Run the geometry method `m` on `operands` (the receiver first for an instance method) and
/// return its result, built as a value when its type is one.
fn shape_op(l: &mut Lower<'_>, m: &Method, operands: &[Reg]) -> Result<(), String> {
    let mut kinds: Vec<(Reg, &str)> = Vec::new();
    let mut regs = operands.iter().copied();
    if !m.is_static {
        kinds.push((regs.next().ok_or("a geometry method without a receiver")?, m.on));
    }
    for c in m.args.chars() {
        let name = match c {
            'f' => "",
            's' => m.on,
            '2' => "Vector2",
            '3' => "Vector3",
            'j' => "Vector2i",
            _ => return Err(format!("{}: an unknown geometry argument", m.name)),
        };
        kinds.push((regs.next().ok_or("a geometry method with too few arguments")?, name));
    }
    let integers = match m.ret {
        Ret::Int => true,
        Ret::Shape(name) => value_type_named(name).is_some_and(|ty| VALUE_TYPES[ty].int),
        _ => false,
    };
    let code = l.b().regs(1 + kinds.len());
    l.b().constant(code, Const::Int(i64::from(m.op as u16) | if integers { 0x1_0000 } else { 0 }));
    for (k, (register, name)) in kinds.iter().enumerate() {
        let slot = code + 1 + k;
        if name.is_empty() {
            l.b().copy(slot, *register);
            continue;
        }
        let paths = flat_paths(name);
        let parts = l.b().regs(paths.len());
        for (n, path) in paths.iter().enumerate() {
            read_path(l, parts + n, *register, path);
        }
        l.b().library(slot, Intrinsic::ListOf, (parts..parts + paths.len()).collect::<Vec<_>>());
    }
    let result = l.b().reg();
    l.b().library(result, Intrinsic::ShapeOp, Args::run(code, 1 + kinds.len()));
    let value = match m.ret {
        Ret::Shape(name) => {
            let mut at = 0;
            build_value(l, name, result, &mut at)?
        }
        _ => result,
    };
    l.b().ret(Args::one(value));
    Ok(())
}

/// The component paths of a value type, in order.
fn flat_paths(name: &str) -> Vec<Vec<&'static str>> {
    let Some(ty) = value_type_named(name) else { return Vec::new() };
    let t = &VALUE_TYPES[ty];
    let Some(shape) = t.shape else {
        return t.fields.iter().map(|f| vec![*f]).collect();
    };
    let mut out = Vec::new();
    for field in shape.fields {
        match field.kind {
            Kind::Num => out.push(vec![field.name]),
            Kind::Of(inner) => {
                for mut path in flat_paths(inner) {
                    path.insert(0, field.name);
                    out.push(path);
                }
            }
        }
    }
    out
}

/// Build a value of type `name` from the numbers of list `list`, from position `at` on.
fn build_value(l: &mut Lower<'_>, name: &str, list: Reg, at: &mut i64) -> Result<Reg, String> {
    let ty = value_type_named(name).ok_or("a result of an unknown type")?;
    let t = &VALUE_TYPES[ty];
    let parts: Vec<Option<&'static str>> = match t.shape {
        None => t.fields.iter().map(|_| None).collect(),
        Some(shape) => shape.fields.iter().map(|f| match f.kind {
            Kind::Num => None,
            Kind::Of(inner) => Some(inner),
        }).collect(),
    };
    let f = l.b().regs(1 + parts.len());
    l.b().get_global(f, ctor_global(ty));
    for (k, part) in parts.iter().enumerate() {
        match part {
            None => {
                let index = l.b().reg();
                l.b().constant(index, Const::Int(*at));
                l.b().emit(Op::GetIndex { dst: f + 1 + k, on: list, key: index });
                *at += 1;
            }
            Some(inner) => {
                let built = build_value(l, inner, list, at)?;
                l.b().copy(f + 1 + k, built);
            }
        }
    }
    l.b().call(f, f, Args::run(f + 1, parts.len()));
    Ok(f)
}

/// `Color.html_is_valid`, `html`, `hex` and `from_string`. Register 0 is the class and the
/// arguments follow it.
fn color_static(l: &mut Lower<'_>, name: &str) -> Result<(), String> {
    match name {
        "html_is_valid" => {
            let (parsed, ok) = (l.b().reg(), l.b().reg());
            l.b().library(parsed, Intrinsic::ParseHexColor, [1]);
            l.b().constant(ok, Const::Bool(false));
            let done = l.b().label();
            l.b().branch_nil(parsed, true, done);
            l.b().constant(ok, Const::Bool(true));
            l.b().bind(done);
            l.b().ret(Args::one(ok));
        }
        "html" => {
            let parsed = l.b().reg();
            l.b().library(parsed, Intrinsic::ParseHexColor, [1]);
            let comps = l.b().regs(4);
            for k in 0..4usize {
                let index = l.b().reg();
                l.b().constant(index, Const::Int(k as i64));
                l.b().emit(Op::GetIndex { dst: comps + k, on: parsed, key: index });
            }
            let value = color_value(l, comps);
            l.b().ret(Args::one(value));
        }
        "hex" => {
            let comps = l.b().regs(4);
            let (shift, mask, scale) = (l.b().reg(), l.b().reg(), l.b().reg());
            l.b().constant(mask, Const::Int(0xff));
            l.b().constant(scale, Const::Num(255.0));
            for k in 0..4usize {
                let dst = comps + k;
                l.b().constant(shift, Const::Int(24 - 8 * k as i64));
                l.b().binary(dst, Arith::Shr, 1, Operand::Reg(shift));
                l.b().binary(dst, Arith::And, dst, Operand::Reg(mask));
                l.b().convert(dst, dst, abi::NUM, Narrow::Wrap);
                l.b().binary(dst, Arith::Div, dst, Operand::Reg(scale));
            }
            let value = color_value(l, comps);
            l.b().ret(Args::one(value));
        }
        _ => {
            let (q, parsed, len, count, ok) = (l.b().regs(3), l.b().reg(), l.b().reg(), l.b().reg(), l.b().reg());
            let default = l.b().reg();
            l.b().copy(q, 1);
            l.b().get_global(q + 1, "@colors");
            l.b().constant(q + 2, Const::Bool(true));
            l.b().library(parsed, Intrinsic::ParseHexColor, [q, q + 1, q + 2]);
            l.b().copy(default, 2);
            l.b().library(len, Intrinsic::Length, [parsed]);
            l.b().constant(count, Const::Int(4));
            l.b().compare(ok, Compare::Eq, len, count);
            let done = l.b().label();
            l.b().branch(ok, false, done);
            let comps = l.b().regs(4);
            for k in 0..4usize {
                let index = l.b().reg();
                l.b().constant(index, Const::Int(k as i64));
                l.b().emit(Op::GetIndex { dst: comps + k, on: parsed, key: index });
            }
            let value = color_value(l, comps);
            l.b().copy(default, value);
            l.b().bind(done);
            l.b().ret(Args::one(default));
        }
    }
    Ok(())
}

/// Build a `Color` from the four components in registers `comps..comps + 4`.
fn color_value(l: &mut Lower<'_>, comps: Reg) -> Reg {
    let f = l.b().regs(5);
    l.b().get_global(f, ctor_global(value_type_named("Color").unwrap_or(0)));
    for k in 0..4 {
        l.b().copy(f + 1 + k, comps + k);
    }
    l.b().call(f, f, Args::run(f + 1, 4));
    f
}

/// The global functions and values the language defines: the utilities, the `String`
/// constructor, the named colors and the class of freed objects.
pub fn globals(lower: &mut Lower<'_>) -> Result<(), String> {
    let freed = lower.b().reg();
    lower.b().emit(Op::NewClass { dst: freed, name: Const::text("Object"), bases: vec![], members: None });
    let text = method(lower, "_to_string", 1, |l| {
        let out = l.b().reg();
        l.b().constant(out, Const::text("<Freed Object>"));
        l.b().ret(Args::one(out));
        Ok(())
    })?;
    field_closure(lower, freed, "_to_string", text);
    lower.b().set_global("@freed".to_owned(), freed);
    let string = synth(lower, "String", 0, true, |l| {
        let (t, out) = (l.b().regs(2), l.b().reg());
        l.b().emit(Op::RestList { dst: t, tuple: false });
        l.b().constant(t + 1, Const::Native(Intrinsic::TextJoined));
        l.b().emit(Op::CallList { dst: out, callee: t + 1, receiver: None, parts: vec![Part::All(t)], names: None });
        l.b().ret(Args::one(out));
        Ok(())
    })?;
    let ctor = lower.b().reg();
    lower.b().emit(Op::Closure { dst: ctor, function: string, captures: vec![] });
    lower.b().set_global("@t.String".to_owned(), ctor);
    let chr = synth(lower, "chr", 1, false, |l| {
        let out = l.b().reg();
        l.b().library(out, Intrinsic::TextFromCode, [0]);
        l.b().ret(Args::one(out));
        Ok(())
    })?;
    field_closure(lower, ctor, "chr", chr);
    let num = synth(lower, "num", 2, false, |l| {
        let (t, out) = (l.b().regs(2), l.b().reg());
        l.b().copy(t, 0);
        l.b().copy(t + 1, 1);
        l.b().library(out, Intrinsic::NumberText, [t, t + 1]);
        l.b().ret(Args::one(out));
        Ok(())
    })?;
    field_closure(lower, ctor, "num", num);
    for (name, id) in UTILITIES {
        let f = utility(lower, name, *id)?;
        let r = lower.b().reg();
        lower.b().emit(Op::Closure { dst: r, function: f, captures: vec![] });
        lower.b().set_global(name.to_string(), r);
    }
    Ok(())
}

/// `get_class` and `free` of native class `name`, stored in register `class`.
pub fn object_methods(lower: &mut Lower<'_>, class: Reg, name: &str) -> Result<(), String> {
    let owned = name.to_owned();
    let get_class = method(lower, "get_class", 1, |l| {
        let out = l.b().reg();
        l.b().constant(out, Const::text(&owned));
        l.b().ret(Args::one(out));
        Ok(())
    })?;
    field_closure(lower, class, "get_class", get_class);
    let free = method(lower, "free", 1, |l| {
        let (t, out) = (l.b().reg(), l.b().reg());
        l.b().library(t, Intrinsic::MapClear, [0]);
        l.b().get_global(t, "@freed");
        l.b().emit(Op::SetPrototype { on: 0, proto: t });
        l.b().constant(out, Const::Nil);
        l.b().ret(Args::one(out));
        Ok(())
    })?;
    field_closure(lower, class, "free", free);
    let new = method(lower, "new", 1, |l| {
        let out = l.b().reg();
        l.b().emit(Op::NewObject { dst: out, kind: abi::OBJECT, proto: 0 });
        l.b().ret(Args::one(out));
        Ok(())
    })?;
    field_closure(lower, class, "new", new);
    Ok(())
}

/// The named colors, as the `@colors` map from name to components.
fn colors(lower: &mut Lower<'_>) {
    let mut items = Vec::new();
    for (names, rgba) in shape_table::NAMED_COLORS {
        for name in names.iter() {
            let key = lower.b().reg();
            lower.b().constant(key, Const::text(name));
            let parts: Vec<Reg> = rgba.iter().map(|&v| {
                let r = lower.b().reg();
                lower.b().constant(r, Const::Num(v));
                r
            }).collect();
            let value = lower.b().reg();
            lower.b().emit(Op::New { dst: value, kind: abi::LIST, items: parts });
            items.push(key);
            items.push(value);
        }
    }
    let map = lower.b().reg();
    lower.b().emit(Op::New { dst: map, kind: abi::MAP, items });
    lower.b().set_global("@colors".to_owned(), map);
}

/// One global utility function, by its table id.
fn utility(lower: &mut Lower<'_>, name: &str, id: u32) -> Result<FuncId, String> {
    let (params, variadic) = match id {
        4 | 10 | 11 => (0, true),
        6 | 7 => (2, false),
        _ => (1, false),
    };
    synth(lower, name, params, variadic, |l| match id {
        0..=2 => {
            let t = l.b().reg();
            let intrinsic = [Intrinsic::Floor, Intrinsic::Ceil, Intrinsic::RoundAway][id as usize];
            l.b().library(t, intrinsic, [0]);
            l.b().convert(t, t, abi::INT, Narrow::Wrap);
            l.b().ret(Args::one(t));
            Ok(())
        }
        3 => {
            let (result, t) = (l.b().reg(), l.b().reg());
            let done = l.b().label();
            let codes: [(i64, i64); 9] = [
                (0, vt::NIL),
                (3, vt::BOOL),
                (4, vt::INT),
                (5, vt::FLOAT),
                (kind_code(abi::ON_TEXT), vt::STRING),
                (abi::SYMBOL_CODE, vt::STRING_NAME),
                (kind_code(abi::ON_LIST), vt::ARRAY),
                (kind_code(abi::ON_MAP), vt::DICTIONARY),
                (kind_code(abi::ON_FUNCTION), vt::CALLABLE),
            ];
            for (code, type_id) in codes {
                l.b().constant(result, Const::Int(type_id));
                l.code_test(0, t, code);
                l.b().branch(t, true, done);
            }
            for v in VALUE_TYPES {
                let type_id = vt::by_name(v.name).ok_or("a vector type without a type id")?;
                let class = l.b().reg();
                l.b().constant(result, Const::Int(type_id));
                l.b().get_global(class, format!("@v.{}", v.name));
                l.b().emit(Op::InstanceOf { dst: t, src: 0, class });
                l.b().branch(t, true, done);
            }
            l.b().constant(result, Const::Int(vt::OBJECT));
            l.b().bind(done);
            l.b().ret(Args::one(result));
            Ok(())
        }
        4 => {
            let t = l.b().regs(3);
            l.b().emit(Op::RestList { dst: t, tuple: false });
            l.b().library(t, Intrinsic::ListTruncateNumbers, [t]);
            l.b().constant(t + 1, Const::Native(Intrinsic::Range));
            l.b().emit(Op::CallList { dst: t + 2, callee: t + 1, receiver: None, parts: vec![Part::All(t)], names: None });
            let out = l.b().reg();
            l.b().library(out, Intrinsic::ListFrom, [t + 2]);
            l.b().ret(Args::one(out));
            Ok(())
        }
        5 => {
            let (t, c, out) = (l.b().reg(), l.b().reg(), l.b().reg());
            l.b().library(t, Intrinsic::Abs, [0]);
            l.b().constant(c, Const::Num(0.00001));
            l.b().compare(out, Compare::Lt, t, c);
            l.b().ret(Args::one(out));
            Ok(())
        }
        6 => {
            let (out, t) = (l.b().reg(), l.b().regs(2));
            let done = l.b().label();
            l.b().compare(out, Compare::Eq, 0, 1);
            l.b().branch(out, true, done);
            l.b().library(t, Intrinsic::Abs, [0]);
            l.b().constant(t + 1, Const::Num(0.00001));
            l.b().binary(t, Arith::Mul, t, Operand::Reg(t + 1));
            l.b().library(t, Intrinsic::Max, [t, t + 1]);
            l.b().binary(t + 1, Arith::Sub, 0, Operand::Reg(1));
            l.b().library(t + 1, Intrinsic::Abs, [t + 1]);
            l.b().compare(out, Compare::Lt, t + 1, t);
            l.b().bind(done);
            l.b().ret(Args::one(out));
            Ok(())
        }
        7 => {
            let out = l.b().reg();
            let done = l.b().label();
            l.b().constant(out, Const::Nil);
            l.b().branch_nil(0, true, done);
            l.b().emit(Op::GetIndex { dst: out, on: 0, key: 1 });
            l.b().bind(done);
            l.b().ret(Args::one(out));
            Ok(())
        }
        8 => {
            let (out, t) = (l.b().reg(), l.b().regs(2));
            let no = l.b().label();
            l.b().library(out, Intrinsic::IsShared, [0]);
            l.b().branch(out, false, no);
            l.b().get_global(t, "@freed");
            l.b().emit(Op::InstanceOf { dst: t, src: 0, class: t });
            l.b().constant(t + 1, Const::Bool(false));
            l.b().compare(out, Compare::Eq, t, t + 1);
            l.b().bind(no);
            l.b().ret(Args::one(out));
            Ok(())
        }
        10 | 11 => {
            let (t, out) = (l.b().regs(2), l.b().reg());
            let prefix: &[u8] = if id == 10 { b">> ERROR: " } else { b">> WARNING: " };
            l.b().constant(t, Const::Text(prefix.to_vec()));
            l.b().emit(Op::RestList { dst: t + 1, tuple: false });
            l.b().library(out, Intrinsic::PrintListError, [t, t + 1]);
            l.b().ret(Args::one(out));
            Ok(())
        }
        _ => Err("an unknown utility function".into()),
    })
}
