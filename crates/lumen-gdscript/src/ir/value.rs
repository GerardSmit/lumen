//! Value types (`Vector2`, `Color`, `Rect2`, ...): their constructors, zero values, and the element
//! labels of typed collections.

use lumen_vm::aot_abi::dynamic::{self as abi, Intrinsic};
use lumen_vm::ir::{Args, Builder, Compare, Const, Function, Label, Narrow, Op, Reg};

use super::plan::Ty;
use super::Lower;
use crate::host::math::{vector2, vector2i, vector3, vector3i, vector4, vector4i, VectorShape};
use crate::host::shape_table::{self, Kind, Shape};
use crate::value::vt;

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

/// The global holding the constructor of value type `ty`.
pub fn ctor_global(ty: usize) -> String {
    format!("@t.{}", VALUE_TYPES[ty].name)
}

/// The constructor of value type `ty`: each present argument sets one component, the others keep
/// their default, and the value is built with the value services. A value of the same shape as the
/// first argument is copied, and a compound type also takes its [`Shape::parts`].
pub fn value_ctor(ty: usize) -> Result<Function, String> {
    let t = &VALUE_TYPES[ty];
    let parts = t.shape.map_or(&[][..], |s| s.parts);
    let mut b = Builder::new(t.name, t.fields.len().max(parts.len()));
    b.function().required = 0;
    b.function().traits.marks_missing = true;
    let obj = b.reg();
    let proto = b.reg();
    b.get_global(proto, format!("@v.{}", t.name));
    b.emit(Op::NewObject { dst: obj, kind: abi::VALUE, proto });
    let tmp = b.reg();
    match t.shape {
        Some(shape) => {
            for f in shape.fields {
                match f.kind {
                    Kind::Num => b.constant(tmp, Const::Num(f.default.first().copied().unwrap_or(0.0))),
                    Kind::Of(inner) => {
                        let callee = b.reg();
                        b.get_global(callee, ctor_global(value_type_named(inner).ok_or_else(|| format!("unknown component type {inner}"))?));
                        let args: Vec<Reg> = f.default.iter().map(|&c| {
                            let r = b.reg();
                            b.constant(r, Const::Num(c));
                            r
                        }).collect();
                        b.call(tmp, callee, Args::from(args));
                    }
                }
                b.set_field(obj, f.name, tmp);
            }
            let built = b.label();
            copied(&mut b, &[t.name], t.fields, None, obj, built);
            if !parts.is_empty() {
                given(&mut b, parts.len() - 1, |b| {
                    for (j, path) in parts.iter().enumerate() { set_part(b, shape, obj, path, j); }
                    b.jump(built);
                });
            }
            if shape.name == "Color" { color_from_text(&mut b, t.fields, obj, built); }
            for (j, f) in shape.fields.iter().enumerate() {
                given(&mut b, j, |b| {
                    if matches!(f.kind, Kind::Num) {
                        b.convert(tmp, j, abi::NUM, Narrow::Wrap);
                    } else {
                        b.copy(tmp, j);
                    }
                    b.set_field(obj, f.name, tmp);
                });
            }
            b.bind(built);
        }
        None => {
            let (zero, tag) = if t.int { (Const::Int(0), abi::INT) } else { (Const::Num(0.0), abi::NUM) };
            for name in t.fields {
                b.constant(tmp, zero.clone());
                b.set_field(obj, *name, tmp);
            }
            let built = b.label();
            let integers = format!("{}i", t.name.trim_end_matches('i'));
            copied(&mut b, &[t.name.trim_end_matches('i'), &integers], t.fields, Some(tag), obj, built);
            for (j, name) in t.fields.iter().enumerate() {
                given(&mut b, j, |b| {
                    b.convert(tmp, j, tag, Narrow::Wrap);
                    b.set_field(obj, *name, tmp);
                });
            }
            b.bind(built);
        }
    }
    b.ret(Args::one(obj));
    b.finish()
}

/// `Vector2(other)`: copy the fields of a value of one of `types` in the first parameter, and
/// continue at `built`. They are converted to the number type `to`.
fn copied(b: &mut Builder, types: &[&str], fields: &[&str], to: Option<u32>, obj: Reg, built: Label) {
    let (other, copy) = (b.label(), b.label());
    let (class, part) = (b.reg(), b.reg());
    for name in types {
        b.get_global(class, format!("@v.{name}"));
        b.emit(Op::InstanceOf { dst: part, src: 0, class });
        b.branch(part, true, copy);
    }
    b.jump(other);
    b.bind(copy);
    for name in fields {
        b.get_field(part, 0, *name);
        if let Some(to) = to { b.convert(part, part, to, Narrow::Wrap); }
        b.set_field(obj, *name, part);
    }
    if let [.., last @ "a"] = fields {
        given(b, 1, |b| {
            b.convert(part, 1, abi::NUM, Narrow::Wrap);
            b.set_field(obj, *last, part);
        });
    }
    b.jump(built);
    b.bind(other);
}

/// Set the part at `path` of the compound value in `obj` from parameter `from`.
fn set_part(b: &mut Builder, shape: &Shape, obj: Reg, path: &[&str], from: Reg) {
    let (part, inner) = (b.reg(), b.reg());
    let number = match path {
        [field] => shape.fields.iter().any(|f| f.name == *field && matches!(f.kind, Kind::Num)),
        _ => !shape.fields.iter().any(|f| f.name == path[0] && matches!(f.kind, Kind::Of("Basis"))),
    };
    let integer = shape.fields.iter().any(|f| f.name == path[0] && matches!(f.kind, Kind::Of("Vector2i")));
    if number { b.convert(part, from, if integer { abi::INT } else { abi::NUM }, Narrow::Wrap); } else { b.copy(part, from); }
    if let [outer, field] = path {
        b.get_field(inner, obj, *outer);
        b.set_field(inner, *field, part);
        b.set_field(obj, *outer, inner);
    } else {
        b.set_field(obj, path[0], part);
    }
}

/// `Color("red")` and `Color("#ff0000", alpha)`: a color named or written in the first parameter, which
/// continues at `built`.
fn color_from_text(b: &mut Builder, fields: &[&str], obj: Reg, built: Label) {
    let numbers = b.label();
    let (code, text, parsed, colors, lenient) = (b.reg(), b.reg(), b.reg(), b.reg(), b.reg());
    b.library(code, Intrinsic::TypeCode, [0]);
    b.constant(text, Const::Int(super::expr::kind_code(abi::ON_TEXT)));
    b.emit(Op::BranchCompare { op: Compare::Eq, lhs: code, rhs: text, when: false, to: numbers });
    b.get_global(colors, "@colors");
    b.constant(lenient, Const::Bool(false));
    b.library(parsed, Intrinsic::ParseHexColor, [0, colors, lenient]);
    b.branch_nil(parsed, true, built);
    for (k, name) in fields.iter().enumerate() {
        b.constant(code, Const::Int(k as i64));
        b.emit(Op::GetIndex { dst: text, on: parsed, key: code });
        b.set_field(obj, *name, text);
    }
    given(b, 1, |b| {
        b.convert(text, 1, abi::NUM, Narrow::Wrap);
        b.set_field(obj, fields[3], text);
    });
    b.jump(built);
    b.bind(numbers);
}

/// Run `body` when the caller supplied parameter `param`.
fn given(b: &mut Builder, param: Reg, body: impl FnOnce(&mut Builder)) {
    let (set, skip): (Label, Label) = (b.label(), b.label());
    b.branch_given(param, set);
    b.jump(skip);
    b.bind(set);
    body(b);
    b.bind(skip);
}

/// The type code of a static type, as the element labels of collections name it.
pub fn builtin_code(t: &Ty) -> i64 {
    match t {
        Ty::Builtin(id) => *id,
        Ty::Array(_) => vt::ARRAY,
        Ty::Dict(..) => vt::DICTIONARY,
        Ty::Enum => vt::INT,
        Ty::Class(_) | Ty::Native(_) => vt::OBJECT,
        Ty::Nil => vt::NIL,
        Ty::Any | Ty::Void => 0,
    }
}

impl Lower<'_> {
    /// Give `reg` the zero value of builtin type `id` when it is a value type or a packed array.
    /// Returns false for every other type.
    pub fn zero_value(&mut self, reg: Reg, id: i64) -> bool {
        if (29..=38).contains(&id) {
            if self.packed_values {
                let callee = self.b().reg();
                self.b().get_global(callee, Const::text(vt::NAMES[id as usize]));
                self.b().call(reg, callee, Args::none());
            } else {
                self.b().emit(Op::New { dst: reg, kind: abi::LIST, items: vec![] });
            }
            return true;
        }
        let Some(ty) = value_type_of_id(id) else { return false };
        let callee = self.b().reg();
        self.b().get_global(callee, ctor_global(ty));
        self.b().call(reg, callee, Args::none());
        true
    }

    /// Label the elements of the collection in `reg` with the element types of its static type `t`,
    /// so that stored values are converted as the language requires.
    pub fn bind_label_elements(&mut self, reg: Reg, t: &Ty) {
        let (key, value, mode) = match t {
            Ty::Array(el) => {
                let mode = match **el {
                    Ty::Builtin(vt::FLOAT) => 1,
                    Ty::Builtin(vt::STRING) => 2,
                    Ty::Builtin(vt::STRING_NAME) => 3,
                    _ => 0,
                };
                (0, builtin_code(el), mode)
            }
            Ty::Dict(k, v) => (builtin_code(k), builtin_code(v), 0),
            Ty::Builtin(id) if (29..=38).contains(id) && !self.packed_values => {
                let (element, mode) = match *id {
                    32 | 33 => (vt::FLOAT, 1),
                    34 => (vt::STRING, 0),
                    35 => (vt::VECTOR2, 0),
                    36 => (9, 0),
                    37 => (vt::COLOR, 0),
                    38 => (12, 0),
                    _ => (vt::INT, 0),
                };
                (i64::from(abi::LABEL_COPIED), element, mode)
            }
            _ => return,
        };
        if key == 0 && value == 0 {
            return;
        }
        let r = self.b().regs(6);
        self.b().copy(r, reg);
        match t {
            Ty::Array(el) | Ty::Dict(_, el) => match &**el {
                Ty::Class(c) => self.load_class(*c, r + 5),
                Ty::Native(n) => {
                    let global = self.native_global(n);
                    self.b().get_global(r + 5, global);
                }
                // `Array[Object]` names the root class.
                Ty::Builtin(vt::OBJECT) => {
                    let global = self.native_global("Object");
                    self.b().get_global(r + 5, global);
                }
                _ => self.b().constant(r + 5, Const::Nil),
            },
            _ => self.b().constant(r + 5, Const::Nil),
        }
        self.b().constant(r + 1, Const::Int(key));
        self.b().constant(r + 2, Const::Int(value));
        self.b().constant(r + 3, Const::Int(0));
        self.b().constant(r + 4, Const::Int(mode));
        self.b().library(reg, Intrinsic::TypeLabel, [r, r + 1, r + 2, r + 3, r + 4, r + 5]);
    }
}
