//! The operations of Python's extension opcodes (`shared::ext`) and of the core opcodes whose
//! Python meaning differs from the shared lowering.
use std::rc::Rc;

use super::PySource;
use crate::bytecode::{CO_CLASS_BODY, MF_ANNOTATIONS, MF_CLOSURE, MF_DEFAULTS, MF_KWDEFAULTS};
use crate::object::{Kind, Value};
use crate::shared::ext::*;
use crate::shared::translate::binop_of;
use lumen_vm::aot_abi::dynamic::{self as abi, Intrinsic};
use lumen_vm::bytecode::{Insn, Op as Core, Proto};
use lumen_vm::ir::import::Unit;
use lumen_vm::ir::{run, Args, Arith, Capture, Compare, Const, Op, Operand, Over, Results, Spread};

use crate::vm::Interp;

/// Call the function in `first` with `args` arguments after it; the result replaces it.
fn call(first: usize, args: usize) -> Op {
    Op::Call { callee: first, receiver: None, args: Args::run(first + 1, args), results: Results::one(first) }
}

fn unbound_message(code: &crate::bytecode::Code, register: usize) -> String {
    match code.varnames.get(register) {
        Some(name) => format!("cannot access local variable '{name}' where it is not associated with a value"),
        None => "cannot access a local variable where it is not associated with a value".to_string(),
    }
}

/// `dst = obj.name` with Python's attribute rules. Uses `t` and `t + 1`.
fn get_attribute(dst: usize, obj: usize, name: &str, t: usize) -> Vec<Op> {
    vec![Op::Copy { dst: t, src: obj }, Op::Const { dst: t + 1, value: Const::text(name) }, Op::library(dst, Intrinsic::GetAttribute, [t, t + 1])]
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

impl PySource {
    /// A tuple constant built from its items, nested tuples included. The registers from `*free`
    /// hold the items; `dst` receives the tuple.
    pub(super) fn tuple(&self, items: &[Value], dst: usize, free: &mut usize, out: &mut Vec<Op>) -> Result<(), String> {
        let base = *free;
        *free += items.len();
        for (k, v) in items.iter().enumerate() {
            self.value(v, base + k, free, out)?;
        }
        out.push(Op::New { dst, kind: abi::TUPLE, items: run(base, items.len()) });
        Ok(())
    }

    /// A constant of any shape in `dst`: plain constants load directly, the rest is built by
    /// calling the prelude. Registers from `*free` are scratch space.
    pub(super) fn value(&self, v: &Value, dst: usize, free: &mut usize, out: &mut Vec<Op>) -> Result<(), String> {
        if let Some(items) = v.tuple_items() {
            return self.tuple(items, dst, free, out);
        }
        if let Some(c) = super::constant(v) {
            out.push(Op::Const { dst, value: c });
            return Ok(());
        }
        match v {
            Value::Ellipsis => out.push(Op::GetGlobal { dst, name: "Ellipsis".into(), optional: false }),
            Value::NotImplemented => out.push(Op::GetGlobal { dst, name: "NotImplemented".into(), optional: false }),
            Value::Obj(o) => match &o.kind {
                Kind::Complex(re, im) => {
                    let f = *free;
                    *free += 3;
                    out.extend([Op::GetGlobal { dst: f, name: "complex".into(), optional: false }, Op::Const { dst: f + 1, value: Const::Num(*re) }, Op::Const { dst: f + 2, value: Const::Num(*im) }, call(f, 2), Op::Copy { dst, src: f }]);
                }
                Kind::Slice(a, b, c) => {
                    let f = *free;
                    *free += 4;
                    out.push(Op::GetGlobal { dst: f, name: "slice".into(), optional: false });
                    for (k, part) in [a, b, c].into_iter().enumerate() {
                        self.value(part, f + 1 + k, free, out)?;
                    }
                    out.extend([call(f, 3), Op::Copy { dst, src: f }]);
                }
                Kind::FrozenSet(_) => return Err("a frozenset constant of these items is not supported".into()),
                Kind::Code(_) => return Err("a code object is only supported where a function is created".into()),
                _ => return Err("a constant of this type is not supported".into()),
            },
            _ => return Err("a constant of this type is not supported".into()),
        }
        Ok(())
    }

    /// The operations of a core opcode with Python semantics of its own, or None for the shared
    /// translation.
    pub(super) fn core_ops(&self, p: &Proto<Interp>, pc: usize, i: &Insn) -> Result<Option<Vec<Op>>, String> {
        let t = usize::from(p.max_stack);
        Ok(match i.op() {
            Some(Core::GetField) => {
                let name = string_of(p, i.k())?;
                let next = pc + i.len as usize;
                Some(vec![
                    Op::Copy { dst: t, src: i.b() },
                    Op::Const { dst: t + 1, value: Const::text(&name) },
                    Op::Const { dst: t + 2, value: Const::Hole },
                    Op::library(i.a(), Intrinsic::GetAttribute, [t, t + 1, t + 2]),
                    Op::Const { dst: t + 3, value: Const::Hole },
                    Op::Compare { dst: t + 3, op: Compare::Same, lhs: i.a(), rhs: t + 3 },
                    Op::Branch { test: t + 3, when: false, to: next },
                    Op::GetGlobal { dst: t + 3, name: "__fallback".into(), optional: false },
                    Op::Copy { dst: t + 4, src: t },
                    Op::Const { dst: t + 5, value: Const::text(&name) },
                    call(t + 3, 2),
                    Op::Copy { dst: i.a(), src: t + 3 },
                ])
            }
            Some(Core::SetField) => {
                let name = string_of(p, i.k())?;
                Some(vec![
                    Op::Copy { dst: t, src: i.b() },
                    Op::Const { dst: t + 1, value: Const::text(&name) },
                    Op::Copy { dst: t + 2, src: i.a() },
                    Op::library(t + 3, Intrinsic::SetAttribute, [t, t + 1, t + 2]),
                ])
            }
            Some(Core::GetGlobal) => {
                let name = string_of(p, i.k())?;
                if name == "NotImplemented" {
                    return Ok(Some(vec![Op::Const { dst: i.a(), value: Const::Hole }]));
                }
                match p.data.code.upgrade().and_then(|c| self.module_name(&c)) {
                    Some(m) => Some(module_get(&m, i.a(), &name, t, pc + i.len as usize)),
                    None => None,
                }
            }
            Some(Core::SetGlobal) => match p.data.code.upgrade().and_then(|c| self.module_name(&c)) {
                Some(m) => Some(module_set(&m, i.a(), &string_of(p, i.k())?, t)),
                None => None,
            },
            Some(Core::Method) => return Err("a method call is not translated for this tier".into()),
            Some(op @ (Core::LoadK | Core::LoadKX)) => {
                let k = if op == Core::LoadK { i.du() } else { i.aux as usize };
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

    /// The operations of one of Python's extension opcodes.
    pub(super) fn extension_ops(&self, p: &Proto<Interp>, pc: usize, i: &Insn, out: &mut Unit<'_, Interp>) -> Result<Vec<Op>, String> {
        let (a, b, c) = (i.a(), i.b(), i.c());
        let t = usize::from(p.max_stack);
        let next = pc + i.len as usize;
        let code = p.data.code.upgrade().ok_or("code object released")?;
        let in_class = code.has(CO_CLASS_BODY);
        let op = i.opcode();
        let modname = self.module_name(&code);
        let unsupported = |what: &str| -> Result<Vec<Op>, String> { Err(format!("{what} is not supported")) };
        Ok(match op {
            CHECK_BOUND => vec![
                Op::Const { dst: t, value: Const::Hole },
                Op::Compare { dst: t + 1, op: Compare::Same, lhs: a, rhs: t },
                Op::Branch { test: t + 1, when: false, to: next },
                Op::GetGlobal { dst: t, name: "UnboundLocalError".into(), optional: false },
                Op::Const { dst: t + 1, value: Const::text(&unbound_message(&code, a)) },
                call(t, 1),
                Op::Throw { value: t, keeps_frames: false },
            ],
            INIT_UNBOUND => (0..b).map(|k| Op::Const { dst: a + k, value: Const::Hole }).collect(),
            DEL_FAST => vec![Op::Const { dst: a, value: Const::Hole }],
            DISCARD => vec![Op::Clear { first: a, count: 1 }],
            LOAD_DEREF => vec![Op::GetCell { dst: a, cell: b, unset: false }],
            DEL_DEREF => vec![Op::Const { dst: t, value: Const::Hole }, Op::SetCell { cell: a, src: t }],
            ENTER => {
                let mut v = vec![Op::Const { dst: t, value: Const::Hole }];
                v.extend((0..b).map(|k| Op::NewCell { dst: a + k, src: t }));
                v.extend((0..c).map(|k| Op::GetCapture { dst: a + b + k, index: k }));
                v
            }
            DEL_ATTR => {
                let name = string_of(p, i.aux as usize)?;
                vec![Op::GetGlobal { dst: t, name: "__delattr".into(), optional: false }, Op::Copy { dst: t + 1, src: a }, Op::Const { dst: t + 2, value: Const::text(&name) }, call(t, 2)]
            }
            DEL_SUBSCR => vec![
                Op::Delete { on: a, key: b, existed: t },
                Op::Branch { test: t, when: true, to: next },
                Op::Fail { code: abi::MISSING_KEY },
            ],
            DEL_GLOBAL | DEL_NAME => {
                let name = string_of(p, i.aux as usize)?;
                let table = if op == DEL_NAME && in_class {
                    Op::Copy { dst: t, src: 0 }
                } else if let Some(m) = &modname {
                    Op::GetGlobal { dst: t, name: super::table_global(m).into(), optional: false }
                } else {
                    Op::library(t, Intrinsic::Globals, [])
                };
                let mut v = vec![table, Op::Const { dst: t + 1, value: Const::text(&name) }, Op::library(t + 2, Intrinsic::RawRemove, [t, t + 1])];
                if modname.is_none() && !(op == DEL_NAME && in_class) {
                    v.extend([Op::GetGlobal { dst: t + 3, name: "__restore_builtin".into(), optional: false }, Op::Copy { dst: t + 4, src: t + 1 }, call(t + 3, 1)]);
                }
                v.extend([Op::Branch { test: t + 2, when: true, to: next }, Op::Fail { code: abi::MISSING_NAME }]);
                v
            }
            SETUP_ANNOTATIONS if !in_class => vec![Op::New { dst: t, kind: abi::MAP, items: vec![] }, Op::SetGlobal { name: "__annotations__".into(), src: t }],
            SETUP_ANNOTATIONS => vec![
                Op::New { dst: t + 3, kind: abi::MAP, items: vec![] },
                Op::Const { dst: t + 2, value: Const::text("__annotations__") },
                Op::SetIndex { on: 0, key: t + 2, src: t + 3 },
            ],
            UNARY_POS => vec![Op::Negate { dst: a, src: b }, Op::Negate { dst: a, src: a }],
            UNARY_INVERT => vec![Op::Invert { dst: a, src: b }],
            IS => vec![Op::Compare { dst: a, op: Compare::Same, lhs: b, rhs: c }],
            IS_NOT => vec![
                Op::Compare { dst: a, op: Compare::Same, lhs: b, rhs: c },
                Op::Truth { dst: a, src: a, negate: true },
            ],
            IN => vec![Op::Contains { dst: a, item: b, on: c }],
            NOT_IN => vec![Op::Contains { dst: a, item: b, on: c }, Op::Truth { dst: a, src: a, negate: true }],
            GET_ITER | GET_YIELD_FROM_ITER => vec![Op::Iterate { dst: a, src: b, over: Over::Default }],
            FOR_ITER => vec![
                Op::Next { dst: a, iterator: b, has: t },
                Op::Branch { test: t, when: false, to: i.aux as usize },
            ],
            BUILD_TUPLE => vec![Op::New { dst: a, kind: abi::TUPLE, items: run(a, b) }],
            BUILD_LIST => vec![Op::New { dst: a, kind: abi::LIST, items: run(a, b) }],
            BUILD_SET | BUILD_SET_CONST => vec![Op::New { dst: a, kind: abi::SET, items: run(a, b) }],
            BUILD_MAP => vec![Op::New { dst: a, kind: abi::MAP, items: run(a, 2 * b) }],
            BUILD_STRING => match b {
                0 => vec![Op::Const { dst: a, value: Const::text("") }],
                1 => vec![],
                n => vec![Op::Concat { dst: a, parts: (a..=a + n - 1).collect() }],
            },
            BUILD_SLICE => {
                let mut v = vec![Op::GetGlobal { dst: t, name: "slice".into(), optional: false }, Op::Copy { dst: t + 1, src: a }, Op::Copy { dst: t + 2, src: a + 1 }];
                if b > 2 {
                    v.push(Op::Copy { dst: t + 3, src: a + 2 });
                }
                v.extend([call(t, b), Op::Copy { dst: a, src: t }]);
                v
            }
            LIST_APPEND | SET_ADD => vec![Op::Append { to: a, items: Args::run(b, 1) }],
            LIST_EXTEND | SET_UPDATE | DICT_UPDATE | KW_MERGE => vec![Op::Extend { to: a, from: b }],
            MAP_ADD => vec![Op::SetIndex { on: a, key: b, src: c }],
            LIST_TO_TUPLE => vec![Op::library(a, Intrinsic::ToTuple, [b])],
            UNPACK => {
                let mut v = vec![Op::Unpack { first: t, count: c, src: b, how: Spread::Exact }];
                v.extend((0..c).map(|k| Op::Copy { dst: a + c - 1 - k, src: t + k }));
                v
            }
            UNPACK_EX => {
                let (before, after) = ((i.aux & 0xffff) as usize, (i.aux >> 16) as usize);
                let n = before + after + 1;
                let mut v = vec![Op::Unpack { first: t, count: n, src: b, how: Spread::Rest(before) }];
                v.extend((0..n).map(|k| Op::Copy { dst: a + n - 1 - k, src: t + k }));
                v
            }
            FORMAT if b == 3 => {
                let mut v = helper("ascii", &[a], a, t);
                v.extend([Op::Format { dst: t, src: a, quoted: false, spec: (c != 0).then_some(a + 1) }, Op::Copy { dst: a, src: t }]);
                v
            }
            FORMAT if b == 1 && c != 0 => {
                let mut v = helper("str", &[a], a, t);
                v.extend([Op::Format { dst: t, src: a, quoted: false, spec: Some(a + 1) }, Op::Copy { dst: a, src: t }]);
                v
            }
            FORMAT if self.formats && c != 0 && b == 0 => helper("_format_spec", &[a, a + 1], a, t),
            FORMAT => vec![
                Op::Format { dst: t, src: a, quoted: b >= 2, spec: (c != 0).then_some(a + 1) },
                Op::Copy { dst: a, src: t },
            ],
            CALL_EX => {
                let names = (b & 1 != 0).then_some(a + 2);
                vec![
                    Op::library(t, Intrinsic::ListFrom, [a + 1]),
                    Op::CallList { dst: a, callee: a, list: t, names },
                ]
            }
            RAISE => match b {
                0 => vec![Op::GetGlobal { dst: t, name: "__handled".into(), optional: false }, Op::Throw { value: t, keeps_frames: false }, Op::Jump { to: pc }],
                1 => vec![Op::GetGlobal { dst: t, name: "__exc".into(), optional: false }, Op::Copy { dst: t + 1, src: a }, call(t, 1), Op::Throw { value: t, keeps_frames: false }, Op::Jump { to: pc }],
                _ => vec![Op::GetGlobal { dst: t, name: "__raise_from".into(), optional: false }, Op::Copy { dst: t + 1, src: a }, Op::Copy { dst: t + 2, src: a + 1 }, call(t, 2), Op::Throw { value: t, keeps_frames: false }, Op::Jump { to: pc }],
            },
            PUSH_EXC_INFO => vec![
                Op::Copy { dst: t, src: a },
                Op::GetGlobal { dst: a, name: "__handled".into(), optional: false },
                Op::Copy { dst: b, src: t },
                Op::SetGlobal { name: "__handled".into(), src: t },
                Op::GetGlobal { dst: t + 1, name: "__chain".into(), optional: false },
                Op::Copy { dst: t + 2, src: b },
                Op::Copy { dst: t + 3, src: a },
                call(t + 1, 2),
            ],
            SET_HANDLED => vec![Op::SetGlobal { name: "__handled".into(), src: a }, Op::Clear { first: a, count: b.max(1) - 1 + 1 }],
            CHECK_EXC => vec![Op::InstanceOf { dst: a, src: b, class: c }],
            RERAISE => vec![Op::Throw { value: a, keeps_frames: false }, Op::Jump { to: pc }],
            CLEANUP_RERAISE => vec![Op::SetGlobal { name: "__handled".into(), src: a }, Op::Throw { value: a + 2, keeps_frames: false }, Op::Jump { to: pc }],
            END_FINALLY => vec![Op::SetGlobal { name: "__handled".into(), src: a }, Op::Throw { value: a + 1, keeps_frames: false }, Op::Jump { to: pc }],
            SETUP_WITH => {
                let mut v = vec![Op::Copy { dst: t, src: a }];
                v.extend(get_attribute(t + 2, t, "__exit__", t + 4));
                v.extend(get_attribute(t + 3, t, "__enter__", t + 4));
                v.extend([call(t + 3, 0), Op::Copy { dst: b, src: t + 3 }, Op::Copy { dst: a, src: t + 2 }]);
                v
            }
            WITH_CALL_EXIT => vec![
                Op::Copy { dst: t, src: b },
                Op::Const { dst: t + 1, value: Const::Nil },
                Op::Const { dst: t + 2, value: Const::Nil },
                Op::Const { dst: t + 3, value: Const::Nil },
                call(t, 3),
                Op::Copy { dst: a, src: t },
            ],
            WITH_EXCEPT_START => vec![Op::GetGlobal { dst: t, name: "__with_exit".into(), optional: false }, Op::Copy { dst: t + 1, src: b }, Op::Copy { dst: t + 2, src: c }, call(t, 2), Op::Copy { dst: a, src: t }],
            WITH_EXCEPT_END => vec![Op::Branch { test: a, when: true, to: i.aux as usize }, Op::Throw { value: b, keeps_frames: false }],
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
                            v.extend([Op::GetGlobal { dst: t, name: super::load_global(&m).into(), optional: false }, call(t, 0)]);
                        }
                        v.push(Op::GetGlobal { dst: a, name: result.into(), optional: false });
                        v
                    }
                    Err(why) => vec![
                        Op::GetGlobal { dst: t, name: "ModuleNotFoundError".into(), optional: false },
                        Op::Const { dst: t + 1, value: Const::text(&why) },
                        call(t, 1),
                        Op::Throw { value: t, keeps_frames: false },
                    ],
                }
            }
            IMPORT_FROM => vec![Op::GetGlobal { dst: t, name: "__import_from".into(), optional: false }, Op::Copy { dst: t + 1, src: b }, Op::Const { dst: t + 2, value: Const::text(&string_of(p, i.aux as usize)?) }, call(t, 2), Op::Copy { dst: a, src: t }],
            LOAD_BUILD_CLASS => vec![Op::GetGlobal { dst: a, name: "__build_class__".into(), optional: false }],
            LOAD_ASSERTION_ERROR => vec![Op::GetGlobal { dst: a, name: "AssertionError".into(), optional: false }],
            LOAD_NAME if !in_class => {
                let name = string_of(p, i.aux as usize)?;
                match &modname {
                    Some(m) => module_get(m, a, &name, t, next),
                    None => vec![Op::GetGlobal { dst: a, name: name.into(), optional: false }],
                }
            }
            LOAD_NAME => {
                let name = string_of(p, i.aux as usize)?;
                let mut v = vec![
                    Op::Copy { dst: t, src: 0 },
                    Op::Const { dst: t + 1, value: Const::text(&name) },
                    Op::library(t + 2, Intrinsic::HasOwn, [t, t + 1]),
                    Op::library(a, Intrinsic::RawGet, [t, t + 1]),
                    Op::Branch { test: t + 2, when: true, to: next },
                ];
                match &modname {
                    Some(m) => {
                        v.extend([
                            Op::GetGlobal { dst: t + 3, name: "__modlookup".into(), optional: false },
                            Op::GetGlobal { dst: t + 4, name: super::table_global(m).into(), optional: false },
                            Op::Const { dst: t + 5, value: Const::text(&name) },
                            call(t + 3, 2),
                            Op::Copy { dst: a, src: t + 3 },
                        ]);
                        v
                    }
                    None => {
                        v.push(Op::GetGlobal { dst: a, name: name.into(), optional: false });
                        v
                    }
                }
            }
            STORE_NAME if !in_class => {
                let name = string_of(p, i.aux as usize)?;
                match &modname {
                    Some(m) => module_set(m, a, &name, t),
                    None => vec![Op::SetGlobal { name: name.into(), src: a }],
                }
            }
            STORE_NAME => {
                let name = string_of(p, i.aux as usize)?;
                vec![Op::Const { dst: t, value: Const::text(&name) }, Op::SetIndex { on: 0, key: t, src: a }]
            }
            YIELD => vec![Op::Yield { values: Args::one(b), results: Results::one(a) }],
            YIELD_FROM => vec![Op::Delegate { dst: a, src: a }, Op::Jump { to: i.aux as usize }],
            AWAIT => vec![Op::Await { dst: a, src: a }, Op::Jump { to: i.aux as usize }],
            GET_AWAITABLE => vec![Op::Copy { dst: a, src: b }],
            SLICE_GET => vec![Op::GetSlice { dst: a, on: b, range: [c, c + 1, c + 2] }],
            SLICE_SET if b == 255 => helper("__del_slice", &[a, c, c + 1, c + 2], t + 6, t),
            SLICE_SET => vec![Op::SetSlice { on: a, range: [c, c + 1, c + 2], src: b }],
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
                let mut v = Vec::new();
                let mut captures = Vec::with_capacity(nfree + 2);
                if let Some(tuple) = closure {
                    for k in 0..nfree {
                        v.push(Op::Const { dst: t + 1, value: Const::Int(k as i64) });
                        v.push(Op::GetIndex { dst: t + 8 + k, on: tuple, key: t + 1 });
                        captures.push(Capture::Reg(t + 8 + k));
                    }
                }
                captures.extend(defaults.map(Capture::Reg));
                captures.extend(kwdefaults.map(Capture::Reg));
                v.push(Op::Closure { dst: t, function: out.keyed(key)?, captures });
                if self.qualnames {
                    v.extend([
                        Op::Const { dst: t + 1, value: Const::text("__qualname__") },
                        Op::Const { dst: t + 2, value: Const::text(&child.qualname) },
                        Op::library(t + 3, Intrinsic::SetAttribute, [t, t + 1, t + 2]),
                    ]);
                }
                if let Some(r) = annotate {
                    v.extend([
                        Op::Const { dst: t + 1, value: Const::text("__annotate__") },
                        Op::Copy { dst: t + 2, src: r },
                        Op::library(t + 3, Intrinsic::SetAttribute, [t, t + 1, t + 2]),
                    ]);
                }
                if let Some(doc) = self.docs.then(|| child.doc.as_ref().and_then(|d| d.as_str().map(str::to_owned))).flatten() {
                    v.extend([
                        Op::Const { dst: t + 1, value: Const::text("__doc__") },
                        Op::Const { dst: t + 2, value: Const::text(&doc) },
                        Op::library(t + 3, Intrinsic::SetAttribute, [t, t + 1, t + 2]),
                    ]);
                }
                v.push(Op::Copy { dst: a, src: t });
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
                let mut v = vec![Op::New { dst: t, kind: abi::LIST, items: run(a + 1, npos) }];
                for (j, name) in names.iter().enumerate() {
                    v.push(Op::Const { dst: t + 1 + 2 * j, value: Const::text(name) });
                    v.push(Op::Copy { dst: t + 2 + 2 * j, src: a + 1 + npos + j });
                }
                v.push(Op::New { dst: map, kind: abi::MAP, items: run(t + 1, 2 * names.len()) });
                v.push(Op::CallList { dst: a, callee: a, list: t, names: Some(map) });
                v
            }
            GET_SUPER => {
                let name = string_of(p, i.aux as usize)?;
                vec![
                    Op::GetCell { dst: t, cell: b, unset: false },
                    Op::GetParent { dst: a, receiver: 0, after: t, name: Const::text(&name) },
                ]
            }
            SUPER_NEW => vec![
                Op::GetGlobal { dst: t, name: "super".into(), optional: false },
                Op::GetCell { dst: t + 1, cell: b, unset: false },
                Op::Copy { dst: t + 2, src: 0 },
                call(t, 2),
                Op::Copy { dst: a, src: t },
            ],
            CHECK_ARGS => vec![
                Op::ArgCount { dst: t + 1 },
                Op::GetCapture { dst: t + 2, index: c },
                Op::Length { dst: t + 3, src: t + 2 },
                Op::Const { dst: t + 4, value: Const::Int(a as i64) },
                Op::Binary { dst: t + 5, op: Arith::Sub, lhs: t + 4, rhs: Operand::Reg(t + 3), in_place: false },
                Op::Compare { dst: t + 6, op: Compare::Ge, lhs: t + 1, rhs: t + 5 },
                Op::Branch { test: t + 6, when: true, to: next },
                Op::GetGlobal { dst: t + 7, name: "_arity_error".into(), optional: false },
                Op::Const { dst: t + 8, value: Const::text(&code.qualname.to_string()) },
                Op::Const { dst: t + 9, value: Const::text(&code.varnames.iter().take(a as usize).map(|n| n.to_string()).collect::<Vec<_>>().join(",")) },
                Op::Copy { dst: t + 10, src: t + 1 },
                Op::Copy { dst: t + 11, src: t + 5 },
                call(t + 7, 4),
                Op::Throw { value: t + 7, keeps_frames: false },
                Op::Jump { to: pc },
            ],
            BIND_DEFAULT => {
                let argc = i.aux as i64;
                vec![
                    Op::ArgCount { dst: t + 1 },
                    Op::Const { dst: t + 2, value: Const::Int(b as i64) },
                    Op::Compare { dst: t + 3, op: Compare::Le, lhs: t + 1, rhs: t + 2 },
                    Op::Const { dst: t + 4, value: Const::Hole },
                    Op::Compare { dst: t + 5, op: Compare::Same, lhs: a, rhs: t + 4 },
                    Op::Binary { dst: t + 6, op: Arith::Or, lhs: t + 3, rhs: Operand::Reg(t + 5), in_place: false },
                    Op::Branch { test: t + 6, when: false, to: next },
                    Op::GetCapture { dst: t + 7, index: c },
                    Op::Length { dst: t + 8, src: t + 7 },
                    Op::Const { dst: t + 9, value: Const::Int(argc) },
                    Op::Binary { dst: t + 10, op: Arith::Sub, lhs: t + 9, rhs: Operand::Reg(t + 8), in_place: false },
                    Op::Binary { dst: t + 11, op: Arith::Sub, lhs: t + 2, rhs: Operand::Reg(t + 10), in_place: false },
                    Op::GetIndex { dst: a, on: t + 7, key: t + 11 },
                ]
            }
            BIND_REST => vec![Op::RestList { dst: a, tuple: true }],
            BIND_NAMES => vec![
                Op::Copy { dst: t, src: a },
                Op::BranchNil { test: t, when: false, empty: false, to: next },
                Op::New { dst: t, kind: abi::MAP, items: vec![] },
            ],
            KW_TAKE => {
                let name = string_of(p, i.aux as usize)?;
                vec![
                    Op::Const { dst: t + 1, value: Const::text(&name) },
                    Op::Contains { dst: t + 2, item: t + 1, on: t },
                    Op::Branch { test: t + 2, when: false, to: next },
                    Op::GetIndex { dst: a, on: t, key: t + 1 },
                    Op::Delete { on: t, key: t + 1, existed: t + 3 },
                    Op::Jump { to: next + 2 },
                ]
            }
            KW_DEFAULT if c == 255 => vec![Op::Fail { code: abi::TYPE }],
            KW_DEFAULT => {
                let name = string_of(p, i.aux as usize)?;
                vec![
                    Op::GetCapture { dst: t + 1, index: c },
                    Op::Const { dst: t + 2, value: Const::text(&name) },
                    Op::Contains { dst: t + 3, item: t + 2, on: t + 1 },
                    Op::library(a, Intrinsic::MapGetOr, [t + 1, t + 2]),
                    Op::Branch { test: t + 3, when: true, to: next },
                    Op::Fail { code: abi::TYPE },
                ]
            }
            KW_REST if a == 255 => vec![
                Op::Length { dst: t + 1, src: t },
                Op::Branch { test: t + 1, when: false, to: next },
                Op::Fail { code: abi::TYPE },
            ],
            KW_REST => vec![Op::Copy { dst: a, src: t }],
            MAKE_FUNCTION | CALL_KW => return unsupported("a function creation or keyword call outside the dynamic translation"),
            EXC_STAR_WRAP => helper("_star_wrap", &[b], a, t),
            EXC_STAR_END => helper("_star_end", &[b], a, t),
            EXC_STAR_SPLIT => {
                let mut v = helper("_star_match", &[a, a + 1], t + 6, t);
                v.extend(helper("_star_rest", &[a, a + 1], t + 7, t));
                v.extend([Op::Copy { dst: a + 1, src: t + 6 }, Op::Copy { dst: a, src: t + 7 }]);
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
                Op::Length { dst: t, src: b },
                Op::Const { dst: t + 1, value: Const::Int(i64::from(i.aux)) },
                Op::Compare { dst: a, op: if c != 0 { Compare::Ge } else { Compare::Eq }, lhs: t, rhs: t + 1 },
            ],
            MATCH_SEQ_ITEM => vec![Op::Const { dst: t, value: Const::Int(i64::from(i.aux as i32)) }, Op::GetIndex { dst: a, on: b, key: t }],
            MATCH_STAR_SLICE => {
                let (before, after) = ((i.aux & 0xffff) as i64, (i.aux >> 16) as i64);
                vec![
                    Op::Length { dst: t, src: b },
                    Op::Const { dst: t + 1, value: Const::Int(after) },
                    Op::Binary { dst: t + 4, op: Arith::Sub, lhs: t, rhs: Operand::Reg(t + 1), in_place: false },
                    Op::Const { dst: t + 3, value: Const::Int(before) },
                    Op::Const { dst: t + 5, value: Const::Nil },
                    Op::GetSlice { dst: t + 2, on: b, range: [t + 3, t + 4, t + 5] },
                    Op::library(a, Intrinsic::ListFrom, [t + 2]),
                ]
            }
            MATCH_KEYS | MATCH_REST => {
                let mut v = vec![Op::New { dst: t, kind: abi::TUPLE, items: run(a, b) }];
                v.extend(helper(if op == MATCH_KEYS { "__match_keys" } else { "__match_rest" }, &[c, t], a, t + 1));
                v
            }
            MATCH_CLASS => vec![
                Op::GetGlobal { dst: t, name: "__match_class".into(), optional: false },
                Op::Copy { dst: t + 1, src: b },
                Op::Copy { dst: t + 2, src: a },
                Op::Copy { dst: t + 3, src: a + 1 },
                Op::Const { dst: t + 4, value: Const::Int(i64::from(i.aux & 0xffff)) },
                Op::Const { dst: t + 5, value: Const::Int(i64::from(i.aux >> 16)) },
                call(t, 5),
                Op::Copy { dst: a, src: t },
            ],
            GET_AITER | GET_ANEXT => {
                let name = if op == GET_AITER { "__aiter__" } else { "__anext__" };
                let mut v = get_attribute(t + 2, b, name, t);
                v.extend([call(t + 2, 0), Op::Copy { dst: a, src: t + 2 }]);
                v
            }
            END_ASYNC_FOR => vec![
                Op::GetGlobal { dst: t, name: "StopAsyncIteration".into(), optional: false },
                Op::InstanceOf { dst: t + 1, src: a, class: t },
                Op::Branch { test: t + 1, when: true, to: i.aux as usize },
                Op::Throw { value: a, keeps_frames: false },
            ],
            BEFORE_ASYNC_WITH => {
                let mut v = vec![Op::Copy { dst: t, src: a }];
                v.extend(get_attribute(t + 2, t, "__aexit__", t + 4));
                v.extend(get_attribute(t + 3, t, "__aenter__", t + 4));
                v.extend([call(t + 3, 0), Op::Copy { dst: b, src: t + 3 }, Op::Copy { dst: a, src: t + 2 }]);
                v
            }
            ASYNC_GEN_WRAP => vec![Op::Copy { dst: a, src: b }],
            LOAD_LOCALS if in_class => vec![Op::Copy { dst: a, src: 0 }],
            LOAD_LOCALS => vec![Op::library(a, Intrinsic::Globals, [])],
            LOAD_CLASSDEREF | LOAD_FROM_DICT_OR_DEREF => {
                let (mapping, cell) = if op == LOAD_CLASSDEREF { (0, b) } else { (b, p.data.cell_base as usize + c) };
                let name = crate::vm::cell_name(&code, c);
                vec![
                    Op::Copy { dst: t, src: mapping },
                    Op::Const { dst: t + 1, value: Const::text(&name) },
                    Op::library(t + 2, Intrinsic::HasOwn, [t, t + 1]),
                    Op::library(a, Intrinsic::RawGet, [t, t + 1]),
                    Op::Branch { test: t + 2, when: true, to: next },
                    Op::GetCell { dst: a, cell, unset: false },
                ]
            }
            LOAD_FROM_DICT_OR_GLOBALS => {
                let name = string_of(p, i.aux as usize)?;
                let mut v = vec![
                    Op::Copy { dst: t, src: b },
                    Op::Const { dst: t + 1, value: Const::text(&name) },
                    Op::library(t + 2, Intrinsic::HasOwn, [t, t + 1]),
                    Op::library(a, Intrinsic::RawGet, [t, t + 1]),
                    Op::Branch { test: t + 2, when: true, to: next },
                ];
                match &modname {
                    Some(m) => v.extend([
                        Op::GetGlobal { dst: t + 3, name: "__modlookup".into(), optional: false },
                        Op::GetGlobal { dst: t + 4, name: super::table_global(m).into(), optional: false },
                        Op::Const { dst: t + 5, value: Const::text(&name) },
                        call(t + 3, 2),
                        Op::Copy { dst: a, src: t + 3 },
                    ]),
                    None => v.push(Op::GetGlobal { dst: a, name: name.into(), optional: false }),
                }
                v
            }
            IMPORT_STAR => {
                let dest = match &modname {
                    Some(m) => Op::GetGlobal { dst: t + 2, name: super::table_global(m).into(), optional: false },
                    None => Op::Const { dst: t + 2, value: Const::Nil },
                };
                vec![Op::GetGlobal { dst: t, name: "__import_star".into(), optional: false }, Op::Copy { dst: t + 1, src: a }, dest, call(t, 2)]
            }
            o if (BIN_BASE..BIN_BASE + 13).contains(&o) || (INPLACE_BASE..INPLACE_BASE + 13).contains(&o) => {
                let index = if o >= INPLACE_BASE { o - INPLACE_BASE } else { o - BIN_BASE };
                let op = match binop_of(index) {
                    crate::ast::BinOp::BitAnd => Arith::And,
                    crate::ast::BinOp::BitOr => Arith::Or,
                    crate::ast::BinOp::BitXor => Arith::Xor,
                    crate::ast::BinOp::LShift => Arith::Shl,
                    crate::ast::BinOp::RShift => Arith::Shr,
                    crate::ast::BinOp::MatMult => {
                        return Ok(vec![
                            Op::Copy { dst: t, src: b },
                            Op::Const { dst: t + 1, value: Const::text("__matmul__") },
                            Op::library(t + 2, Intrinsic::GetAttribute, [t, t + 1]),
                            Op::Copy { dst: t + 3, src: c },
                            call(t + 2, 1),
                            Op::Copy { dst: a, src: t + 2 },
                        ])
                    }
                    _ => return Err("an arithmetic operator without a core opcode".into()),
                };
                vec![Op::Binary { dst: a, op, lhs: b, rhs: Operand::Reg(c), in_place: o >= INPLACE_BASE }]
            }
            other => return Err(format!("extension opcode {other} is not supported")),
        })
    }
}

/// `dst = name(args...)` for a prelude function; uses registers from `t`.
fn helper(name: &str, args: &[usize], dst: usize, t: usize) -> Vec<Op> {
    let mut v = vec![Op::GetGlobal { dst: t, name: name.into(), optional: false }];
    v.extend(args.iter().enumerate().map(|(k, &r)| Op::Copy { dst: t + 1 + k, src: r }));
    v.extend([call(t, args.len()), Op::Copy { dst, src: t }]);
    v
}

/// `dst = name` in the globals of `module`, else in the plain globals.
fn module_get(module: &str, dst: usize, name: &str, t: usize, next: usize) -> Vec<Op> {
    vec![
        Op::GetGlobal { dst: t, name: super::table_global(module).into(), optional: false },
        Op::Const { dst: t + 1, value: Const::text(name) },
        Op::library(t + 2, Intrinsic::HasOwn, [t, t + 1]),
        Op::library(dst, Intrinsic::RawGet, [t, t + 1]),
        Op::Branch { test: t + 2, when: true, to: next },
        Op::GetGlobal { dst, name: name.into(), optional: false },
    ]
}

fn module_set(module: &str, src: usize, name: &str, t: usize) -> Vec<Op> {
    vec![
        Op::GetGlobal { dst: t, name: super::table_global(module).into(), optional: false },
        Op::Const { dst: t + 1, value: Const::text(name) },
        Op::Copy { dst: t + 2, src },
        Op::library(t + 3, Intrinsic::SetAttribute, [t, t + 1, t + 2]),
    ]
}

impl PySource {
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
pub(super) fn raise_unsupported(why: &str, t: usize, pc: usize) -> Vec<Op> {
    vec![
        Op::GetGlobal { dst: t, name: "NotImplementedError".into(), optional: false },
        Op::Const { dst: t + 1, value: Const::text(why) },
        call(t, 1),
        Op::Throw { value: t, keeps_frames: false },
        Op::Jump { to: pc },
    ]
}
