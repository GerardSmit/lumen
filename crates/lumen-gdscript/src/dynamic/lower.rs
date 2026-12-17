//! Operations for the extension opcodes and for the core opcodes whose GDScript semantics differ.

use lumen_vm::aot_abi::dynamic::{self as abi, Intrinsic};
use lumen_vm::bytecode::{Insn, Op as Core, Proto};
use lumen_vm::ir::{run, Args, Arith, Compare, Const, Narrow, Op, Operand, Over, Results};

use super::plan::{value_type_named, value_type_of_id, zero_vector, ClassRef, Handle, Plan, VALUE_TYPES};
use super::steps::{self, class_global, load_handle, raw_field_key, raw_static_key, spec, Out, ITER_STATE};
use super::Gd;
use crate::host::shape_table::Kind;
use crate::lang::{ext, op_from};
use crate::ops::Op as BinOp;
use crate::runtime::Runtime;
use crate::types::TypeSpec;
use crate::value::{vt, Value};

fn code_test(e: &mut Out<'_>, x: usize, dst: usize, code: i64) {
    let t = e.regs(2);
    e.library(t, Intrinsic::TypeCode, [x]);
    e.constant(t + 1, Const::Int(code));
    e.emit(Op::Compare { dst, op: Compare::Eq, lhs: t, rhs: t + 1 });
}

/// The language conversion of `R(b)`, then the representation the target type requires.
fn convert(e: &mut Out<'_>, a: usize, b: usize, id: Intrinsic, tag: u32) {
    e.library(a, id, [b]);
    e.emit(Op::Convert { dst: a, src: a, to: tag, narrow: Narrow::Wrap });
}

/// Label the collection in `a` with the element types of its static type.
pub(super) fn label_elements(e: &mut Out<'_>, plan: &Plan, a: usize, t: &TypeSpec) {
    let code = |t: &TypeSpec| t.builtin_id().unwrap_or(0);
    let (key, value, mode) = match t {
        TypeSpec::Array(el) => {
            let mode = match **el {
                TypeSpec::Builtin(vt::FLOAT) => 1,
                TypeSpec::Builtin(vt::STRING) => 2,
                TypeSpec::Builtin(vt::STRING_NAME) => 3,
                _ => 0,
            };
            (0, code(el), mode)
        }
        TypeSpec::Dict(k, v) => (code(k), code(v), 0),
        TypeSpec::Builtin(id) if (29..=38).contains(id) => {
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
    let r = e.regs(6);
    e.copy(r, a);
    match t {
        TypeSpec::Array(el) => match &**el {
            TypeSpec::Object(g) => match plan.ref_of(g) {
                Some(Handle::Global(name)) => e.get_global(r + 5, name),
                _ => e.constant(r + 5, Const::Nil),
            },
            _ => e.constant(r + 5, Const::Nil),
        },
        _ => e.constant(r + 5, Const::Nil),
    }
    e.constant(r + 1, Const::Int(key));
    e.constant(r + 2, Const::Int(value));
    e.constant(r + 3, Const::Int(0));
    e.constant(r + 4, Const::Int(mode));
    e.library(a, Intrinsic::TypeLabel, [r, r + 1, r + 2, r + 3, r + 4, r + 5]);
}

fn kind_code(kind: u8) -> i64 {
    16 + i64::from(kind)
}

impl Gd {
    fn class_of(&self, p: &Proto<Runtime>) -> Result<usize, String> {
        self.plan.proto_class.get(&Plan::proto_key(p)).copied().ok_or_else(|| format!("function {} does not belong to a known class", p.name))
    }

    fn text_const(p: &Proto<Runtime>, k: usize) -> Result<String, String> {
        p.consts.get(k).and_then(Value::as_text).map(str::to_owned).ok_or_else(|| "a member name that is not text".to_owned())
    }

    fn type_test(&self, e: &mut Out<'_>, t: &TypeSpec, x: usize, dst: usize) -> Result<(), String> {
        let instance_of = |e: &mut Out<'_>, class: &str| {
            let r = e.reg();
            e.get_global(r, class);
            e.emit(Op::InstanceOf { dst, src: x, class: r });
        };
        match t {
            TypeSpec::Variant => e.constant(dst, Const::Bool(true)),
            TypeSpec::Builtin(id) => match *id {
                vt::NIL => code_test(e, x, dst, 0),
                vt::BOOL => code_test(e, x, dst, 3),
                vt::INT => code_test(e, x, dst, 4),
                vt::FLOAT => code_test(e, x, dst, 5),
                vt::STRING | vt::NODE_PATH => code_test(e, x, dst, kind_code(abi::ON_TEXT)),
                vt::STRING_NAME => code_test(e, x, dst, abi::SYMBOL_CODE),
                vt::ARRAY => code_test(e, x, dst, kind_code(abi::ON_LIST)),
                vt::DICTIONARY => code_test(e, x, dst, kind_code(abi::ON_MAP)),
                vt::CALLABLE => code_test(e, x, dst, kind_code(abi::ON_FUNCTION)),
                vt::OBJECT => instance_of(e, "@n.Object"),
                id => match value_type_of_id(id) {
                    Some(ty) => instance_of(e, &format!("@v.{}", VALUE_TYPES[ty].name)),
                    None => return Err(format!("a type test against the built-in type {}", vt::NAMES.get(id as usize).copied().unwrap_or("?"))),
                },
            },
            TypeSpec::Array(_) => code_test(e, x, dst, kind_code(abi::ON_LIST)),
            TypeSpec::Dict(..) => code_test(e, x, dst, kind_code(abi::ON_MAP)),
            TypeSpec::Enum(_) => code_test(e, x, dst, 4),
            TypeSpec::Object(g) => {
                let h = self.plan.ref_of(g).ok_or("a type test against an unregistered class")?.clone();
                let r = e.reg();
                load_handle(e, r, &h);
                e.emit(Op::InstanceOf { dst, src: x, class: r });
            }
            _ => return Err("a type test against this type".into()),
        }
        Ok(())
    }

    pub(super) fn lower_ext(&self, p: &Proto<Runtime>, pc: usize, i: &Insn, e: &mut Out<'_>) -> Result<(), String> {
        let next = pc + usize::from(i.len);
        let (a, b, c) = (i.a(), i.b(), i.c());
        let aux = i.aux as usize;
        match i.opcode() {
            ext::MODULE => return steps::module(e, &self.plan),
            ext::NEW => return steps::instance(e, &self.plan, aux, usize::from(p.nparams)),
            ext::VNEW => return steps::value(e, aux, usize::from(p.nparams), next),
            ext::UTIL => {
                let arg = 0;
                match aux {
                    n if n >= 0x100 && n & 0xff == super::CALLABLE_FORWARD as usize => {
                        let name = self.plan.callable_names.get(n >> 8).ok_or("a utility callable that is not registered")?;
                        let t = e.regs(3);
                        e.emit(Op::RestList { dst: t, tuple: false });
                        e.get_global(t + 1, name);
                        e.emit(Op::CallList { dst: t + 2, callee: t + 1, list: t, names: None });
                        e.copy(a, t + 2);
                    }
                    0..=2 => {
                        let id = [Intrinsic::Floor, Intrinsic::Ceil, Intrinsic::Round][aux];
                        e.library(a, id, [arg]);
                        e.emit(Op::Convert { dst: a, src: a, to: abi::INT, narrow: Narrow::Wrap });
                    }
                    3 => {
                        let t = e.reg();
                        let cases = [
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
                        for (code, id) in cases {
                            e.constant(a, Const::Int(id));
                            code_test(e, arg, t, code);
                            e.emit(Op::Branch { test: t, when: true, to: next });
                        }
                        for v in VALUE_TYPES {
                            let id = vt::by_name(v.name).ok_or("a vector type without a type id")?;
                            let g = e.reg();
                            e.constant(a, Const::Int(id));
                            e.get_global(g, &format!("@v.{}", v.name));
                            e.emit(Op::InstanceOf { dst: t, src: arg, class: g });
                            e.emit(Op::Branch { test: t, when: true, to: next });
                        }
                        e.constant(a, Const::Int(vt::OBJECT));
                    }
                    4 => {
                        let t = e.regs(3);
                        e.emit(Op::RestList { dst: t, tuple: false });
                        e.library(t, Intrinsic::ListTruncateNumbers, [t]);
                        e.constant(t + 1, Const::Native(Intrinsic::Range));
                        e.emit(Op::CallList { dst: t + 2, callee: t + 1, list: t, names: None });
                        e.library(a, Intrinsic::ListFrom, [t + 2]);
                    }
                    7 => {
                        e.constant(a, Const::Nil);
                        e.emit(Op::BranchNil { test: 0, when: true, empty: false, to: next });
                        e.emit(Op::GetIndex { dst: a, on: 0, key: 1 });
                    }
                    n if n >= 0x100 && n & 0xff == super::PACKED_NEW as usize => {
                        let t = e.regs(3);
                        e.emit(Op::RestList { dst: t, tuple: false });
                        e.constant(t + 1, Const::Native(Intrinsic::ListFrom));
                        e.emit(Op::CallList { dst: a, callee: t + 1, list: t, names: None });
                        label_elements(e, &self.plan, a, &TypeSpec::Builtin((n >> 8) as i64));
                    }
                    8 => {
                        let t = e.regs(2);
                        e.library(a, Intrinsic::IsShared, [arg]);
                        e.emit(Op::Branch { test: a, when: false, to: next });
                        e.get_global(t, "@freed");
                        e.emit(Op::InstanceOf { dst: t, src: arg, class: t });
                        e.constant(t + 1, Const::Bool(false));
                        e.emit(Op::Compare { dst: a, op: Compare::Eq, lhs: t, rhs: t + 1 });
                    }
                    13 => {
                        let t = e.regs(2);
                        e.emit(Op::RestList { dst: t, tuple: false });
                        e.constant(t + 1, Const::Native(Intrinsic::TextJoined));
                        e.emit(Op::CallList { dst: a, callee: t + 1, list: t, names: None });
                    }
                    14 => e.library(a, Intrinsic::TextFromCode, [arg]),
                    15 => {
                        let t = e.regs(2);
                        e.copy(t, 0);
                        e.copy(t + 1, 1);
                        e.library(a, Intrinsic::NumberText, [t, t + 1]);
                    }
                    10 | 11 => {
                        let t = e.regs(2);
                        let prefix: &[u8] = if aux == 10 { b">> ERROR: " } else { b">> WARNING: " };
                        e.constant(t, Const::Text(prefix.to_vec()));
                        e.emit(Op::RestList { dst: t + 1, tuple: false });
                        e.library(a, Intrinsic::PrintListError, [t, t + 1]);
                    }
                    5 => {
                        let t = e.regs(2);
                        e.library(t, Intrinsic::Abs, [arg]);
                        e.constant(t + 1, Const::Num(0.00001));
                        e.emit(Op::Compare { dst: a, op: Compare::Lt, lhs: t, rhs: t + 1 });
                    }
                    6 => {
                        let t = e.regs(3);
                        e.emit(Op::Compare { dst: a, op: Compare::Eq, lhs: 0, rhs: 1 });
                        e.emit(Op::Branch { test: a, when: true, to: next });
                        e.library(t, Intrinsic::Abs, [0]);
                        e.constant(t + 1, Const::Num(0.00001));
                        e.emit(Op::Binary { dst: t, op: Arith::Mul, lhs: t, rhs: Operand::Reg(t + 1), in_place: false });
                        e.library(t, Intrinsic::Max, [t, t + 1]);
                        e.emit(Op::Binary { dst: t + 1, op: Arith::Sub, lhs: 0, rhs: Operand::Reg(1), in_place: false });
                        e.library(t + 1, Intrinsic::Abs, [t + 1]);
                        e.emit(Op::Compare { dst: a, op: Compare::Lt, lhs: t + 1, rhs: t });
                    }
                    _ => return Err("an unknown utility function".into()),
                }
            }
            ext::VMETH if (super::COLOR_HTML_VALID..=super::COLOR_FROM_STRING).contains(&((aux & 0xff) as u32)) => {
                let method = (aux & 0xff) as u32;
                let f = e.regs(5);
                let (l, c) = (e.reg(), e.reg());
                if method == super::COLOR_HTML_VALID {
                    e.library(l, Intrinsic::ParseHexColor, [1]);
                    e.constant(a, Const::Bool(false));
                    e.emit(Op::BranchNil { test: l, when: true, empty: false, to: next });
                    e.constant(a, Const::Bool(true));
                    return Ok(());
                }
                if method == super::COLOR_FROM_STRING {
                    e.copy(a, 2);
                    let q = e.regs(3);
                    e.copy(q, 1);
                    e.get_global(q + 1, "@colors");
                    e.constant(q + 2, Const::Bool(true));
                    e.library(l, Intrinsic::ParseHexColor, [q, q + 1, q + 2]);
                    e.library(c, Intrinsic::Length, [l]);
                    let four = e.reg();
                    e.constant(four, Const::Int(4));
                    e.emit(Op::Compare { dst: four, op: Compare::Eq, lhs: c, rhs: four });
                    e.emit(Op::Branch { test: four, when: false, to: next });
                }
                e.get_global(f, "@t.Color");
                if method == super::COLOR_HTML {
                    e.library(l, Intrinsic::ParseHexColor, [1]);
                }
                for k in 0..4usize {
                    let dst = f + 1 + k;
                    if method == super::COLOR_HTML || method == super::COLOR_FROM_STRING {
                        e.constant(c, Const::Int(k as i64));
                        e.emit(Op::GetIndex { dst, on: l, key: c });
                    } else {
                        e.constant(c, Const::Int(24 - 8 * k as i64));
                        e.emit(Op::Binary { dst, op: Arith::Shr, lhs: 1, rhs: Operand::Reg(c), in_place: false });
                        e.constant(c, Const::Int(0xff));
                        e.emit(Op::Binary { dst, op: Arith::And, lhs: dst, rhs: Operand::Reg(c), in_place: false });
                    }
                    if method == super::COLOR_HEX {
                        e.emit(Op::Convert { dst, src: dst, to: abi::NUM, narrow: Narrow::Wrap });
                        e.constant(c, Const::Num(255.0));
                        e.emit(Op::Binary { dst, op: Arith::Div, lhs: dst, rhs: Operand::Reg(c), in_place: false });
                    }
                }
                e.emit(Op::Call { callee: f, receiver: None, args: Args::run(f + 1, 4), results: Results::one(f) });
                e.copy(a, f);
            }
            ext::VMETH if aux & 0xff == super::SHAPE_METHOD as usize => {
                let m = *self.plan.shape_methods.get(aux >> 8).ok_or("a geometry method that is not registered")?;
                let first = usize::from(!m.is_static);
                let mut kinds: Vec<(usize, &str)> = Vec::new();
                if !m.is_static {
                    kinds.push((0, m.on));
                }
                for (k, c) in m.args.chars().enumerate() {
                    kinds.push((first + k, match c {
                        'f' => "",
                        's' => m.on,
                        '2' => "Vector2",
                        '3' => "Vector3",
                        'j' => "Vector2i",
                        _ => return Err("an unknown geometry argument".into()),
                    }));
                }
                let integers = match m.ret {
                    lumen_common::geometry::Ret::Int => true,
                    lumen_common::geometry::Ret::Shape(name) => value_type_named(name).is_some_and(|ty| VALUE_TYPES[ty].int),
                    _ => false,
                };
                let code = e.regs(1 + kinds.len());
                e.constant(code, Const::Int(i64::from(m.op as u16) | if integers { 0x1_0000 } else { 0 }));
                for (k, (register, name)) in kinds.iter().enumerate() {
                    let slot = code + 1 + k;
                    if name.is_empty() {
                        e.copy(slot, *register);
                        continue;
                    }
                    let paths = flat_paths(name);
                    let parts = e.regs(paths.len());
                    for (n, path) in paths.iter().enumerate() {
                        e.get_field(parts + n, *register, path[0]);
                        for step in &path[1..] {
                            e.get_field(parts + n, parts + n, *step);
                        }
                    }
                    e.library(slot, Intrinsic::ListOf, run(parts, paths.len()));
                }
                let result = e.reg();
                e.library(result, Intrinsic::ShapeOp, run(code, 1 + kinds.len()));
                match m.ret {
                    lumen_common::geometry::Ret::Shape(name) => {
                        let mut at = 0;
                        let built = build_value(e, name, result, &mut at)?;
                        e.copy(a, built);
                    }
                    _ => e.copy(a, result),
                }
            }
            ext::VMETH if aux & 0xff == super::OBJECT_CLASS_NAME as usize => {
                let name = self.plan.object_names.get(aux >> 8).ok_or("a class name that is not registered")?;
                e.constant(a, Const::Text(name.as_bytes().to_vec()));
            }
            ext::VMETH if aux & 0xff == super::FREED_TEXT as usize => e.constant(a, Const::Text(b"<Freed Object>".to_vec())),
            ext::VMETH if aux & 0xff == super::OBJECT_FREE as usize => {
                let t = e.reg();
                e.library(t, Intrinsic::MapClear, [0]);
                e.get_global(t, "@freed");
                e.emit(Op::SetPrototype { on: 0, proto: t });
                e.constant(a, Const::Nil);
            }
            ext::VMETH if aux & 0xff == super::NATIVE_NEW as usize => e.emit(Op::NewObject { dst: a, kind: abi::OBJECT, proto: 0 }),
            ext::VMETH if aux & 0xff == super::RAW_GETTER as usize => {
                let (class, field) = (aux >> 16, (aux >> 8) & 0xff);
                let key = raw_field_key(&self.plan, class, field).ok_or("a raw read of an unknown field")?;
                e.get_field(a, 0, &key);
            }
            ext::VMETH => {
                let t = &VALUE_TYPES[aux >> 8];
                if aux & 0xff == super::TEXT_METHOD as usize {
                    let shape = t.shape.ok_or("a print form for a type without a shape")?;
                    let f = e.regs(1 + shape.args.len());
                    e.constant(f, Const::Text(shape.template.as_bytes().to_vec()));
                    for (k, path) in shape.args.iter().enumerate() {
                        let r = f + 1 + k;
                        e.get_field(r, 0, path[0]);
                        for step in &path[1..] {
                            e.get_field(r, r, *step);
                        }
                    }
                    e.library(a, Intrinsic::TextFormatBraces, run(f, 1 + shape.args.len()));
                    return Ok(());
                }
                return Err("a method of a type without a print form".into());
            }
            ext::ITER_START | ext::ITER_ADVANCE => {
                let starting = i.opcode() == ext::ITER_START;
                let (get_ok, advance) = (next + 1, next);
                let arg = e.reg();
                e.get_field(arg, 0, ITER_STATE);
                if starting {
                    e.emit(Op::BranchNil { test: arg, when: false, empty: false, to: advance });
                    e.emit(Op::New { dst: arg, kind: abi::LIST, items: vec![arg] });
                    e.set_field(0, ITER_STATE, arg);
                }
                let f = e.regs(3);
                e.emit(Op::Method { dst: f, on: 0, name: if starting { "_iter_init" } else { "_iter_next" }.into() });
                e.copy(f + 2, arg);
                e.emit(Op::Call { callee: f, receiver: None, args: Args::run(f + 1, 2), results: Results::one(f) });
                e.emit(Op::Branch { test: f, when: true, to: if starting { get_ok } else { advance } });
                e.constant(arg, Const::Nil);
                e.set_field(0, ITER_STATE, arg);
                e.emit(Op::Fail { code: abi::STOPPED });
            }
            ext::ITER_GET => {
                let t = e.regs(3);
                e.get_field(t, 0, ITER_STATE);
                e.constant(t + 1, Const::Int(0));
                e.emit(Op::GetIndex { dst: t, on: t, key: t + 1 });
                let f = e.regs(3);
                e.emit(Op::Method { dst: f, on: 0, name: "_iter_get".into() });
                e.copy(f + 2, t);
                e.emit(Op::Call { callee: f, receiver: None, args: Args::run(f + 1, 2), results: Results::one(f) });
                e.copy(a, f);
            }
            ext::ARGC => {
                let nuser = p.data.nuser as usize;
                let t = e.regs(2);
                e.emit(Op::ArgCount { dst: t });
                e.constant(t + 1, Const::Int(1));
                e.emit(Op::Binary { dst: t, op: Arith::Sub, lhs: t, rhs: Operand::Reg(t + 1), in_place: false });
                e.constant(t + 1, Const::Int(nuser as i64));
                e.library(a, Intrinsic::Min, [t, t + 1]);
                if p.data.rest {
                    e.emit(Op::RestList { dst: 1 + nuser, tuple: false });
                }
            }
            ext::COERCE => {
                let t = p.data.types.get(aux).ok_or("a coercion to an unknown type")?;
                label_elements(e, &self.plan, a, t);
                match t {
                    TypeSpec::Builtin(vt::INT) | TypeSpec::Enum(_) => e.emit(Op::Convert { dst: a, src: a, to: abi::INT, narrow: Narrow::Wrap }),
                    TypeSpec::Builtin(vt::FLOAT) => e.emit(Op::Convert { dst: a, src: a, to: abi::NUM, narrow: Narrow::Wrap }),
                    TypeSpec::Builtin(vt::ARRAY) | TypeSpec::Array(_) if b == 1 => {
                        e.emit(Op::BranchNil { test: a, when: false, empty: false, to: next });
                        e.emit(Op::New { dst: a, kind: abi::LIST, items: vec![] });
                        label_elements(e, &self.plan, a, t);
                    }
                    TypeSpec::Builtin(vt::DICTIONARY) | TypeSpec::Dict(..) if b == 1 => {
                        e.emit(Op::BranchNil { test: a, when: false, empty: false, to: next });
                        e.emit(Op::New { dst: a, kind: abi::MAP, items: vec![] });
                        label_elements(e, &self.plan, a, t);
                    }
                    TypeSpec::Builtin(id) if b == 1 && (29..=38).contains(id) => {
                        e.emit(Op::BranchNil { test: a, when: false, empty: false, to: next });
                        e.emit(Op::New { dst: a, kind: abi::LIST, items: vec![] });
                        label_elements(e, &self.plan, a, t);
                    }
                    TypeSpec::Builtin(id) if b == 1 => {
                        if let Some(ty) = value_type_of_id(*id) {
                            e.emit(Op::BranchNil { test: a, when: false, empty: false, to: next });
                            spec(e, &zero_vector(ty), a);
                        }
                    }
                    _ => {}
                }
            }
            ext::ISREF => e.library(a, Intrinsic::IsShared, [b]),
            ext::NEWARRAY => e.emit(Op::New { dst: a, kind: abi::LIST, items: run(b, aux) }),
            ext::NEWDICT => e.emit(Op::New { dst: a, kind: abi::MAP, items: run(b, 2 * aux) }),
            ext::BIN => match op_from(i.aux) {
                BinOp::Mod => {
                    let t = e.regs(2);
                    e.copy(t, b);
                    e.copy(t + 1, c);
                    e.library(a, Intrinsic::TextFormatPercent, [t, t + 1]);
                }
                BinOp::Shl => e.emit(Op::Binary { dst: a, op: Arith::Shl, lhs: b, rhs: Operand::Reg(c), in_place: false }),
                BinOp::Shr => e.emit(Op::Binary { dst: a, op: Arith::Shr, lhs: b, rhs: Operand::Reg(c), in_place: false }),
                BinOp::BitAnd => e.emit(Op::Binary { dst: a, op: Arith::And, lhs: b, rhs: Operand::Reg(c), in_place: false }),
                BinOp::BitOr => e.emit(Op::Binary { dst: a, op: Arith::Or, lhs: b, rhs: Operand::Reg(c), in_place: false }),
                BinOp::BitXor => e.emit(Op::Binary { dst: a, op: Arith::Xor, lhs: b, rhs: Operand::Reg(c), in_place: false }),
                BinOp::In => e.emit(Op::Contains { dst: a, item: b, on: c }),
                BinOp::Eq => e.emit(Op::Compare { dst: a, op: Compare::Eq, lhs: b, rhs: c }),
                BinOp::Ne => e.emit(Op::Compare { dst: a, op: Compare::Ne, lhs: b, rhs: c }),
                BinOp::Lt => e.emit(Op::Compare { dst: a, op: Compare::Lt, lhs: b, rhs: c }),
                BinOp::Le => e.emit(Op::Compare { dst: a, op: Compare::Le, lhs: b, rhs: c }),
                BinOp::Gt => e.emit(Op::Compare { dst: a, op: Compare::Gt, lhs: b, rhs: c }),
                BinOp::Ge => e.emit(Op::Compare { dst: a, op: Compare::Ge, lhs: b, rhs: c }),
                BinOp::Add => e.emit(Op::Binary { dst: a, op: Arith::Add, lhs: b, rhs: Operand::Reg(c), in_place: false }),
                BinOp::Sub => e.emit(Op::Binary { dst: a, op: Arith::Sub, lhs: b, rhs: Operand::Reg(c), in_place: false }),
                BinOp::Mul => e.emit(Op::Binary { dst: a, op: Arith::Mul, lhs: b, rhs: Operand::Reg(c), in_place: false }),
                BinOp::Div => e.emit(Op::Binary { dst: a, op: Arith::Div, lhs: b, rhs: Operand::Reg(c), in_place: false }),
                BinOp::Pow => e.emit(Op::Binary { dst: a, op: Arith::Pow, lhs: b, rhs: Operand::Reg(c), in_place: false }),
            },
            ext::UNOP => {
                if c == 0 {
                    e.copy(a, b);
                } else {
                    e.emit(Op::Invert { dst: a, src: b });
                }
            }
            ext::IS => {
                let t = p.data.types.get(aux).ok_or("a type test against an unknown type")?;
                self.type_test(e, t, b, a)?;
                if c == 1 {
                    e.emit(Op::Truth { dst: a, src: a, negate: true });
                }
            }
            ext::AS => {
                let t = p.data.types.get(aux).ok_or("a cast to an unknown type")?;
                match t {
                    TypeSpec::Builtin(vt::INT) | TypeSpec::Enum(_) => convert(e, a, b, Intrinsic::ToInteger, abi::INT),
                    TypeSpec::Builtin(vt::FLOAT) => convert(e, a, b, Intrinsic::ToNumber, abi::NUM),
                    TypeSpec::Builtin(vt::BOOL) => e.library(a, Intrinsic::ToBool, [b]),
                    TypeSpec::Builtin(vt::STRING) => e.library(a, Intrinsic::ToText, [b]),
                    TypeSpec::Object(_) => {
                        let ok = e.reg();
                        self.type_test(e, t, b, ok)?;
                        e.copy(a, b);
                        e.emit(Op::Branch { test: ok, when: true, to: next });
                        e.constant(a, Const::Nil);
                    }
                    _ => e.copy(a, b),
                }
            }
            ext::SETF => {
                let name = Self::text_const(p, aux)?;
                e.emit(Op::CopyValue { dst: a, src: a });
                let old = e.regs(3);
                e.copy(old, a);
                e.constant(old + 1, Const::Text(name.as_bytes().to_vec()));
                e.constant(old + 2, Const::Nil);
                e.library(old, Intrinsic::MapGetOr, [old, old + 1, old + 2]);
                let pair = e.regs(2);
                e.copy(pair, b);
                e.copy(pair + 1, old);
                e.library(pair, Intrinsic::SameNumberKind, [pair, pair + 1]);
                e.set_field(a, &name, pair);
            }
            ext::SETI => {
                e.emit(Op::CopyValue { dst: a, src: a });
                e.emit(Op::SetIndex { on: a, key: b, src: c });
            }
            ext::GETRAW => {
                let key = raw_field_key(&self.plan, self.class_of(p)?, aux).ok_or("a raw read of an unknown field")?;
                e.get_field(a, b, &key);
            }
            ext::SETRAW => {
                let class = self.class_of(p)?;
                let key = raw_field_key(&self.plan, class, aux).ok_or("a raw write of an unknown field")?;
                let ty = &self.plan.classes[class].fields[aux].ty;
                let tag = match ty {
                    TypeSpec::Builtin(vt::INT) | TypeSpec::Enum(_) => Some(abi::INT),
                    TypeSpec::Builtin(vt::FLOAT) => Some(abi::NUM),
                    _ => None,
                };
                match tag {
                    Some(tag) => {
                        let t = e.reg();
                        e.emit(Op::Convert { dst: t, src: a, to: tag, narrow: Narrow::Wrap });
                        e.set_field(b, &key, t);
                    }
                    None => e.set_field(b, &key, a),
                }
            }
            ext::GETRAW_STATIC => {
                let key = raw_static_key(&self.plan, self.class_of(p)?, &Self::text_const(p, aux)?);
                e.get_field(a, b, &key);
            }
            ext::SETRAW_STATIC => {
                let key = raw_static_key(&self.plan, self.class_of(p)?, &Self::text_const(p, aux)?);
                e.set_field(b, &key, a);
            }
            ext::SUPER => {
                let class = self.class_of(p)?;
                let parent = self.plan.classes[class].base.as_ref().ok_or("super outside a derived class")?;
                let name = Self::text_const(p, aux)?;
                let mut owner = parent.clone();
                while let ClassRef::Script(c) = &owner {
                    let k = &self.plan.classes[*c];
                    match &k.base {
                        Some(b) if !k.methods.iter().any(|(n, _)| *n == name) => owner = b.clone(),
                        _ => break,
                    }
                }
                let t = e.regs(3);
                e.get_global(t, &class_global(&self.plan, &owner));
                e.constant(t + 1, Const::Text(name.as_bytes().to_vec()));
                e.constant(t + 2, Const::Nil);
                e.library(a, Intrinsic::MapGetOr, [t, t + 1, t + 2]);
            }
            ext::AWAIT => e.emit(Op::Await { dst: a, src: b }),
            ext::RANGE => {
                let t = e.regs(4);
                match c {
                    1 => {
                        e.constant(t, Const::Int(0));
                        e.emit(Op::Convert { dst: t + 1, src: b, to: abi::INT, narrow: Narrow::Wrap });
                    }
                    _ => {
                        e.emit(Op::Convert { dst: t, src: b, to: abi::INT, narrow: Narrow::Wrap });
                        e.emit(Op::Convert { dst: t + 1, src: b + 1, to: abi::INT, narrow: Narrow::Wrap });
                    }
                }
                if c >= 3 {
                    e.emit(Op::Convert { dst: t + 2, src: b + 2, to: abi::INT, narrow: Narrow::Wrap });
                } else {
                    e.constant(t + 2, Const::Int(1));
                }
                e.library(t + 3, Intrinsic::Sign, [t + 2]);
                e.emit(Op::Convert { dst: t + 3, src: t + 3, to: abi::INT, narrow: Narrow::Wrap });
                e.emit(Op::Binary { dst: a, op: Arith::Sub, lhs: t + 1, rhs: Operand::Reg(t + 3), in_place: false });
                e.copy(a + 1, t + 2);
                e.copy(a + 2, t);
            }
            ext::MATCH => e.emit(Op::Compare { dst: a, op: Compare::Strict, lhs: b, rhs: c }),
            ext::MATCH_ARR | ext::MATCH_DICT => {
                let kind = if i.opcode() == ext::MATCH_ARR { abi::ON_LIST } else { abi::ON_MAP };
                code_test(e, b, a, kind_code(kind));
                e.emit(Op::Branch { test: a, when: false, to: next });
                let t = e.regs(2);
                e.emit(Op::Length { dst: t, src: b });
                e.constant(t + 1, Const::Int(aux as i64));
                e.emit(Op::Compare { dst: a, op: if c == 1 { Compare::Ge } else { Compare::Eq }, lhs: t, rhs: t + 1 });
            }
            ext::ASSERT => {
                let t = e.regs(2);
                e.copy(t, a);
                e.copy(t + 1, b);
                e.library(t, Intrinsic::Assert, [t, t + 1]);
            }
            ext::LAMBDA => {
                let t = e.regs(2);
                e.copy(t, a);
                e.copy(t + 1, 0);
                e.library(a, Intrinsic::Bind, [t, t + 1]);
            }
            ext::MKCALLABLE => e.copy(a, b),
            ext::CONV if c == 0 => convert(e, a, b, Intrinsic::ToNumber, abi::NUM),
            ext::CONV => convert(e, a, b, Intrinsic::ToInteger, abi::INT),
            ext::GETNODE => return Err("GDScript node paths ($ and %)".into()),
            op => return Err(format!("GDScript extension opcode {op}")),
        }
        Ok(())
    }

    /// Operations for a core instruction whose GDScript meaning differs. False leaves the instruction
    /// to the shared translation.
    pub(super) fn lower_core(&self, p: &Proto<Runtime>, pc: usize, i: &Insn, e: &mut Out<'_>) -> Result<bool, String> {
        let a = i.a();
        match i.op() {
            Some(Core::LoadK) => self.load_constant(p, a, i.du(), e),
            Some(Core::LoadKX) => self.load_constant(p, a, i.aux as usize, e),
            Some(Core::GetUpval) if i.b() == 0 => {
                let class = self.class_of(p)?;
                e.get_global(a, &format!("@c{class}"));
                Ok(true)
            }
            Some(Core::LoadNil) if p.data.catch == Some((pc, a as u8)) => {
                // Ordinary control also ends here, with nothing caught.
                e.emit(Op::BranchNil { test: a, when: true, empty: false, to: pc + 1 });
                let t = e.reg();
                e.library(t, Intrinsic::RecordFailure, [a]);
                e.library(a, Intrinsic::PrintError, [a]);
                e.constant(a, Const::Nil);
                Ok(true)
            }
            Some(Core::ForGenPrep) => {
                let target = i.target(pc).ok_or("a malformed loop")?;
                e.emit(Op::Iterate { dst: a + 1, src: a, over: Over::Default });
                e.emit(Op::Jump { to: target });
                Ok(true)
            }
            Some(Core::ForGenCall) => {
                e.emit(Op::Next { dst: a + 4, iterator: a + 1, has: a + 3 });
                Ok(true)
            }
            Some(Core::ForGenLoop) => {
                let target = i.target(pc).ok_or("a malformed loop")?;
                e.emit(Op::Branch { test: a + 3, when: true, to: target });
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// Load constant `k` into register `a`, when it is a value the module holds as a global.
    fn load_constant(&self, p: &Proto<Runtime>, a: usize, k: usize, e: &mut Out<'_>) -> Result<bool, String> {
        let g = match p.consts.get(k) {
            Some(Value::Class(g) | Value::Array(g) | Value::Dict(g) | Value::Host(g)) => g,
            Some(v @ Value::Callable(_)) if super::plan::utility_callable(v).is_some() => {
                e.get_global(a, &format!("@u.{}", super::plan::utility_callable(v).unwrap_or_default()));
                return Ok(true);
            }
            Some(Value::StrName(s)) => {
                e.constant(a, Const::Text(s.as_str().as_bytes().to_vec()));
                e.library(a, Intrinsic::ToSymbol, [a]);
                return Ok(true);
            }
            _ => return Ok(false),
        };
        let h = self.plan.ref_of(g).ok_or("a constant that was not collected")?.clone();
        load_handle(e, a, &h);
        Ok(true)
    }
}

/// The field paths of the components of a value type, in order.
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

/// Builds a value of a type from the numbers of the list in `list`, starting at `at`.
fn build_value(e: &mut Out<'_>, name: &str, list: usize, at: &mut i64) -> Result<usize, String> {
    let ty = value_type_named(name).ok_or("a result of an unknown type")?;
    let t = &VALUE_TYPES[ty];
    let parts: Vec<Option<&'static str>> = match t.shape {
        None => t.fields.iter().map(|_| None).collect(),
        Some(shape) => shape.fields.iter().map(|f| match f.kind {
            Kind::Num => None,
            Kind::Of(inner) => Some(inner),
        }).collect(),
    };
    let f = e.regs(1 + parts.len());
    e.get_global(f, &format!("@t.{}", t.name));
    for (k, part) in parts.iter().enumerate() {
        match part {
            None => {
                let index = e.reg();
                e.constant(index, Const::Int(*at));
                e.emit(Op::GetIndex { dst: f + 1 + k, on: list, key: index });
                *at += 1;
            }
            Some(inner) => {
                let built = build_value(e, inner, list, at)?;
                e.copy(f + 1 + k, built);
            }
        }
    }
    e.emit(Op::Call { callee: f, receiver: None, args: Args::run(f + 1, parts.len()), results: Results::one(f) });
    Ok(f)
}
