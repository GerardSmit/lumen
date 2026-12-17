//! Extension opcodes and the core opcodes whose GDScript semantics differ, as steps.

use lumen_vm::aot_abi::dynamic::{self as abi, Intrinsic, Service};
use lumen_vm::bytecode::jit::llvm::dynamic::{Const, Step};
use lumen_vm::bytecode::{Insn, Op, Proto};

use super::plan::{value_type_named, value_type_of_id, zero_vector, ClassRef, Handle, Plan, VALUE_TYPES};
use crate::host::shape_table::Kind;
use super::steps::{self, class_global, raw_field_key, raw_static_key, Emit, ITER_STATE};
use super::Gd;
use crate::lang::{ext, op_from};
use crate::ops::Op as BinOp;
use crate::runtime::Runtime;
use crate::types::TypeSpec;
use crate::value::{vt, Value};

type Lowered = Result<(Vec<Step>, usize), String>;

const CMP_EQ: u32 = 0;
const CMP_GE: u32 = 5;
const ARITH_SUB: u32 = 1;

fn code_test(e: &mut Emit, x: usize, dst: usize, code: i64) {
    let t = e.regs(2);
    e.intrinsic(t, Intrinsic::TypeCode, x, 1);
    e.load(t + 1, Const::Int(code));
    e.svc(Service::Compare, dst, t, t + 1, CMP_EQ);
}

/// The language conversion of `R(b)`, then the representation the target type requires.
fn convert(e: &mut Emit, a: usize, b: usize, id: Intrinsic, tag: u32) {
    e.intrinsic(a, id, b, 1);
    e.svc(Service::Convert, a, a, 0, tag);
}

/// Label the collection in `a` with the element types of its static type.
pub(super) fn label_elements(e: &mut Emit, plan: &Plan, a: usize, t: &TypeSpec) {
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
                _ => e.load(r + 5, Const::Nil),
            },
            _ => e.load(r + 5, Const::Nil),
        },
        _ => e.load(r + 5, Const::Nil),
    }
    e.load(r + 1, Const::Int(key));
    e.load(r + 2, Const::Int(value));
    e.load(r + 3, Const::Int(0));
    e.load(r + 4, Const::Int(mode));
    e.intrinsic(a, Intrinsic::TypeLabel, r, 6);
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

    fn type_test(&self, e: &mut Emit, t: &TypeSpec, x: usize, dst: usize) -> Result<(), String> {
        let instance_of = |e: &mut Emit, class: &str| {
            let r = e.reg();
            e.get_global(r, class);
            e.svc(Service::InstanceOf, dst, x, r, 0);
        };
        match t {
            TypeSpec::Variant => e.load(dst, Const::Bool(true)),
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
                e.load_handle(r, &h);
                e.svc(Service::InstanceOf, dst, x, r, 0);
            }
            _ => return Err("a type test against this type".into()),
        }
        Ok(())
    }

    pub(super) fn lower_ext(&self, p: &Proto<Runtime>, pc: usize, i: &Insn) -> Lowered {
        let base = usize::from(p.max_stack);
        let next = pc + usize::from(i.len);
        let (a, b, c) = (i.a(), i.b(), i.c());
        let aux = i.aux as usize;
        let mut e = Emit::new(base);
        match i.opcode() {
            ext::MODULE => return Ok(steps::module(&self.plan, base)),
            ext::NEW => return Ok(steps::instance(&self.plan, aux, base, usize::from(p.nparams))),
            ext::VNEW => return Ok(steps::value(aux, base, usize::from(p.nparams), next)),
            ext::UTIL => {
                let arg = 0;
                match aux {
                    n if n >= 0x100 && n & 0xff == super::CALLABLE_FORWARD as usize => {
                        let name = self.plan.callable_names.get(n >> 8).ok_or("a utility callable that is not registered")?;
                        let t = e.regs(3);
                        e.svc(Service::RestList, t, 0, 0, 0);
                        e.get_global(t + 1, name);
                        e.svc(Service::CallList, t + 2, t + 1, t, 0);
                        e.copy(a, t + 2);
                    }
                    0..=2 => {
                        let id = [Intrinsic::Floor, Intrinsic::Ceil, Intrinsic::Round][aux];
                        e.intrinsic(a, id, arg, 1);
                        e.svc(Service::Convert, a, a, 0, abi::INT);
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
                            e.load(a, Const::Int(id));
                            code_test(&mut e, arg, t, code);
                            e.push(Step::Branch { test: t, when: true, target: next });
                        }
                        for v in VALUE_TYPES {
                            let id = vt::by_name(v.name).ok_or("a vector type without a type id")?;
                            let g = e.reg();
                            e.load(a, Const::Int(id));
                            e.get_global(g, &format!("@v.{}", v.name));
                            e.svc(Service::InstanceOf, t, arg, g, 0);
                            e.push(Step::Branch { test: t, when: true, target: next });
                        }
                        e.load(a, Const::Int(vt::OBJECT));
                    }
                    4 => {
                        let t = e.regs(3);
                        e.svc(Service::RestList, t, 0, 0, 0);
                        e.intrinsic(t, Intrinsic::ListTruncateNumbers, t, 1);
                        e.load(t + 1, Const::Native(Intrinsic::Range));
                        e.svc(Service::CallList, t + 2, t + 1, t, 0);
                        e.intrinsic(a, Intrinsic::ListFrom, t + 2, 1);
                    }
                    7 => {
                        e.load(a, Const::Nil);
                        e.push(Step::BranchNil { test: 0, when: true, empty: false, target: next });
                        e.svc(Service::GetIndex, a, 0, 1, 0);
                    }
                    n if n >= 0x100 && n & 0xff == super::PACKED_NEW as usize => {
                        let t = e.regs(3);
                        e.svc(Service::RestList, t, 0, 0, 0);
                        e.load(t + 1, Const::Native(Intrinsic::ListFrom));
                        e.svc(Service::CallList, a, t + 1, t, 0);
                        label_elements(&mut e, &self.plan, a, &TypeSpec::Builtin((n >> 8) as i64));
                    }
                    8 => {
                        let t = e.regs(2);
                        e.intrinsic(a, Intrinsic::IsShared, arg, 1);
                        e.push(Step::Branch { test: a, when: false, target: next });
                        e.get_global(t, "@freed");
                        e.svc(Service::InstanceOf, t, arg, t, 0);
                        e.load(t + 1, Const::Bool(false));
                        e.svc(Service::Compare, a, t, t + 1, CMP_EQ);
                    }
                    13 => {
                        let t = e.regs(2);
                        e.svc(Service::RestList, t, 0, 0, 0);
                        e.load(t + 1, Const::Native(Intrinsic::TextJoined));
                        e.svc(Service::CallList, a, t + 1, t, 0);
                    }
                    14 => e.intrinsic(a, Intrinsic::TextFromCode, arg, 1),
                    15 => {
                        let t = e.regs(2);
                        e.copy(t, 0);
                        e.copy(t + 1, 1);
                        e.intrinsic(a, Intrinsic::NumberText, t, 2);
                    }
                    10 | 11 => {
                        let t = e.regs(2);
                        let prefix: &[u8] = if aux == 10 { b">> ERROR: " } else { b">> WARNING: " };
                        e.load(t, Const::Text(prefix.to_vec()));
                        e.svc(Service::RestList, t + 1, 0, 0, 0);
                        e.intrinsic(a, Intrinsic::PrintListError, t, 2);
                    }
                    5 => {
                        let t = e.regs(2);
                        e.intrinsic(t, Intrinsic::Abs, arg, 1);
                        e.load(t + 1, Const::Num(0.00001));
                        e.svc(Service::Compare, a, t, t + 1, 2);
                    }
                    6 => {
                        let t = e.regs(3);
                        e.svc(Service::Compare, a, 0, 1, CMP_EQ);
                        e.push(Step::Branch { test: a, when: true, target: next });
                        e.intrinsic(t, Intrinsic::Abs, 0, 1);
                        e.load(t + 1, Const::Num(0.00001));
                        e.svc(Service::Arith, t, t, t + 1, 2);
                        e.intrinsic(t, Intrinsic::Max, t, 2);
                        e.svc(Service::Arith, t + 1, 0, 1, ARITH_SUB);
                        e.intrinsic(t + 1, Intrinsic::Abs, t + 1, 1);
                        e.svc(Service::Compare, a, t + 1, t, 2);
                    }
                    _ => return Err("an unknown utility function".into()),
                }
            }
            ext::VMETH if (super::COLOR_HTML_VALID..=super::COLOR_FROM_STRING).contains(&((aux & 0xff) as u32)) => {
                let method = (aux & 0xff) as u32;
                let f = e.regs(5);
                let (l, c) = (e.reg(), e.reg());
                if method == super::COLOR_HTML_VALID {
                    e.intrinsic(l, Intrinsic::ParseHexColor, 1, 1);
                    e.load(a, Const::Bool(false));
                    e.push(Step::BranchNil { test: l, when: true, empty: false, target: next });
                    e.load(a, Const::Bool(true));
                    return Ok((e.steps, e.max));
                }
                if method == super::COLOR_FROM_STRING {
                    e.copy(a, 2);
                    let q = e.regs(3);
                    e.copy(q, 1);
                    e.get_global(q + 1, "@colors");
                    e.load(q + 2, Const::Bool(true));
                    e.intrinsic(l, Intrinsic::ParseHexColor, q, 3);
                    e.intrinsic(c, Intrinsic::Length, l, 1);
                    let four = e.reg();
                    e.load(four, Const::Int(4));
                    e.svc(Service::Compare, four, c, four, CMP_EQ);
                    e.push(Step::Branch { test: four, when: false, target: next });
                }
                e.get_global(f, "@t.Color");
                if method == super::COLOR_HTML {
                    e.intrinsic(l, Intrinsic::ParseHexColor, 1, 1);
                }
                for k in 0..4usize {
                    let dst = f + 1 + k;
                    if method == super::COLOR_HTML || method == super::COLOR_FROM_STRING {
                        e.load(c, Const::Int(k as i64));
                        e.svc(Service::GetIndex, dst, l, c, 0);
                    } else {
                        e.load(c, Const::Int(24 - 8 * k as i64));
                        e.svc(Service::Arith, dst, 1, c, abi::ARITH_SHR);
                        e.load(c, Const::Int(0xff));
                        e.svc(Service::Arith, dst, dst, c, abi::ARITH_AND);
                    }
                    if method == super::COLOR_HEX {
                        e.svc(Service::Convert, dst, dst, 0, abi::NUM);
                        e.load(c, Const::Num(255.0));
                        e.svc(Service::Arith, dst, dst, c, 3);
                    }
                }
                e.svc(Service::Call, f, 5, 2, 0);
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
                e.load(code, Const::Int(i64::from(m.op as u16) | if integers { 0x1_0000 } else { 0 }));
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
                            e.get_field(parts + n, parts + n, step);
                        }
                    }
                    e.intrinsic(slot, Intrinsic::ListOf, parts, paths.len());
                }
                let result = e.reg();
                e.intrinsic(result, Intrinsic::ShapeOp, code, 1 + kinds.len());
                match m.ret {
                    lumen_common::geometry::Ret::Shape(name) => {
                        let mut at = 0;
                        let built = build_value(&mut e, name, result, &mut at)?;
                        e.copy(a, built);
                    }
                    _ => e.copy(a, result),
                }
            }
            ext::VMETH if aux & 0xff == super::OBJECT_CLASS_NAME as usize => {
                let name = self.plan.object_names.get(aux >> 8).ok_or("a class name that is not registered")?;
                e.load(a, Const::Text(name.as_bytes().to_vec()));
            }
            ext::VMETH if aux & 0xff == super::FREED_TEXT as usize => e.load(a, Const::Text(b"<Freed Object>".to_vec())),
            ext::VMETH if aux & 0xff == super::OBJECT_FREE as usize => {
                let t = e.reg();
                e.intrinsic(t, Intrinsic::MapClear, 0, 1);
                e.get_global(t, "@freed");
                e.svc(Service::SetPrototype, 0, t, 0, 0);
                e.load(a, Const::Nil);
            }
            ext::VMETH if aux & 0xff == super::NATIVE_NEW as usize => e.svc(Service::NewObject, a, 0, 0, abi::OBJECT),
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
                    e.load(f, Const::Text(shape.template.as_bytes().to_vec()));
                    for (k, path) in shape.args.iter().enumerate() {
                        let r = f + 1 + k;
                        e.get_field(r, 0, path[0]);
                        for step in &path[1..] {
                            e.get_field(r, r, step);
                        }
                    }
                    e.intrinsic(a, Intrinsic::TextFormatBraces, f, 1 + shape.args.len());
                    return Ok((e.steps, e.max));
                }
                return Err("a method of a type without a print form".into());
            }
            ext::ITER_START | ext::ITER_ADVANCE => {
                let starting = i.opcode() == ext::ITER_START;
                let (get_ok, advance) = (next + 1, next);
                let arg = e.reg();
                e.get_field(arg, 0, ITER_STATE);
                if starting {
                    e.push(Step::BranchNil { test: arg, when: false, empty: false, target: advance });
                    e.svc(Service::New, arg, arg, 1, abi::LIST);
                    e.set_field(arg, 0, ITER_STATE);
                }
                let f = e.regs(3);
                e.named(Service::Method, f, 0, 0, if starting { "_iter_init" } else { "_iter_next" });
                e.copy(f + 2, arg);
                e.svc(Service::Call, f, 3, 2, 0);
                e.push(Step::Branch { test: f, when: true, target: if starting { get_ok } else { advance } });
                e.load(arg, Const::Nil);
                e.set_field(arg, 0, ITER_STATE);
                e.svc(Service::Fail, 0, 0, 0, abi::STOPPED);
            }
            ext::ITER_GET => {
                let t = e.regs(3);
                e.get_field(t, 0, ITER_STATE);
                e.load(t + 1, Const::Int(0));
                e.svc(Service::GetIndex, t, t, t + 1, 0);
                let f = e.regs(3);
                e.named(Service::Method, f, 0, 0, "_iter_get");
                e.copy(f + 2, t);
                e.svc(Service::Call, f, 3, 2, 0);
                e.copy(a, f);
            }
            ext::ARGC => {
                let nuser = p.data.nuser as usize;
                let t = e.regs(2);
                e.svc(Service::ArgCount, t, 0, 0, 0);
                e.load(t + 1, Const::Int(1));
                e.svc(Service::Arith, t, t, t + 1, ARITH_SUB);
                e.load(t + 1, Const::Int(nuser as i64));
                e.intrinsic(a, Intrinsic::Min, t, 2);
                if p.data.rest {
                    e.svc(Service::RestList, 1 + nuser, 0, 0, 0);
                }
            }
            ext::COERCE => {
                let t = p.data.types.get(aux).ok_or("a coercion to an unknown type")?;
                label_elements(&mut e, &self.plan, a, t);
                match t {
                    TypeSpec::Builtin(vt::INT) | TypeSpec::Enum(_) => e.svc(Service::Convert, a, a, 0, abi::INT),
                    TypeSpec::Builtin(vt::FLOAT) => e.svc(Service::Convert, a, a, 0, abi::NUM),
                    TypeSpec::Builtin(vt::ARRAY) | TypeSpec::Array(_) if b == 1 => {
                        e.push(Step::BranchNil { test: a, when: false, empty: false, target: next });
                        e.svc(Service::New, a, 0, 0, abi::LIST);
                        label_elements(&mut e, &self.plan, a, t);
                    }
                    TypeSpec::Builtin(vt::DICTIONARY) | TypeSpec::Dict(..) if b == 1 => {
                        e.push(Step::BranchNil { test: a, when: false, empty: false, target: next });
                        e.svc(Service::New, a, 0, 0, abi::MAP);
                        label_elements(&mut e, &self.plan, a, t);
                    }
                    TypeSpec::Builtin(id) if b == 1 && (29..=38).contains(id) => {
                        e.push(Step::BranchNil { test: a, when: false, empty: false, target: next });
                        e.svc(Service::New, a, 0, 0, abi::LIST);
                        label_elements(&mut e, &self.plan, a, t);
                    }
                    TypeSpec::Builtin(id) if b == 1 => {
                        if let Some(ty) = value_type_of_id(*id) {
                            e.push(Step::BranchNil { test: a, when: false, empty: false, target: next });
                            e.spec(&zero_vector(ty), a);
                        }
                    }
                    _ => {}
                }
            }
            ext::ISREF => e.intrinsic(a, Intrinsic::IsShared, b, 1),
            ext::NEWARRAY => e.svc(Service::New, a, b, aux, abi::LIST),
            ext::NEWDICT => e.svc(Service::New, a, b, aux, abi::MAP),
            ext::BIN => match op_from(i.aux) {
                BinOp::Mod => {
                    let t = e.regs(2);
                    e.copy(t, b);
                    e.copy(t + 1, c);
                    e.intrinsic(a, Intrinsic::TextFormatPercent, t, 2);
                }
                BinOp::Shl => e.svc(Service::Arith, a, b, c, abi::ARITH_SHL),
                BinOp::Shr => e.svc(Service::Arith, a, b, c, abi::ARITH_SHR),
                BinOp::BitAnd => e.svc(Service::Arith, a, b, c, abi::ARITH_AND),
                BinOp::BitOr => e.svc(Service::Arith, a, b, c, abi::ARITH_OR),
                BinOp::BitXor => e.svc(Service::Arith, a, b, c, abi::ARITH_XOR),
                BinOp::In => e.svc(Service::Contains, a, b, c, 0),
                BinOp::Eq => e.svc(Service::Compare, a, b, c, 0),
                BinOp::Ne => e.svc(Service::Compare, a, b, c, 1),
                BinOp::Lt => e.svc(Service::Compare, a, b, c, 2),
                BinOp::Le => e.svc(Service::Compare, a, b, c, 3),
                BinOp::Gt => e.svc(Service::Compare, a, b, c, 4),
                BinOp::Ge => e.svc(Service::Compare, a, b, c, CMP_GE),
                BinOp::Add => e.svc(Service::Arith, a, b, c, 0),
                BinOp::Sub => e.svc(Service::Arith, a, b, c, ARITH_SUB),
                BinOp::Mul => e.svc(Service::Arith, a, b, c, 2),
                BinOp::Div => e.svc(Service::Arith, a, b, c, 3),
                BinOp::Pow => e.svc(Service::Arith, a, b, c, 6),
            },
            ext::UNOP => {
                if c == 0 {
                    e.copy(a, b);
                } else {
                    e.svc(Service::Invert, a, b, 0, 0);
                }
            }
            ext::IS => {
                let t = p.data.types.get(aux).ok_or("a type test against an unknown type")?;
                self.type_test(&mut e, t, b, a)?;
                if c == 1 {
                    e.svc(Service::Test, a, a, 0, 1);
                }
            }
            ext::AS => {
                let t = p.data.types.get(aux).ok_or("a cast to an unknown type")?;
                match t {
                    TypeSpec::Builtin(vt::INT) | TypeSpec::Enum(_) => convert(&mut e, a, b, Intrinsic::ToInteger, abi::INT),
                    TypeSpec::Builtin(vt::FLOAT) => convert(&mut e, a, b, Intrinsic::ToNumber, abi::NUM),
                    TypeSpec::Builtin(vt::BOOL) => e.intrinsic(a, Intrinsic::ToBool, b, 1),
                    TypeSpec::Builtin(vt::STRING) => e.intrinsic(a, Intrinsic::ToText, b, 1),
                    TypeSpec::Object(_) => {
                        let ok = e.reg();
                        self.type_test(&mut e, t, b, ok)?;
                        e.copy(a, b);
                        e.push(Step::Branch { test: ok, when: true, target: next });
                        e.load(a, Const::Nil);
                    }
                    _ => e.copy(a, b),
                }
            }
            ext::SETF => {
                let name = Self::text_const(p, aux)?;
                e.svc(Service::CopyValue, a, a, 0, 0);
                let old = e.regs(3);
                e.copy(old, a);
                e.load(old + 1, Const::Text(name.as_bytes().to_vec()));
                e.load(old + 2, Const::Nil);
                e.intrinsic(old, Intrinsic::MapGetOr, old, 3);
                let pair = e.regs(2);
                e.copy(pair, b);
                e.copy(pair + 1, old);
                e.intrinsic(pair, Intrinsic::SameNumberKind, pair, 2);
                e.set_field(pair, a, &name);
            }
            ext::SETI => {
                e.svc(Service::CopyValue, a, a, 0, 0);
                e.svc(Service::SetIndex, c, a, b, 0);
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
                        e.svc(Service::Convert, t, a, 0, tag);
                        e.set_field(t, b, &key);
                    }
                    None => e.set_field(a, b, &key),
                }
            }
            ext::GETRAW_STATIC => {
                let key = raw_static_key(&self.plan, self.class_of(p)?, &Self::text_const(p, aux)?);
                e.get_field(a, b, &key);
            }
            ext::SETRAW_STATIC => {
                let key = raw_static_key(&self.plan, self.class_of(p)?, &Self::text_const(p, aux)?);
                e.set_field(a, b, &key);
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
                e.load(t + 1, Const::Text(name.as_bytes().to_vec()));
                e.load(t + 2, Const::Nil);
                e.intrinsic(a, Intrinsic::MapGetOr, t, 3);
            }
            ext::AWAIT => e.push(Step::Await { dst: a, src: b }),
            ext::RANGE => {
                let t = e.regs(4);
                match c {
                    1 => {
                        e.load(t, Const::Int(0));
                        e.svc(Service::Convert, t + 1, b, 0, abi::INT);
                    }
                    _ => {
                        e.svc(Service::Convert, t, b, 0, abi::INT);
                        e.svc(Service::Convert, t + 1, b + 1, 0, abi::INT);
                    }
                }
                if c >= 3 {
                    e.svc(Service::Convert, t + 2, b + 2, 0, abi::INT);
                } else {
                    e.load(t + 2, Const::Int(1));
                }
                e.intrinsic(t + 3, Intrinsic::Sign, t + 2, 1);
                e.svc(Service::Convert, t + 3, t + 3, 0, abi::INT);
                e.svc(Service::Arith, a, t + 1, t + 3, ARITH_SUB);
                e.copy(a + 1, t + 2);
                e.copy(a + 2, t);
            }
            ext::MATCH => e.svc(Service::Compare, a, b, c, abi::CMP_STRICT),
            ext::MATCH_ARR | ext::MATCH_DICT => {
                let kind = if i.opcode() == ext::MATCH_ARR { abi::ON_LIST } else { abi::ON_MAP };
                code_test(&mut e, b, a, kind_code(kind));
                e.push(Step::Branch { test: a, when: false, target: next });
                let t = e.regs(2);
                e.svc(Service::Len, t, b, 0, 0);
                e.load(t + 1, Const::Int(aux as i64));
                e.svc(Service::Compare, a, t, t + 1, if c == 1 { CMP_GE } else { CMP_EQ });
            }
            ext::ASSERT => {
                let t = e.regs(2);
                e.copy(t, a);
                e.copy(t + 1, b);
                e.intrinsic(t, Intrinsic::Assert, t, 2);
            }
            ext::LAMBDA => {
                let t = e.regs(2);
                e.copy(t, a);
                e.copy(t + 1, 0);
                e.intrinsic(a, Intrinsic::Bind, t, 2);
            }
            ext::MKCALLABLE => e.copy(a, b),
            ext::CONV if c == 0 => convert(&mut e, a, b, Intrinsic::ToNumber, abi::NUM),
            ext::CONV => convert(&mut e, a, b, Intrinsic::ToInteger, abi::INT),
            ext::GETNODE => return Err("GDScript node paths ($ and %)".into()),
            op => return Err(format!("GDScript extension opcode {op}")),
        }
        Ok((e.steps, e.max))
    }

    pub(super) fn lower_core(&self, p: &Proto<Runtime>, pc: usize, i: &Insn) -> Result<Option<Vec<Step>>, String> {
        let a = i.a();
        let constant = |k: usize| -> Result<Option<Vec<Step>>, String> {
            let g = match p.consts.get(k) {
                Some(Value::Class(g) | Value::Array(g) | Value::Dict(g) | Value::Host(g)) => g,
                Some(v @ Value::Callable(_)) if super::plan::utility_callable(v).is_some() => {
                    let mut e = Emit::new(usize::from(p.max_stack));
                    e.get_global(a, &format!("@u.{}", super::plan::utility_callable(v).unwrap_or_default()));
                    return Ok(Some(e.steps));
                }
                Some(Value::StrName(s)) => {
                    let mut e = Emit::new(usize::from(p.max_stack));
                    e.load(a, Const::Text(s.as_str().as_bytes().to_vec()));
                    e.intrinsic(a, Intrinsic::ToSymbol, a, 1);
                    return Ok(Some(e.steps));
                }
                _ => return Ok(None),
            };
            let h = self.plan.ref_of(g).ok_or("a constant that was not collected")?.clone();
            let mut e = Emit::new(usize::from(p.max_stack));
            e.load_handle(a, &h);
            Ok(Some(e.steps))
        };
        Ok(match i.op() {
            Some(Op::LoadK) => constant(i.du())?,
            Some(Op::LoadKX) => constant(i.aux as usize)?,
            Some(Op::GetUpval) if i.b() == 0 => {
                let class = self.class_of(p)?;
                let mut e = Emit::new(usize::from(p.max_stack));
                e.get_global(a, &format!("@c{class}"));
                Some(e.steps)
            }
            Some(Op::LoadNil) if p.data.catch == Some((pc, a as u8)) => {
                let mut e = Emit::new(usize::from(p.max_stack));
                // Ordinary control also ends here, with nothing caught.
                e.push(Step::BranchNil { test: a, when: true, empty: false, target: pc + 1 });
                let t = e.reg();
                e.intrinsic(t, Intrinsic::RecordFailure, a, 1);
                e.intrinsic(a, Intrinsic::PrintError, a, 1);
                e.load(a, Const::Nil);
                Some(e.steps)
            }
            Some(Op::ForGenPrep) => {
                let target = i.target(pc).ok_or("a malformed loop")?;
                Some(vec![Step::service(Service::Iterate, a + 1, a, 0, 3), Step::Jump { target }])
            }
            Some(Op::ForGenCall) => Some(vec![Step::service(Service::Next, a + 4, a + 1, a + 3, 0)]),
            Some(Op::ForGenLoop) => {
                let target = i.target(pc).ok_or("a malformed loop")?;
                Some(vec![Step::Branch { test: a + 3, when: true, target }])
            }
            _ => None,
        })
    }

    /// Scratch registers an instruction needs beyond the prototype's own.
    pub(super) fn scratch(&self, p: &Proto<Runtime>) -> usize {
        let mut most = usize::from(p.data.catch.is_some());
        for (pc, i) in p.insns() {
            if i.is_ext() {
                if let Ok((_, n)) = self.lower_ext(p, pc, &i) {
                    most = most.max(n);
                }
            }
        }
        most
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
fn build_value(e: &mut Emit, name: &str, list: usize, at: &mut i64) -> Result<usize, String> {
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
                e.load(index, Const::Int(*at));
                e.svc(Service::GetIndex, f + 1 + k, list, index, 0);
                *at += 1;
            }
            Some(inner) => {
                let built = build_value(e, inner, list, at)?;
                e.copy(f + 1 + k, built);
            }
        }
    }
    e.svc(Service::Call, f, parts.len() + 1, 2, 0);
    Ok(f)
}
