//! The steps of Python's extension opcodes (`shared::ext`) and of the core opcodes whose Python
//! meaning differs from the shared lowering.
use std::rc::Rc;

use super::PyAdapter;
use crate::bytecode::{CO_CLASS_BODY, MF_ANNOTATIONS, MF_CLOSURE, MF_DEFAULTS, MF_KWDEFAULTS};
use crate::object::{Kind, Value};
use crate::shared::ext::*;
use crate::shared::translate::binop_of;
use lumen_vm::aot_abi::dynamic::{self as abi, Intrinsic, Service};
use lumen_vm::bytecode::jit::llvm::dynamic::{Const, Imm, Step};
use lumen_vm::bytecode::{ArithOp, CmpOp, Insn, Op, Proto};

use crate::vm::Interp;

fn copy(dst: usize, src: usize) -> Step {
    Step::service(Service::Copy, dst, src, 0, 0)
}

fn load(dst: usize, value: Const) -> Step {
    Step::Load { dst, value }
}

fn text(s: &str) -> Const {
    Const::Text(s.as_bytes().to_vec())
}

fn intrinsic(dst: usize, id: Intrinsic, first: usize, count: usize) -> Step {
    Step::Intrinsic { dst, id, first, count }
}

fn global_get(dst: usize, name: &str) -> Step {
    Step::named(Service::GetGlobal, dst, 0, 0, text(name))
}

fn global_set(src: usize, name: &str) -> Step {
    Step::named(Service::SetGlobal, src, 0, 0, text(name))
}

/// Call the function in `first` with `args` arguments after it; the result replaces it.
fn call(first: usize, args: usize) -> Step {
    Step::service(Service::Call, first, args + 1, 2, 0)
}

fn unbound_message(code: &crate::bytecode::Code, register: usize) -> String {
    match code.varnames.get(register) {
        Some(name) => format!("cannot access local variable '{name}' where it is not associated with a value"),
        None => "cannot access a local variable where it is not associated with a value".to_string(),
    }
}

fn throw(src: usize) -> Step {
    Step::service(Service::Throw, src, 0, 0, 0)
}

fn fail(code: u32) -> Step {
    Step::service(Service::Fail, 0, 0, 0, code)
}

fn arith(dst: usize, x: usize, y: usize, op: u32) -> Step {
    Step::service(Service::Arith, dst, x, y, op)
}

/// `dst = obj.name` with Python's attribute rules. Uses `t` and `t + 1`.
fn get_attribute(dst: usize, obj: usize, name: &str, t: usize) -> Vec<Step> {
    vec![copy(t, obj), load(t + 1, text(name)), intrinsic(dst, Intrinsic::GetAttribute, t, 2)]
}

/// Registers a constant tuple needs, nested tuples included.
pub(super) fn tuple_slots(v: &Value) -> usize {
    if let Some(items) = v.tuple_items() {
        return items.iter().map(|x| 1 + tuple_slots(x)).sum();
    }
    match v {
        Value::Obj(o) => match &o.kind {
            Kind::Int(_) => 1,
            Kind::Complex(..) => 3,
            Kind::Slice(a, b, c) => 4 + tuple_slots(a) + tuple_slots(b) + tuple_slots(c),
            _ => 0,
        },
        _ => 0,
    }
}

fn string_of(p: &Proto<Interp>, k: usize) -> Result<String, String> {
    p.consts.get(k).and_then(|v| v.as_str()).map(str::to_owned).ok_or_else(|| format!("constant {k} is not a name"))
}

fn code_of(p: &Proto<Interp>, k: usize) -> Result<Rc<crate::bytecode::Code>, String> {
    match p.consts.get(k) {
        Some(Value::Obj(o)) => match &o.kind {
            Kind::Code(c) => Ok(c.clone()),
            _ => Err("a function creation without a code object".into()),
        },
        _ => Err("a function creation without a code object".into()),
    }
}

impl PyAdapter {
    /// A tuple constant built from its items, nested tuples included. The registers from `*free`
    /// hold the items; `dst` receives the tuple.
    pub(super) fn tuple(&self, items: &[Value], dst: usize, free: &mut usize, out: &mut Vec<Step>) -> Result<(), String> {
        let base = *free;
        *free += items.len();
        for (k, v) in items.iter().enumerate() {
            self.value(v, base + k, free, out)?;
        }
        out.push(Step::service(Service::New, dst, base, items.len(), abi::TUPLE));
        Ok(())
    }

    /// A constant of any shape in `dst`: plain constants load directly, the rest is built by
    /// calling the prelude. Registers from `*free` are scratch space.
    pub(super) fn value(&self, v: &Value, dst: usize, free: &mut usize, out: &mut Vec<Step>) -> Result<(), String> {
        if let Some(items) = v.tuple_items() {
            return self.tuple(items, dst, free, out);
        }
        if let Some(c) = super::constant(v) {
            out.push(load(dst, c));
            return Ok(());
        }
        match v {
            Value::Ellipsis => out.push(global_get(dst, "Ellipsis")),
            Value::NotImplemented => out.push(global_get(dst, "NotImplemented")),
            Value::Obj(o) => match &o.kind {
                Kind::Complex(re, im) => {
                    let f = *free;
                    *free += 3;
                    out.extend([global_get(f, "complex"), load(f + 1, Const::Num(*re)), load(f + 2, Const::Num(*im)), call(f, 2), copy(dst, f)]);
                }
                Kind::Slice(a, b, c) => {
                    let f = *free;
                    *free += 4;
                    out.push(global_get(f, "slice"));
                    for (k, part) in [a, b, c].into_iter().enumerate() {
                        self.value(part, f + 1 + k, free, out)?;
                    }
                    out.extend([call(f, 3), copy(dst, f)]);
                }
                Kind::FrozenSet(_) => return Err("a frozenset constant of these items is not supported".into()),
                Kind::Code(_) => return Err("a code object is only supported where a function is created".into()),
                _ => return Err("a constant of this type is not supported".into()),
            },
            _ => return Err("a constant of this type is not supported".into()),
        }
        Ok(())
    }

    /// Core opcodes with Python semantics of their own.
    pub(super) fn core_steps(&self, p: &Proto<Interp>, pc: usize, i: &Insn) -> Result<Option<Vec<Step>>, String> {
        let t = usize::from(p.max_stack);
        Ok(match i.op() {
            Some(Op::GetField) => {
                let name = string_of(p, i.k())?;
                let next = pc + i.len as usize;
                Some(vec![
                    copy(t, i.b()),
                    load(t + 1, text(&name)),
                    load(t + 2, Const::Hole),
                    intrinsic(i.a(), Intrinsic::GetAttribute, t, 3),
                    load(t + 3, Const::Hole),
                    Step::service(Service::Compare, t + 3, i.a(), t + 3, abi::CMP_IDENTITY),
                    Step::Branch { test: t + 3, when: false, target: next },
                    global_get(t + 3, "__fallback"),
                    copy(t + 4, t),
                    load(t + 5, text(&name)),
                    call(t + 3, 2),
                    copy(i.a(), t + 3),
                ])
            }
            Some(Op::SetField) => {
                let name = string_of(p, i.k())?;
                Some(vec![
                    copy(t, i.b()),
                    load(t + 1, text(&name)),
                    copy(t + 2, i.a()),
                    intrinsic(t + 3, Intrinsic::SetAttribute, t, 3),
                ])
            }
            Some(Op::GetGlobal) => {
                let name = string_of(p, i.k())?;
                if name == "NotImplemented" {
                    return Ok(Some(vec![load(i.a(), Const::Hole)]));
                }
                match p.data.code.upgrade().and_then(|c| self.module_name(&c)) {
                    Some(m) => Some(module_get(&m, i.a(), &name, t, pc + i.len as usize)),
                    None => None,
                }
            }
            Some(Op::SetGlobal) => match p.data.code.upgrade().and_then(|c| self.module_name(&c)) {
                Some(m) => Some(module_set(&m, i.a(), &string_of(p, i.k())?, t)),
                None => None,
            },
            Some(Op::Method) => return Err("a method call is not translated for this tier".into()),
            Some(op @ (Op::LoadK | Op::LoadKX)) => {
                let k = if op == Op::LoadK { i.du() } else { i.aux as usize };
                let Some(v) = p.consts.get(k) else { return Err("constant out of range".into()) };
                if super::constant(v).is_some() {
                    return Ok(None);
                }
                let mut out = Vec::new();
                let mut free = t;
                self.value(v, i.a(), &mut free, &mut out)?;
                Some(out)
            }
            _ => None,
        })
    }

    pub(super) fn extension_steps(&self, p: &Proto<Interp>, pc: usize, i: &Insn) -> Result<Vec<Step>, String> {
        let (a, b, c) = (i.a(), i.b(), i.c());
        let t = usize::from(p.max_stack);
        let next = pc + i.len as usize;
        let code = p.data.code.upgrade().ok_or("code object released")?;
        let in_class = code.has(CO_CLASS_BODY);
        let op = i.opcode();
        let modname = self.module_name(&code);
        let unsupported = |what: &str| -> Result<Vec<Step>, String> { Err(format!("{what} is not supported")) };
        Ok(match op {
            CHECK_BOUND => vec![
                load(t, Const::Hole),
                Step::service(Service::Compare, t + 1, a, t, abi::CMP_IDENTITY),
                Step::Branch { test: t + 1, when: false, target: next },
                global_get(t, "UnboundLocalError"),
                load(t + 1, text(&unbound_message(&code, a))),
                call(t, 1),
                throw(t),
            ],
            INIT_UNBOUND => (0..b).map(|k| load(a + k, Const::Hole)).collect(),
            DEL_FAST => vec![load(a, Const::Hole)],
            DISCARD => vec![Step::service(Service::Clear, a, 0, 0, 0)],
            LOAD_DEREF => vec![Step::service(Service::GetCell, a, b, 0, 0)],
            DEL_DEREF => vec![load(t, Const::Hole), Step::service(Service::SetCell, a, t, 0, 0)],
            ENTER => {
                let mut v = vec![load(t, Const::Hole)];
                v.extend((0..b).map(|k| Step::service(Service::NewCell, a + k, t, 0, 0)));
                v.extend((0..c).map(|k| Step::service(Service::GetUpvalue, a + b + k, k, 0, 0)));
                v
            }
            DEL_ATTR => {
                let name = string_of(p, i.aux as usize)?;
                vec![global_get(t, "__delattr"), copy(t + 1, a), load(t + 2, text(&name)), call(t, 2)]
            }
            DEL_SUBSCR => vec![
                Step::service(Service::Delete, a, b, t, 0),
                Step::Branch { test: t, when: true, target: next },
                fail(abi::MISSING_KEY),
            ],
            DEL_GLOBAL | DEL_NAME => {
                let name = string_of(p, i.aux as usize)?;
                let table = if op == DEL_NAME && in_class {
                    copy(t, 0)
                } else if let Some(m) = &modname {
                    global_get(t, &super::table_global(m))
                } else {
                    intrinsic(t, Intrinsic::Globals, t, 0)
                };
                let mut v = vec![table, load(t + 1, text(&name)), intrinsic(t + 2, Intrinsic::RawRemove, t, 2)];
                if modname.is_none() && !(op == DEL_NAME && in_class) {
                    v.extend([global_get(t + 3, "__restore_builtin"), copy(t + 4, t + 1), call(t + 3, 1)]);
                }
                v.extend([Step::Branch { test: t + 2, when: true, target: next }, fail(abi::MISSING_NAME)]);
                v
            }
            SETUP_ANNOTATIONS if !in_class => vec![Step::service(Service::New, t, 0, 0, abi::MAP), global_set(t, "__annotations__")],
            SETUP_ANNOTATIONS => vec![
                Step::service(Service::New, t + 3, 0, 0, abi::MAP),
                load(t + 2, text("__annotations__")),
                Step::service(Service::SetIndex, t + 3, 0, t + 2, 0),
            ],
            UNARY_POS => vec![Step::service(Service::Neg, a, b, 0, 0), Step::service(Service::Neg, a, a, 0, 0)],
            UNARY_INVERT => vec![Step::service(Service::Invert, a, b, 0, 0)],
            IS => vec![Step::service(Service::Compare, a, b, c, abi::CMP_IDENTITY)],
            IS_NOT => vec![
                Step::service(Service::Compare, a, b, c, abi::CMP_IDENTITY),
                Step::service(Service::Test, a, a, 0, 1),
            ],
            IN => vec![Step::service(Service::Contains, a, b, c, 0)],
            NOT_IN => vec![Step::service(Service::Contains, a, b, c, 0), Step::service(Service::Test, a, a, 0, 1)],
            GET_ITER | GET_YIELD_FROM_ITER => vec![Step::service(Service::Iterate, a, b, 0, 3)],
            FOR_ITER => vec![
                Step::service(Service::Next, a, b, t, 0),
                Step::Branch { test: t, when: false, target: i.aux as usize },
            ],
            BUILD_TUPLE => vec![Step::service(Service::New, a, a, b, abi::TUPLE)],
            BUILD_LIST => vec![Step::service(Service::New, a, a, b, abi::LIST)],
            BUILD_SET | BUILD_SET_CONST => vec![Step::service(Service::New, a, a, b, abi::SET)],
            BUILD_MAP => vec![Step::service(Service::New, a, a, b, abi::MAP)],
            BUILD_STRING => match b {
                0 => vec![load(a, text(""))],
                1 => vec![],
                n => vec![Step::service(Service::Concat, a, a, a + n - 1, 0)],
            },
            BUILD_SLICE => {
                let mut v = vec![global_get(t, "slice"), copy(t + 1, a), copy(t + 2, a + 1)];
                if b > 2 {
                    v.push(copy(t + 3, a + 2));
                }
                v.extend([call(t, b), copy(a, t)]);
                v
            }
            LIST_APPEND | SET_ADD => vec![Step::service(Service::Append, a, b, 1, 0)],
            LIST_EXTEND | SET_UPDATE | DICT_UPDATE | KW_MERGE => vec![Step::service(Service::Extend, a, b, 0, 0)],
            MAP_ADD => vec![Step::service(Service::SetIndex, c, a, b, 0)],
            LIST_TO_TUPLE => vec![intrinsic(a, Intrinsic::ToTuple, b, 1)],
            UNPACK => {
                let mut v = vec![Step::service(Service::Unpack, t, b, c, 1)];
                v.extend((0..c).map(|k| copy(a + c - 1 - k, t + k)));
                v
            }
            UNPACK_EX => {
                let (before, after) = ((i.aux & 0xffff) as usize, (i.aux >> 16) as usize);
                let n = before + after + 1;
                let mut v = vec![Step::service(Service::Unpack, t, b, n, 2 + before as u32)];
                v.extend((0..n).map(|k| copy(a + n - 1 - k, t + k)));
                v
            }
            FORMAT if b == 3 => {
                let mut v = helper("ascii", &[a], a, t);
                v.extend([Step::service(Service::Format, t, a, if c != 0 { a + 1 } else { 0 }, 0), copy(a, t)]);
                v
            }
            FORMAT if b == 1 && c != 0 => {
                let mut v = helper("str", &[a], a, t);
                v.extend([Step::service(Service::Format, t, a, a + 1, 0), copy(a, t)]);
                v
            }
            FORMAT if self.formats && c != 0 && b == 0 => helper("_format_spec", &[a, a + 1], a, t),
            FORMAT => vec![
                Step::service(Service::Format, t, a, if c != 0 { a + 1 } else { 0 }, u32::from(b >= 2)),
                copy(a, t),
            ],
            CALL_EX => {
                let kw = if b & 1 != 0 { a + 3 } else { 0 };
                vec![
                    intrinsic(t, Intrinsic::ListFrom, a + 1, 1),
                    Step::service(Service::CallList, a, a, t, kw as u32),
                ]
            }
            RAISE => match b {
                0 => vec![global_get(t, "__handled"), throw(t), Step::Jump { target: pc }],
                1 => vec![global_get(t, "__exc"), copy(t + 1, a), call(t, 1), throw(t), Step::Jump { target: pc }],
                _ => vec![global_get(t, "__raise_from"), copy(t + 1, a), copy(t + 2, a + 1), call(t, 2), throw(t), Step::Jump { target: pc }],
            },
            PUSH_EXC_INFO => vec![
                copy(t, a),
                global_get(a, "__handled"),
                copy(b, t),
                global_set(t, "__handled"),
                global_get(t + 1, "__chain"),
                copy(t + 2, b),
                copy(t + 3, a),
                call(t + 1, 2),
            ],
            SET_HANDLED => vec![global_set(a, "__handled"), Step::service(Service::Clear, a, b.max(1) - 1, 0, 0)],
            CHECK_EXC => vec![Step::service(Service::InstanceOf, a, b, c, 0)],
            RERAISE => vec![throw(a), Step::Jump { target: pc }],
            CLEANUP_RERAISE => vec![global_set(a, "__handled"), throw(a + 2), Step::Jump { target: pc }],
            END_FINALLY => vec![global_set(a, "__handled"), throw(a + 1), Step::Jump { target: pc }],
            SETUP_WITH => {
                let mut v = vec![copy(t, a)];
                v.extend(get_attribute(t + 2, t, "__exit__", t + 4));
                v.extend(get_attribute(t + 3, t, "__enter__", t + 4));
                v.extend([call(t + 3, 0), copy(b, t + 3), copy(a, t + 2)]);
                v
            }
            WITH_CALL_EXIT => vec![
                copy(t, b),
                load(t + 1, Const::Nil),
                load(t + 2, Const::Nil),
                load(t + 3, Const::Nil),
                call(t, 3),
                copy(a, t),
            ],
            WITH_EXCEPT_START => vec![global_get(t, "__with_exit"), copy(t + 1, b), copy(t + 2, c), call(t, 2), copy(a, t)],
            WITH_EXCEPT_END => vec![Step::Branch { test: a, when: true, target: i.aux as usize }, throw(b)],
            IMPORT_MODULE => {
                let name = string_of(p, i.aux as usize)?;
                let from: Vec<String> = match i.aux2.checked_sub(1).and_then(|k| p.consts.get(k as usize)).and_then(Value::tuple_items) {
                    Some(items) => items.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect(),
                    None => Vec::new(),
                };
                let package = modname.as_ref().and_then(|m| self.packages.get(m)).map(String::as_str);
                match self.import_plan(package, &name, b as u32, &from) {
                    Ok((loads, result)) => {
                        let mut v = Vec::new();
                        for m in loads {
                            v.extend([global_get(t, &super::load_global(&m)), call(t, 0)]);
                        }
                        v.push(global_get(a, &result));
                        v
                    }
                    Err(why) => vec![
                        global_get(t, "ModuleNotFoundError"),
                        load(t + 1, text(&why)),
                        call(t, 1),
                        throw(t),
                    ],
                }
            }
            IMPORT_FROM => vec![global_get(t, "__import_from"), copy(t + 1, b), load(t + 2, text(&string_of(p, i.aux as usize)?)), call(t, 2), copy(a, t)],
            LOAD_BUILD_CLASS => vec![global_get(a, "__build_class__")],
            LOAD_ASSERTION_ERROR => vec![global_get(a, "AssertionError")],
            LOAD_NAME if !in_class => {
                let name = string_of(p, i.aux as usize)?;
                match &modname {
                    Some(m) => module_get(m, a, &name, t, next),
                    None => vec![global_get(a, &name)],
                }
            }
            LOAD_NAME => {
                let name = string_of(p, i.aux as usize)?;
                let mut v = vec![
                    copy(t, 0),
                    load(t + 1, text(&name)),
                    intrinsic(t + 2, Intrinsic::HasOwn, t, 2),
                    intrinsic(a, Intrinsic::RawGet, t, 2),
                    Step::Branch { test: t + 2, when: true, target: next },
                ];
                match &modname {
                    Some(m) => {
                        v.extend([
                            global_get(t + 3, "__modlookup"),
                            global_get(t + 4, &super::table_global(m)),
                            load(t + 5, text(&name)),
                            call(t + 3, 2),
                            copy(a, t + 3),
                        ]);
                        v
                    }
                    None => {
                        v.push(global_get(a, &name));
                        v
                    }
                }
            }
            STORE_NAME if !in_class => {
                let name = string_of(p, i.aux as usize)?;
                match &modname {
                    Some(m) => module_set(m, a, &name, t),
                    None => vec![global_set(a, &name)],
                }
            }
            STORE_NAME => {
                let name = string_of(p, i.aux as usize)?;
                vec![load(t, text(&name)), Step::service(Service::SetIndex, a, 0, t, 0)]
            }
            YIELD => vec![Step::Yield { dst: a, src: b }],
            YIELD_FROM => vec![Step::Delegate { dst: a, src: a }, Step::Jump { target: i.aux as usize }],
            AWAIT => vec![Step::Await { dst: a, src: a }, Step::Jump { target: i.aux as usize }],
            GET_AWAITABLE => vec![copy(a, b)],
            SLICE_GET => vec![Step::service(Service::Slice, a, b, c, 0)],
            SLICE_SET if b == 255 => helper("__del_slice", &[a, c, c + 1, c + 2], t + 6, t),
            SLICE_SET => vec![Step::service(Service::SetSlice, a, b, c, 0)],
            MAKE_FUNCTION_K => {
                let child = code_of(p, i.aux as usize)?;
                let key = self.key_of(&child)?;
                let flags = b as u32;
                let nfree = child.freevars.len();
                let mut at = a;
                let defaults = if flags & MF_DEFAULTS != 0 {
                    at += 1;
                    Some(at - 1)
                } else {
                    None
                };
                let kwdefaults = if flags & MF_KWDEFAULTS != 0 {
                    at += 1;
                    Some(at - 1)
                } else {
                    None
                };
                let annotate = if flags & MF_ANNOTATIONS != 0 {
                    at += 1;
                    Some(at - 1)
                } else {
                    None
                };
                let closure = (flags & MF_CLOSURE != 0).then_some(at);
                if (nfree != 0) != closure.is_some() {
                    return Err("a closure tuple does not match the free variables".into());
                }
                let mut v = vec![Step::Service {
                    service: Service::Closure,
                    a: t as u32,
                    b: 0,
                    c: 0,
                    imm: Imm::Function(key),
                }];
                for k in 0..nfree {
                    if let Some(tuple) = closure {
                        v.push(load(t + 1, Const::Int(k as i64)));
                        v.push(Step::service(Service::GetIndex, t + 2, tuple, t + 1, 0));
                        v.push(Step::service(Service::Capture, t, k, t + 2, 0));
                    }
                }
                if let Some(r) = defaults {
                    v.push(Step::service(Service::Capture, t, nfree, r, 0));
                }
                if let Some(r) = kwdefaults {
                    v.push(Step::service(Service::Capture, t, nfree + usize::from(defaults.is_some()), r, 0));
                }
                if self.qualnames {
                    v.extend([
                        load(t + 1, text("__qualname__")),
                        load(t + 2, text(&child.qualname)),
                        intrinsic(t + 3, Intrinsic::SetAttribute, t, 3),
                    ]);
                }
                if let Some(r) = annotate {
                    v.extend([
                        load(t + 1, text("__annotate__")),
                        copy(t + 2, r),
                        intrinsic(t + 3, Intrinsic::SetAttribute, t, 3),
                    ]);
                }
                if let Some(doc) = self.docs.then(|| child.doc.as_ref().and_then(|d| d.as_str().map(str::to_owned))).flatten() {
                    v.extend([
                        load(t + 1, text("__doc__")),
                        load(t + 2, text(&doc)),
                        intrinsic(t + 3, Intrinsic::SetAttribute, t, 3),
                    ]);
                }
                v.push(copy(a, t));
                v
            }
            CALL_KW_K => {
                let names = match p.consts.get(i.aux as usize).and_then(Value::tuple_items) {
                    Some(items) => items.iter().map(|n| n.as_str().map(str::to_owned)).collect::<Option<Vec<_>>>(),
                    None => None,
                }
                .ok_or("keyword names are not a tuple of names")?;
                let npos = b.checked_sub(names.len()).ok_or("more keyword names than arguments")?;
                let map = t + 1 + 2 * names.len();
                let mut v = vec![Step::service(Service::New, t, a + 1, npos, abi::LIST)];
                for (j, name) in names.iter().enumerate() {
                    v.push(load(t + 1 + 2 * j, text(name)));
                    v.push(copy(t + 2 + 2 * j, a + 1 + npos + j));
                }
                v.push(Step::service(Service::New, map, t + 1, names.len(), abi::MAP));
                v.push(Step::service(Service::CallList, a, a, t, (map + 1) as u32));
                v
            }
            GET_SUPER => {
                let name = string_of(p, i.aux as usize)?;
                vec![
                    Step::service(Service::GetCell, t, b, 0, 0),
                    Step::named(Service::GetSuper, a, 0, t, text(&name)),
                ]
            }
            SUPER_NEW => vec![
                global_get(t, "super"),
                Step::service(Service::GetCell, t + 1, b, 0, 0),
                copy(t + 2, 0),
                call(t, 2),
                copy(a, t),
            ],
            CHECK_ARGS => vec![
                Step::service(Service::ArgCount, t + 1, 0, 0, 0),
                Step::service(Service::GetUpvalue, t + 2, c, 0, 0),
                Step::service(Service::Len, t + 3, t + 2, 0, 0),
                load(t + 4, Const::Int(a as i64)),
                arith(t + 5, t + 4, t + 3, ArithOp::Sub as u32),
                Step::service(Service::Compare, t + 6, t + 1, t + 5, CmpOp::Ge as u32),
                Step::Branch { test: t + 6, when: true, target: next },
                global_get(t + 7, "_arity_error"),
                load(t + 8, text(&code.qualname.to_string())),
                load(t + 9, text(&code.varnames.iter().take(a as usize).map(|n| n.to_string()).collect::<Vec<_>>().join(","))),
                copy(t + 10, t + 1),
                copy(t + 11, t + 5),
                call(t + 7, 4),
                throw(t + 7),
                Step::Jump { target: pc },
            ],
            BIND_DEFAULT => {
                let argc = i.aux as i64;
                vec![
                    Step::service(Service::ArgCount, t + 1, 0, 0, 0),
                    load(t + 2, Const::Int(b as i64)),
                    Step::service(Service::Compare, t + 3, t + 1, t + 2, CmpOp::Le as u32),
                    load(t + 4, Const::Hole),
                    Step::service(Service::Compare, t + 5, a, t + 4, abi::CMP_IDENTITY),
                    arith(t + 6, t + 3, t + 5, abi::ARITH_OR),
                    Step::Branch { test: t + 6, when: false, target: next },
                    Step::service(Service::GetUpvalue, t + 7, c, 0, 0),
                    Step::service(Service::Len, t + 8, t + 7, 0, 0),
                    load(t + 9, Const::Int(argc)),
                    arith(t + 10, t + 9, t + 8, ArithOp::Sub as u32),
                    arith(t + 11, t + 2, t + 10, ArithOp::Sub as u32),
                    Step::service(Service::GetIndex, a, t + 7, t + 11, 0),
                ]
            }
            BIND_REST => vec![Step::service(Service::RestList, a, 0, 0, 1)],
            BIND_NAMES => vec![
                copy(t, a),
                Step::BranchNil { test: t, when: false, empty: false, target: next },
                Step::service(Service::New, t, 0, 0, abi::MAP),
            ],
            KW_TAKE => {
                let name = string_of(p, i.aux as usize)?;
                vec![
                    load(t + 1, text(&name)),
                    Step::service(Service::Contains, t + 2, t + 1, t, 0),
                    Step::Branch { test: t + 2, when: false, target: next },
                    Step::service(Service::GetIndex, a, t, t + 1, 0),
                    Step::service(Service::Delete, t, t + 1, t + 3, 0),
                    Step::Jump { target: next + 2 },
                ]
            }
            KW_DEFAULT if c == 255 => vec![fail(abi::TYPE)],
            KW_DEFAULT => {
                let name = string_of(p, i.aux as usize)?;
                vec![
                    Step::service(Service::GetUpvalue, t + 1, c, 0, 0),
                    load(t + 2, text(&name)),
                    Step::service(Service::Contains, t + 3, t + 2, t + 1, 0),
                    intrinsic(a, Intrinsic::MapGetOr, t + 1, 2),
                    Step::Branch { test: t + 3, when: true, target: next },
                    fail(abi::TYPE),
                ]
            }
            KW_REST if a == 255 => vec![
                Step::service(Service::Len, t + 1, t, 0, 0),
                Step::Branch { test: t + 1, when: false, target: next },
                fail(abi::TYPE),
            ],
            KW_REST => vec![copy(a, t)],
            MAKE_FUNCTION | CALL_KW => return unsupported("a function creation or keyword call outside the dynamic translation"),
            EXC_STAR_WRAP => helper("_star_wrap", &[b], a, t),
            EXC_STAR_END => helper("_star_end", &[b], a, t),
            EXC_STAR_SPLIT => {
                let mut v = helper("_star_match", &[a, a + 1], t + 6, t);
                v.extend(helper("_star_rest", &[a, a + 1], t + 7, t));
                v.extend([copy(a + 1, t + 6), copy(a, t + 7)]);
                v
            }
            INTRINSIC1 => match c {
                0 => helper("_typevar", &[b], a, t),
                1 => helper("_paramspec", &[b], a, t),
                2 => helper("_typevartuple", &[b], a, t),
                3 => helper("_subscript_generic", &[b], a, t),
                4 => helper("_typealias", &[b], a, t),
                5 => helper("_display", &[b], a, t),
                6 => helper("_interpolation", &[b], a, t),
                _ => return unsupported("an intrinsic"),
            },
            INTRINSIC2 => match i.aux {
                0 => helper("_typevar_bound", &[b, c], a, t),
                1 => helper("_typevar_constraints", &[b, c], a, t),
                2 => helper("_set_type_params", &[b, c], a, t),
                3 => helper("_template", &[b, c], a, t),
                _ => return unsupported("an intrinsic"),
            },
            MATCH_SEQUENCE => helper("__match_seq", &[b], a, t),
            MATCH_MAPPING => helper("__match_map", &[b], a, t),
            MATCH_LEN => vec![
                Step::service(Service::Len, t, b, 0, 0),
                load(t + 1, Const::Int(i64::from(i.aux))),
                Step::service(Service::Compare, a, t, t + 1, (if c != 0 { CmpOp::Ge } else { CmpOp::Eq }) as u32),
            ],
            MATCH_SEQ_ITEM => vec![load(t, Const::Int(i64::from(i.aux as i32))), Step::service(Service::GetIndex, a, b, t, 0)],
            MATCH_STAR_SLICE => {
                let (before, after) = ((i.aux & 0xffff) as i64, (i.aux >> 16) as i64);
                vec![
                    Step::service(Service::Len, t, b, 0, 0),
                    load(t + 1, Const::Int(after)),
                    arith(t + 4, t, t + 1, ArithOp::Sub as u32),
                    load(t + 3, Const::Int(before)),
                    load(t + 5, Const::Nil),
                    Step::service(Service::Slice, t + 2, b, t + 3, 0),
                    intrinsic(a, Intrinsic::ListFrom, t + 2, 1),
                ]
            }
            MATCH_KEYS | MATCH_REST => {
                let mut v = vec![Step::service(Service::New, t, a, b, abi::TUPLE)];
                v.extend(helper(if op == MATCH_KEYS { "__match_keys" } else { "__match_rest" }, &[c, t], a, t + 1));
                v
            }
            MATCH_CLASS => vec![
                global_get(t, "__match_class"),
                copy(t + 1, b),
                copy(t + 2, a),
                copy(t + 3, a + 1),
                load(t + 4, Const::Int(i64::from(i.aux & 0xffff))),
                load(t + 5, Const::Int(i64::from(i.aux >> 16))),
                call(t, 5),
                copy(a, t),
            ],
            GET_AITER | GET_ANEXT => {
                let name = if op == GET_AITER { "__aiter__" } else { "__anext__" };
                let mut v = get_attribute(t + 2, b, name, t);
                v.extend([call(t + 2, 0), copy(a, t + 2)]);
                v
            }
            END_ASYNC_FOR => vec![
                global_get(t, "StopAsyncIteration"),
                Step::service(Service::InstanceOf, t + 1, a, t, 0),
                Step::Branch { test: t + 1, when: true, target: i.aux as usize },
                throw(a),
            ],
            BEFORE_ASYNC_WITH => {
                let mut v = vec![copy(t, a)];
                v.extend(get_attribute(t + 2, t, "__aexit__", t + 4));
                v.extend(get_attribute(t + 3, t, "__aenter__", t + 4));
                v.extend([call(t + 3, 0), copy(b, t + 3), copy(a, t + 2)]);
                v
            }
            ASYNC_GEN_WRAP => vec![copy(a, b)],
            LOAD_LOCALS if in_class => vec![copy(a, 0)],
            LOAD_LOCALS => vec![intrinsic(a, Intrinsic::Globals, a, 0)],
            LOAD_CLASSDEREF | LOAD_FROM_DICT_OR_DEREF => {
                let (mapping, cell) = if op == LOAD_CLASSDEREF { (0, b) } else { (b, p.data.cell_base as usize + c) };
                let name = crate::vm::cell_name(&code, c);
                vec![
                    copy(t, mapping),
                    load(t + 1, text(&name)),
                    intrinsic(t + 2, Intrinsic::HasOwn, t, 2),
                    intrinsic(a, Intrinsic::RawGet, t, 2),
                    Step::Branch { test: t + 2, when: true, target: next },
                    Step::service(Service::GetCell, a, cell, 0, 0),
                ]
            }
            LOAD_FROM_DICT_OR_GLOBALS => {
                let name = string_of(p, i.aux as usize)?;
                let mut v = vec![
                    copy(t, b),
                    load(t + 1, text(&name)),
                    intrinsic(t + 2, Intrinsic::HasOwn, t, 2),
                    intrinsic(a, Intrinsic::RawGet, t, 2),
                    Step::Branch { test: t + 2, when: true, target: next },
                ];
                match &modname {
                    Some(m) => v.extend([
                        global_get(t + 3, "__modlookup"),
                        global_get(t + 4, &super::table_global(m)),
                        load(t + 5, text(&name)),
                        call(t + 3, 2),
                        copy(a, t + 3),
                    ]),
                    None => v.push(global_get(a, &name)),
                }
                v
            }
            IMPORT_STAR => {
                let dest = match &modname {
                    Some(m) => global_get(t + 2, &super::table_global(m)),
                    None => load(t + 2, Const::Nil),
                };
                vec![global_get(t, "__import_star"), copy(t + 1, a), dest, call(t, 2)]
            }
            o if (BIN_BASE..BIN_BASE + 13).contains(&o) || (INPLACE_BASE..INPLACE_BASE + 13).contains(&o) => {
                let index = if o >= INPLACE_BASE { o - INPLACE_BASE } else { o - BIN_BASE };
                let imm = match binop_of(index) {
                    crate::ast::BinOp::BitAnd => abi::ARITH_AND,
                    crate::ast::BinOp::BitOr => abi::ARITH_OR,
                    crate::ast::BinOp::BitXor => abi::ARITH_XOR,
                    crate::ast::BinOp::LShift => abi::ARITH_SHL,
                    crate::ast::BinOp::RShift => abi::ARITH_SHR,
                    crate::ast::BinOp::MatMult => {
                        return Ok(vec![
                            copy(t, b),
                            load(t + 1, text("__matmul__")),
                            intrinsic(t + 2, Intrinsic::GetAttribute, t, 2),
                            copy(t + 3, c),
                            call(t + 2, 1),
                            copy(a, t + 2),
                        ])
                    }
                    _ => return Err("an arithmetic operator without a core opcode".into()),
                };
                vec![arith(a, b, c, if o >= INPLACE_BASE { imm | abi::IN_PLACE } else { imm })]
            }
            other => return Err(format!("extension opcode {other} is not supported")),
        })
    }
}

/// `dst = name(args...)` for a prelude function; uses registers from `t`.
fn helper(name: &str, args: &[usize], dst: usize, t: usize) -> Vec<Step> {
    let mut v = vec![global_get(t, name)];
    v.extend(args.iter().enumerate().map(|(k, &r)| copy(t + 1 + k, r)));
    v.extend([call(t, args.len()), copy(dst, t)]);
    v
}

/// `dst = name` in the globals of `module`, else in the plain globals.
fn module_get(module: &str, dst: usize, name: &str, t: usize, next: usize) -> Vec<Step> {
    vec![
        global_get(t, &super::table_global(module)),
        load(t + 1, text(name)),
        intrinsic(t + 2, Intrinsic::HasOwn, t, 2),
        intrinsic(dst, Intrinsic::RawGet, t, 2),
        Step::Branch { test: t + 2, when: true, target: next },
        global_get(dst, name),
    ]
}

fn module_set(module: &str, src: usize, name: &str, t: usize) -> Vec<Step> {
    vec![
        global_get(t, &super::table_global(module)),
        load(t + 1, text(name)),
        copy(t + 2, src),
        intrinsic(t + 3, Intrinsic::SetAttribute, t, 3),
    ]
}

impl PyAdapter {
    /// The module of a code object, None for the program and the prelude.
    pub(super) fn module_name(&self, code: &Rc<crate::bytecode::Code>) -> Option<String> {
        self.index.get(&Rc::as_ptr(code)).and_then(|&k| self.code_module.get(k as usize)).cloned().flatten()
    }

    /// The modules an import runs, in order, and the global holding its result; or why the
    /// module cannot be imported.
    fn import_plan(&self, package: Option<&str>, name: &str, level: u32, from: &[String]) -> Result<(Vec<String>, String), String> {
        let resolved = super::resolve(package, name, level)?;
        if super::MODULES.contains(&resolved.as_str()) {
            return Ok((vec![], format!("__module_{resolved}")));
        }
        let mut loads = super::chain(&resolved);
        if let Some(missing) = loads.iter().find(|m| !self.packages.contains_key(*m)) {
            return Err(self.unavailable.get(missing).cloned().unwrap_or_else(|| format!("No module named '{missing}'")));
        }
        for x in from {
            let sub = format!("{resolved}.{x}");
            if self.packages.contains_key(&sub) {
                loads.push(sub);
            }
        }
        let shown = if from.is_empty() && level == 0 { loads[0].clone() } else { resolved };
        Ok((loads, super::table_global(&shown)))
    }
}

/// What an instruction the tier cannot lower does when it runs, so that only the code that
/// reaches it fails.
pub(super) fn raise_unsupported(why: &str, t: usize, pc: usize) -> Vec<Step> {
    vec![
        global_get(t, "NotImplementedError"),
        load(t + 1, text(why)),
        call(t, 1),
        throw(t),
        Step::Jump { target: pc },
    ]
}
