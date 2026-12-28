//! Python's extension ops (`EXT_BASE..=255`) and their handler. Each runs the same runtime
//! operation (`Interp::get_iter`, `make_function`, `do_raise`, ...) on the frame's registers. Operands are read before the result is written, so
//! a result register may be one of the operands (the translator retargets results onto locals).

use std::cell::RefCell;

use lumen_vm::bytecode::{ExtCtx, ExtFlow, Thread, EXT_BASE};
use lumen_vm::exec::Suspend;

use crate::bytecode::{UnOp, MF_ANNOTATIONS, MF_CLOSURE, MF_DEFAULTS, MF_KWDEFAULTS};
use crate::dict::PyDict;
use crate::object::*;
use crate::vm::{cell_name, dict_del_name, dict_get_name, dict_get_str, dict_set_name, dict_set_str, GenResult, Interp};

pub const CHECK_BOUND: u8 = EXT_BASE;

/// `CHECK_BOUND` / `DEL_FAST` operands for local `x` whose value is in register `r`: the local's
/// index is `r` itself, or `b | (c - 1) << 8` when `c != 0`.
pub(crate) fn bound_operands(x: usize, r: u8) -> (u8, u8, u8) {
    if x == r as usize {
        (r, 0, 0)
    } else {
        (r, x as u8, (x >> 8) as u8 + 1)
    }
}

/// The local a `CHECK_BOUND` / `DEL_FAST` names (see [`bound_operands`]).
fn local_of(a: usize, b: usize, c: usize) -> usize {
    if c == 0 {
        a
    } else {
        b | (c - 1) << 8
    }
}
pub const DEL_FAST: u8 = EXT_BASE + 1;
pub const LOAD_DEREF: u8 = EXT_BASE + 2;
pub const DEL_DEREF: u8 = EXT_BASE + 3;
pub const ENTER: u8 = EXT_BASE + 4;
pub const DEL_ATTR: u8 = EXT_BASE + 5;
pub const DEL_GLOBAL: u8 = EXT_BASE + 6;
pub const DEL_SUBSCR: u8 = EXT_BASE + 7;
pub const UNARY_POS: u8 = EXT_BASE + 8;
pub const UNARY_INVERT: u8 = EXT_BASE + 9;
pub const IS: u8 = EXT_BASE + 10;
pub const IS_NOT: u8 = EXT_BASE + 11;
pub const IN: u8 = EXT_BASE + 12;
pub const NOT_IN: u8 = EXT_BASE + 13;
pub const GET_ITER: u8 = EXT_BASE + 14;
pub const FOR_ITER: u8 = EXT_BASE + 15;
pub const BUILD_TUPLE: u8 = EXT_BASE + 16;
pub const BUILD_LIST: u8 = EXT_BASE + 17;
pub const BUILD_SET: u8 = EXT_BASE + 18;
pub const BUILD_SET_CONST: u8 = EXT_BASE + 19;
pub const BUILD_STRING: u8 = EXT_BASE + 20;
pub const BUILD_SLICE: u8 = EXT_BASE + 21;
pub const BUILD_MAP: u8 = EXT_BASE + 22;
pub const LIST_APPEND: u8 = EXT_BASE + 23;
pub const SET_ADD: u8 = EXT_BASE + 24;
pub const LIST_EXTEND: u8 = EXT_BASE + 25;
pub const SET_UPDATE: u8 = EXT_BASE + 26;
pub const DICT_UPDATE: u8 = EXT_BASE + 27;
pub const MAP_ADD: u8 = EXT_BASE + 28;
pub const KW_MERGE: u8 = EXT_BASE + 29;
pub const LIST_TO_TUPLE: u8 = EXT_BASE + 30;
pub const UNPACK: u8 = EXT_BASE + 31;
pub const UNPACK_EX: u8 = EXT_BASE + 32;
pub const FORMAT: u8 = EXT_BASE + 33;
pub const MAKE_FUNCTION: u8 = EXT_BASE + 34;
pub const CALL_KW: u8 = EXT_BASE + 35;
pub const CALL_EX: u8 = EXT_BASE + 36;
pub const RAISE: u8 = EXT_BASE + 37;
pub const PUSH_EXC_INFO: u8 = EXT_BASE + 38;
pub const SET_HANDLED: u8 = EXT_BASE + 39;
pub const CHECK_EXC: u8 = EXT_BASE + 40;
pub const EXC_STAR_WRAP: u8 = EXT_BASE + 41;
pub const EXC_STAR_SPLIT: u8 = EXT_BASE + 42;
pub const EXC_STAR_END: u8 = EXT_BASE + 43;
pub const RERAISE: u8 = EXT_BASE + 44;
pub const CLEANUP_RERAISE: u8 = EXT_BASE + 45;
pub const END_FINALLY: u8 = EXT_BASE + 46;
pub const SETUP_WITH: u8 = EXT_BASE + 47;
pub const WITH_CALL_EXIT: u8 = EXT_BASE + 48;
pub const WITH_EXCEPT_START: u8 = EXT_BASE + 49;
pub const WITH_EXCEPT_END: u8 = EXT_BASE + 50;
pub const IMPORT_NAME: u8 = EXT_BASE + 51;
pub const IMPORT_FROM: u8 = EXT_BASE + 52;
pub const LOAD_BUILD_CLASS: u8 = EXT_BASE + 53;
pub const LOAD_ASSERTION_ERROR: u8 = EXT_BASE + 54;
pub const INTRINSIC1: u8 = EXT_BASE + 55;
pub const INTRINSIC2: u8 = EXT_BASE + 56;
pub const MATCH_SEQUENCE: u8 = EXT_BASE + 57;
pub const MATCH_MAPPING: u8 = EXT_BASE + 58;
pub const MATCH_LEN: u8 = EXT_BASE + 59;
pub const MATCH_SEQ_ITEM: u8 = EXT_BASE + 60;
pub const MATCH_STAR_SLICE: u8 = EXT_BASE + 61;
pub const MATCH_KEYS: u8 = EXT_BASE + 62;
pub const MATCH_REST: u8 = EXT_BASE + 63;
pub const MATCH_CLASS: u8 = EXT_BASE + 64;
/// Clear register `A` (a discarded value) and run what dropping it queued.
pub const DISCARD: u8 = EXT_BASE + 65;
/// Suspend yielding `R(B)`; the sent value lands in `R(A)`.
pub const YIELD: u8 = EXT_BASE + 66;
/// `yield from` / `await` over the iterator in `R(A)` sending `R(A+1)`; aux: the exit pc.
pub const YIELD_FROM: u8 = EXT_BASE + 67;
pub const GET_AWAITABLE: u8 = EXT_BASE + 68;
pub const GET_YIELD_FROM_ITER: u8 = EXT_BASE + 69;
pub const GET_AITER: u8 = EXT_BASE + 70;
pub const GET_ANEXT: u8 = EXT_BASE + 71;
/// `R(A)` the exception, `R(B)` the async iterator; aux: the loop exit.
pub const END_ASYNC_FOR: u8 = EXT_BASE + 72;
pub const ASYNC_GEN_WRAP: u8 = EXT_BASE + 73;
pub const BEFORE_ASYNC_WITH: u8 = EXT_BASE + 74;
/// Name ops over the frame's namespace (class bodies, module code); aux: the name constant.
pub const LOAD_NAME: u8 = EXT_BASE + 110;
/// With B set, `R(A)` is read for the last time: the store takes it, so that a value it replaces
/// can go at once.
pub const STORE_NAME: u8 = EXT_BASE + 111;
pub const DEL_NAME: u8 = EXT_BASE + 112;
pub const LOAD_CLASSDEREF: u8 = EXT_BASE + 113;
pub const LOAD_FROM_DICT_OR_DEREF: u8 = EXT_BASE + 114;
pub const LOAD_FROM_DICT_OR_GLOBALS: u8 = EXT_BASE + 115;
pub const LOAD_LOCALS: u8 = EXT_BASE + 116;
pub const SETUP_ANNOTATIONS: u8 = EXT_BASE + 117;
pub const IMPORT_STAR: u8 = EXT_BASE + 118;
/// `BIN_BASE + k`: `R(A) = R(B) op R(C)` for the operator [`binop_of`]`(k)`.
pub const BIN_BASE: u8 = EXT_BASE + 80;
/// `INPLACE_BASE + k`: `R(A) = R(B) op= R(C)`.
pub const INPLACE_BASE: u8 = EXT_BASE + 96;

/// The operator of `BIN_BASE + k` and `INPLACE_BASE + k`.
pub fn binop_of(k: u8) -> crate::ast::BinOp {
    use crate::ast::BinOp;
    [
        BinOp::Add,
        BinOp::Sub,
        BinOp::Mult,
        BinOp::MatMult,
        BinOp::Div,
        BinOp::Mod,
        BinOp::Pow,
        BinOp::LShift,
        BinOp::RShift,
        BinOp::BitOr,
        BinOp::BitXor,
        BinOp::BitAnd,
        BinOp::FloorDiv,
    ][k as usize]
}

/// `R(A)` = closure of the code constant `aux` over the window `R(A)..` (defaults, kwdefaults,
/// annotations, closure tuple); `B` is the `MF_*` flags.
pub const MAKE_FUNCTION_K: u8 = EXT_BASE + 120;
/// `R(A)` = call of `R(A)` with `B` positional arguments and the keyword names in constant `aux`.
pub const CALL_KW_K: u8 = EXT_BASE + 121;
/// `R(A)` = attribute `aux` of `super()` for the class cell `R(B)` and the receiver `R(C)`.
pub const GET_SUPER: u8 = EXT_BASE + 123;
/// `R(A) = R(B)[R(C):R(C+1):R(C+2)]`.
pub const SLICE_GET: u8 = EXT_BASE + 93;
/// `R(A)[R(C):R(C+1):R(C+2)] = R(B)`.
pub const SLICE_SET: u8 = EXT_BASE + 94;
/// `R(A + k)` = item `k` of the iterable `R(B)`, `C` items. `aux` is zero for exactly `C`, else one
/// more than the position of the item that takes the rest as a list.
pub const UNPACK_FWD: u8 = EXT_BASE + 122;
/// `R(A) = await R(A)`, then continue at `aux` like `YIELD_FROM`.
pub const AWAIT: u8 = EXT_BASE + 95;
/// Fail with an arity error when the call gave fewer than `A` less the length of the defaults
/// tuple in upvalue `C` arguments.
pub const CHECK_ARGS: u8 = EXT_BASE + 75;
/// `R(A)` = the extra positional arguments as a tuple.
pub const BIND_REST: u8 = EXT_BASE + 77;
/// `R(A)` = the default of parameter `B` when the call did not supply it; the defaults tuple is
/// upvalue `C` and `aux` is the parameter count.
pub const BIND_DEFAULT: u8 = EXT_BASE + 76;
/// Entry of a function that collects named arguments: the unmatched ones arrive in register
/// `A` (the parameter count) as a map, or NIL.
pub const BIND_NAMES: u8 = EXT_BASE + 124;
/// `R(A)` = the named argument `aux` taken from the collected map when present; otherwise the
/// next instruction runs.
pub const KW_TAKE: u8 = EXT_BASE + 78;
/// `R(A)` = the default of keyword-only parameter `aux` from the dictionary in upvalue `C`, or
/// a missing-argument error when `C` is 255.
pub const KW_DEFAULT: u8 = EXT_BASE + 79;
/// `R(A)` = the named arguments left in the map, or when `A` is 255 an error unless none are.
pub const KW_REST: u8 = EXT_BASE + 109;
/// Locals `A..A+B` start unbound (HOLE), so reading one before assignment is detectable.
pub const INIT_UNBOUND: u8 = EXT_BASE + 125;
/// `R(A)` = the module imported by name `aux`, with the literal relative level `B` and the
/// from-list constant `aux2 - 1` (`aux2 == 0`: none).
pub const IMPORT_MODULE: u8 = EXT_BASE + 126;
/// `R(A)` = `super()` for the class cell `R(B)` and the first parameter in `R(0)`.
pub const SUPER_NEW: u8 = EXT_BASE + 127;

/// Words of extension instruction `op`.
pub fn ext_len(op: u8) -> usize {
    match op {
        UNPACK_FWD | DEL_ATTR | DEL_GLOBAL | FOR_ITER | UNPACK_EX | WITH_EXCEPT_END | IMPORT_NAME | IMPORT_FROM | INTRINSIC2 | MATCH_LEN
        | MATCH_SEQ_ITEM | MATCH_STAR_SLICE | MATCH_CLASS | YIELD_FROM | END_ASYNC_FOR | LOAD_NAME | STORE_NAME
        | DEL_NAME | LOAD_FROM_DICT_OR_GLOBALS | MAKE_FUNCTION_K | CALL_KW_K | GET_SUPER | AWAIT
        | BIND_DEFAULT | KW_TAKE | KW_DEFAULT => 2,
        IMPORT_MODULE => 3,
        _ => 1,
    }
}

type Th = Thread<Interp>;
type Flow = Result<ExtFlow<Value>, Value>;

/// The namespace name ops of the frame work on: the one its closure was run with (class
/// bodies, module code, `exec`), else its globals.
pub fn ns_of(cx: &ExtCtx<'_, Interp>) -> Obj {
    match cx.closure.upvals.get(cx.proto.data.ns_at) {
        Some(Value::Obj(o)) => o.clone(),
        _ => super::globals_of(cx.closure),
    }
}

fn err(e: Obj) -> Value {
    Value::Obj(e)
}

/// The empty set `to` and the set or frozenset `from`, which can be copied in table order.
fn empty_set_and_set<'v>(to: &'v Value, from: &'v Value) -> Option<(&'v RefCell<PyDict>, &'v RefCell<PyDict>)> {
    let (Value::Obj(to), Value::Obj(from)) = (to, from) else { return None };
    match (&to.kind, &from.kind) {
        (Kind::Set(to), Kind::Set(from) | Kind::FrozenSet(from)) if to.borrow().is_empty() => Some((to, from)),
        _ => None,
    }
}

impl Interp {
    pub(super) fn run_ext(&mut self, th: &mut Th, cx: ExtCtx<'_, Interp>) -> Flow {
        let i = cx.insn;
        let (a, b, c) = (i.a(), i.b(), i.c());
        let base = cx.base;
        let r = |th: &Th, x: usize| th.slot(base + x).clone();
        macro_rules! set {
            ($x:expr, $v:expr) => {{
                let v = $v;
                th.set_slot(base + $x, v);
            }};
        }
        macro_rules! t {
            ($e:expr) => {
                $e.map_err(err)?
            };
        }
        let op = i.opcode();
        match op {
            super::trace::TRACE => return self.trace_trap(th, &cx),
            CHECK_BOUND => {
                if matches!(th.slot(base + a), Value::Unbound) {
                    return Err(err(self.unbound_local(&cx, local_of(a, b, c))));
                }
            }
            DISCARD => {
                set!(a, Value::Unbound);
                self.drain_pending();
            }
            DEL_FAST => {
                if matches!(th.slot(base + a), Value::Unbound) {
                    return Err(err(self.unbound_local(&cx, local_of(a, b, c))));
                }
                set!(a, Value::Unbound);
                self.drain_pending();
            }
            LOAD_DEREF => {
                let v = match th.slot(base + b) {
                    Value::Obj(o) => match &o.kind {
                        Kind::Cell(c) => c.borrow().clone(),
                        _ => None,
                    },
                    _ => None,
                };
                match v {
                    Some(v) => set!(a, v),
                    None => return Err(err(self.unbound_cell(&cx, c))),
                }
            }
            DEL_DEREF => {
                if let Value::Obj(o) = th.slot(base + a) {
                    if let Kind::Cell(c) = &o.kind {
                        let old = c.borrow_mut().take();
                        drop(old);
                    }
                }
                self.drain_pending();
            }
            ENTER => {
                for k in 0..b {
                    set!(a + k, Value::Obj(Object::new(Kind::Cell(RefCell::new(None)))));
                }
                for k in 0..c {
                    let cell = cx.closure.upvals.get(1 + k).cloned().unwrap_or_default();
                    set!(a + b + k, cell);
                }
            }
            DEL_ATTR => {
                let name = self.const_name(&cx, i.aux);
                let o = r(th, a);
                t!(self.del_attr(&o, &name));
                self.drain_pending();
                if crate::watch::has_pending() {
                    self.flush_watchers();
                }
            }
            DEL_GLOBAL => {
                let name = self.const_name(&cx, i.aux);
                let g = super::globals_of(cx.closure);
                if crate::vm::dict_del_name(&g, &name).is_none() {
                    return Err(err(self.shared_name_err(&name)));
                }
                self.drain_pending();
            }
            DEL_SUBSCR => {
                let (o, k) = (r(th, a), r(th, b));
                t!(self.delitem(&o, &k));
                self.drain_pending();
            }
            UNARY_POS | UNARY_INVERT => {
                let x = r(th, b);
                let uop = if op == UNARY_POS { UnOp::Pos } else { UnOp::Invert };
                let v = t!(self.unary_op(uop, &x));
                set!(a, v);
            }
            IS | IS_NOT => {
                let t = th.slot(base + b).is(th.slot(base + c));
                set!(a, Value::Bool(t == (op == IS)));
            }
            IN | NOT_IN => {
                let (x, y) = (r(th, b), r(th, c));
                let t = t!(self.contains(&y, &x));
                set!(a, Value::Bool(t == (op == IN)));
            }
            GET_ITER => {
                let x = r(th, b);
                let v = t!(self.get_iter(&x));
                set!(a, v);
            }
            FOR_ITER => {
                #[cfg(feature = "jit")]
                if let Some(e) = self.sh.leaf_err.take() {
                    return Err(e);
                }
                let it = r(th, b);
                match t!(self.iter_step(&it)) {
                    Some(v) => set!(a, v),
                    None => {
                        set!(b, Value::Unbound);
                        return Ok(ExtFlow::Jump(i.aux as usize));
                    }
                }
            }
            BUILD_TUPLE | BUILD_LIST | BUILD_SET | BUILD_SET_CONST | BUILD_STRING | BUILD_SLICE => {
                // With `C`, the items are copied from `R(C - 1)` on; else they are taken from `R(A)` on.
                let items: Vec<Value> = if c != 0 && matches!(op, BUILD_TUPLE | BUILD_LIST | BUILD_SET) {
                    th.slots_mut(base + c - 1, b).to_vec()
                } else {
                    th.slots_mut(base + a, b).iter_mut().map(std::mem::take).collect()
                };
                let v = match op {
                    BUILD_TUPLE => Value::tuple(items),
                    BUILD_LIST => Value::list(items),
                    BUILD_SET => t!(self.new_set(items)),
                    BUILD_SET_CONST => {
                        let tmp = t!(self.new_set(items));
                        let res = t!(self.new_set(Vec::new()));
                        if let (Value::Obj(t), Value::Obj(r)) = (&tmp, &res) {
                            if let (Kind::Set(td), Kind::Set(rd)) = (&t.kind, &r.kind) {
                                rd.borrow_mut().merge_set(&td.borrow());
                            }
                        }
                        res
                    }
                    BUILD_STRING => {
                        let mut s = String::new();
                        for it in &items {
                            s.push_str(it.as_str().unwrap_or(""));
                        }
                        Value::string(s)
                    }
                    _ => {
                        let mut it = items.into_iter();
                        let start = it.next().unwrap_or(Value::None);
                        let stop = it.next().unwrap_or(Value::None);
                        let step = it.next().unwrap_or(Value::None);
                        Value::Obj(Object::new(Kind::Slice(start, stop, step)))
                    }
                };
                set!(a, v);
            }
            BUILD_MAP => {
                let copied = c != 0;
                let items = th.slots_mut(base + if copied { c - 1 } else { a }, 2 * b);
                let packed = self.sh.records.as_ref().and_then(|r| PyDict::literal(&r.hints, items));
                let d = if let Some(dict) = packed {
                    if !copied {
                        items.fill(Value::Unbound);
                    }
                    Object::new(Kind::Dict(RefCell::new(dict)))
                } else {
                    let items: Vec<Value> = if copied { items.to_vec() } else { items.iter_mut().map(std::mem::take).collect() };
                    let d = Object::new(Kind::Dict(RefCell::new(PyDict::new())));
                    let mut it = items.into_iter();
                    while let (Some(k), Some(v)) = (it.next(), it.next()) {
                        t!(self.dict_set(&d, k, v));
                    }
                    d
                };
                set!(a, Value::Obj(d));
            }
            LIST_APPEND => {
                let v = r(th, b);
                if let Some(l) = list_of(th.slot(base + a)) {
                    l.borrow_mut().push(v);
                } else {
                    let s = r(th, a);
                    if matches!(&s, Value::Obj(o) if matches!(o.kind, Kind::Set(_))) {
                        t!(self.set_add(&s, v));
                    }
                }
            }
            SET_ADD => {
                let (s, v) = (r(th, a), r(th, b));
                t!(self.set_add(&s, v));
            }
            LIST_EXTEND => {
                let (l, v) = (r(th, a), r(th, b));
                match &l {
                    Value::Obj(d) if matches!(d.kind, Kind::Dict(_)) => t!(self.dict_update_from(d, &v)),
                    _ => {
                        let items = t!(self.iterate_to_vec(&v));
                        if let Some(list) = list_of(&l) {
                            list.borrow_mut().extend(items);
                        } else if let Some((to, from)) = empty_set_and_set(&l, &v) {
                            to.borrow_mut().merge_set(&from.borrow());
                        } else if matches!(&l, Value::Obj(o) if matches!(o.kind, Kind::Set(_))) {
                            for x in items {
                                t!(self.set_add(&l, x));
                            }
                        }
                    }
                }
            }
            SET_UPDATE => {
                let (s, v) = (r(th, a), r(th, b));
                let items = t!(self.iterate_to_vec(&v));
                for x in items {
                    t!(self.set_add(&s, x));
                }
            }
            DICT_UPDATE => {
                let (d, v) = (r(th, a), r(th, b));
                if let Value::Obj(d) = d {
                    t!(self.dict_update_from(&d, &v));
                }
            }
            MAP_ADD => {
                let (d, k, v) = (r(th, a), r(th, b), r(th, c));
                if let Value::Obj(d) = d {
                    t!(self.dict_set(&d, k, v));
                }
            }
            KW_MERGE => {
                let (d, v, f) = (r(th, a), r(th, b), r(th, c));
                if let Value::Obj(d) = d {
                    t!(self.kw_merge(&d, &v, &f));
                }
            }
            LIST_TO_TUPLE => {
                let v = r(th, b);
                let items = match list_of(&v) {
                    Some(l) => l.borrow().clone(),
                    None => Vec::new(),
                };
                set!(a, Value::tuple(items));
            }
            UNPACK | UNPACK_EX => {
                let v = r(th, b);
                let items = if op == UNPACK {
                    t!(self.unpack_items(&v, c, None))
                } else {
                    let (before, after) = ((i.aux & 0xffff) as usize, (i.aux >> 16) as usize);
                    t!(self.unpack_items(&v, before, Some(after)))
                };
                let n = items.len();
                for (k, x) in items.into_iter().enumerate() {
                    set!(a + n - 1 - k, x);
                }
            }
            FORMAT => {
                let v = r(th, a);
                let spec = if c != 0 { Some(r(th, a + 1)) } else { None };
                let v = match b {
                    1 => Value::string(t!(self.str_of(&v))),
                    2 => Value::string(t!(self.repr_of(&v))),
                    3 => {
                        let rp = t!(self.repr_of(&v));
                        Value::string(crate::builtins::format::ascii_escape(&rp))
                    }
                    _ => v,
                };
                let spec_s = match &spec {
                    Some(s) => s.as_str().unwrap_or("").to_string(),
                    None => String::new(),
                };
                let out = if spec_s.is_empty() && v.as_str().is_some() && matches!(&v, Value::Obj(o) if o.cls.is_none()) {
                    v
                } else {
                    Value::string(t!(self.format_value(&v, &spec_s)))
                };
                if c != 0 {
                    set!(a + 1, Value::Unbound);
                }
                set!(a, out);
            }
            MAKE_FUNCTION => {
                let flags = b as u32;
                let n = 1 + (flags & 15).count_ones() as usize;
                let mut vals: Vec<Value> = th.slots_mut(base + a, n).iter_mut().map(std::mem::take).collect();
                let code = vals.pop().unwrap_or_default();
                let closure = if flags & MF_CLOSURE != 0 { vals.pop() } else { None };
                let ann = if flags & MF_ANNOTATIONS != 0 { vals.pop() } else { None };
                let kwd = if flags & MF_KWDEFAULTS != 0 { vals.pop() } else { None };
                let defaults = if flags & MF_DEFAULTS != 0 { vals.pop() } else { None };
                let g = super::globals_of(cx.closure);
                let f = t!(self.make_function_in(g, code, closure, ann, kwd, defaults));
                if let Value::Obj(fo) = &f {
                    self.func_created(fo);
                }
                set!(a, f);
            }
            CALL_KW => {
                self.drain_pending();
                let names = r(th, a + 1 + b);
                let mut args: Vec<Value> = th.slots_mut(base + a + 1, b).iter_mut().map(std::mem::take).collect();
                let f = r(th, a);
                let names = names.tuple_items().unwrap_or(&[]).to_vec();
                let npos = args.len() - names.len();
                let kwvals = args.split_off(npos);
                let kw: Vec<(Obj, Value)> =
                    names.into_iter().zip(kwvals).filter_map(|(n, v)| n.as_obj().cloned().map(|o| (o, v))).collect();
                set!(a + 1 + b, Value::Unbound);
                let v = t!(self.call(&f, args, kw));
                set!(a, v);
                self.after_native_call().map_err(err)?;
            }
            CALL_EX => {
                self.drain_pending();
                let f = r(th, a);
                let args = r(th, a + 1);
                let kwd = if b & 1 != 0 { Some(r(th, a + 2)) } else { None };
                let args: Vec<Value> = match args.tuple_items() {
                    Some(t) => t.to_vec(),
                    None => t!(self.iterate_to_vec(&args)),
                };
                let kw = match kwd {
                    Some(d) => t!(self.dict_to_kwargs(&d)),
                    None => Vec::new(),
                };
                set!(a + 1, Value::Unbound);
                if b & 1 != 0 {
                    set!(a + 2, Value::Unbound);
                }
                let v = t!(self.call(&f, args, kw));
                set!(a, v);
                self.after_native_call().map_err(err)?;
            }
            RAISE => {
                let cause = if b == 2 { Some(r(th, a + 1)) } else { None };
                let exc = if b >= 1 { Some(r(th, a)) } else { None };
                let e = t!(self.do_raise(exc, cause));
                return Err(err(e));
            }
            PUSH_EXC_INFO => {
                let exc = r(th, a);
                let prev = match self.handled.take() {
                    Some(p) => Value::Obj(p),
                    None => Value::None,
                };
                self.handled = exc.as_obj().cloned();
                set!(a, prev);
                set!(b, exc);
            }
            SET_HANDLED => {
                self.handled = th.slot(base + a).as_obj().cloned();
                for k in 0..b.max(1) {
                    set!(a + k, Value::Unbound);
                }
            }
            CHECK_EXC => {
                let (exc, ty) = (r(th, b), r(th, c));
                let m = t!(self.exc_matches(&exc, &ty));
                set!(a, Value::Bool(m));
            }
            EXC_STAR_WRAP => {
                let x = r(th, b);
                let g = t!(crate::builtins::excgroup::star_wrap(self, &x));
                set!(a, g);
            }
            EXC_STAR_SPLIT => {
                let (rem, ty) = (r(th, a), r(th, a + 1));
                let (rest, m) = t!(crate::builtins::excgroup::star_split(self, &rem, &ty));
                set!(a, rest);
                set!(a + 1, m);
            }
            EXC_STAR_END => {
                let rest = r(th, b);
                let rest = if rest.is_none() { rest } else { crate::builtins::excgroup::star_unwrap(rest) };
                set!(a, rest);
            }
            RERAISE => {
                let exc = r(th, a);
                return Err(self.reraise(exc));
            }
            CLEANUP_RERAISE => {
                let newexc = r(th, a + 2);
                self.handled = th.slot(base + a).as_obj().cloned();
                return Err(self.reraise(newexc));
            }
            END_FINALLY => {
                let exc = r(th, a + 1);
                self.handled = th.slot(base + a).as_obj().cloned();
                return Err(self.reraise(exc));
            }
            YIELD => {
                let v = r(th, b);
                return Ok(ExtFlow::Suspend { s: Suspend::Yield(v), dst: a as u8, want: 1 });
            }
            YIELD_FROM => {
                let (it, v) = (r(th, a), r(th, a + 1));
                let sent = self.send_to_iter(&it, v);
                // With `c`, StopAsyncIteration ends the delegation too, and R(c - 1) says whether a value arrived.
                let stopped = c != 0 && matches!(&sent, Err(e) if self.exc_is(e, "StopAsyncIteration"));
                if stopped {
                    set!(a + 1, Value::Unbound);
                    set!(a, Value::None);
                    set!(c - 1, Value::Bool(false));
                    return Ok(ExtFlow::Jump(i.aux as usize));
                }
                match t!(sent) {
                    GenResult::Yield(y) => {
                        return Ok(ExtFlow::Suspend { s: Suspend::Yield(y), dst: (a + 1) as u8, want: 1 });
                    }
                    GenResult::Return(x) => {
                        set!(a + 1, Value::Unbound);
                        set!(a, x);
                        if c != 0 {
                            set!(c - 1, Value::Bool(true));
                        }
                        return Ok(ExtFlow::Jump(i.aux as usize));
                    }
                }
            }
            GET_AWAITABLE => {
                let x = r(th, b);
                let v = t!(self.get_awaitable(&x));
                set!(a, v);
            }
            GET_YIELD_FROM_ITER => {
                let x = r(th, b);
                let v = if matches!(&x, Value::Obj(o) if matches!(o.kind, Kind::Generator(_))) { x } else { t!(self.get_iter(&x)) };
                set!(a, v);
            }
            GET_AITER => {
                let x = r(th, b);
                let v = t!(self.call_special(&x, "__aiter__", Vec::new()));
                set!(a, v);
            }
            GET_ANEXT => {
                let x = r(th, b);
                let v = t!(self.call_special(&x, "__anext__", Vec::new()));
                set!(a, v);
            }
            ASYNC_GEN_WRAP => {
                let x = r(th, b);
                set!(a, Value::Obj(Object::new(Kind::AsyncGenValue(x))));
            }
            END_ASYNC_FOR => {
                let exc = r(th, a);
                let stop = matches!(&exc, Value::Obj(e) if self.exc_is(e, "StopAsyncIteration"));
                if !stop {
                    return Err(self.reraise(exc));
                }
                set!(a, Value::Unbound);
                set!(b, Value::Unbound);
                return Ok(ExtFlow::Jump(i.aux as usize));
            }
            UNPACK_FWD => {
                let v = r(th, b);
                let items = if i.aux == 0 {
                    t!(self.unpack_items(&v, c, None))
                } else {
                    let before = i.aux as usize - 1;
                    t!(self.unpack_items(&v, before, Some(c - 1 - before)))
                };
                for (k, x) in items.into_iter().enumerate() {
                    set!(a + k, x);
                }
            }
            SLICE_GET => {
                let on = r(th, b);
                let s = Value::Obj(Object::new(Kind::Slice(r(th, c), r(th, c + 1), r(th, c + 2))));
                let v = t!(self.getitem(&on, &s));
                set!(a, v);
            }
            SLICE_SET => {
                let (on, v) = (r(th, a), r(th, b));
                let s = Value::Obj(Object::new(Kind::Slice(r(th, c), r(th, c + 1), r(th, c + 2))));
                t!(self.setitem(&on, s, v));
                self.drain_pending();
            }
            LOAD_NAME => {
                let name = self.const_name(&cx, i.aux);
                let ns = ns_of(&cx);
                let g = super::globals_of(cx.closure);
                let found = dict_get_name(&ns, &name).or_else(|| dict_get_name(&g, &name)).or_else(|| dict_get_name(&self.builtins, &name));
                match found {
                    Some(v) => set!(a, v),
                    None => return Err(err(self.shared_name_err(&name))),
                }
            }
            STORE_NAME => {
                let name = self.const_name(&cx, i.aux);
                let ns = ns_of(&cx);
                let v = if b != 0 { th.take_reg(a) } else { r(th, a) };
                if ns.cls.is_some() {
                    t!(self.setitem(&Value::Obj(ns), Value::Obj(name), v));
                } else {
                    dict_set_name(&ns, &name, v);
                }
                self.drain_pending();
            }
            DEL_NAME => {
                let name = self.const_name(&cx, i.aux);
                let ns = ns_of(&cx);
                if dict_del_name(&ns, &name).is_none() {
                    return Err(err(self.shared_name_err(&name)));
                }
                self.drain_pending();
            }
            LOAD_CLASSDEREF => {
                let n = cx.proto.data.code.upgrade().map(|code| cell_name(&code, c)).unwrap_or_default();
                let ns = ns_of(&cx);
                let mut found = dict_get_str(&ns, &n);
                if found.is_none() {
                    if let Value::Obj(o) = th.slot(base + b) {
                        if let Kind::Cell(cell) = &o.kind {
                            found = cell.borrow().clone();
                        }
                    }
                }
                match found {
                    Some(v) => set!(a, v),
                    None => return Err(err(self.unbound_cell(&cx, c))),
                }
            }
            LOAD_FROM_DICT_OR_DEREF => {
                let mapping = r(th, b);
                let n = cx.proto.data.code.upgrade().map(|code| cell_name(&code, c)).unwrap_or_default();
                let key = self.str_obj(&n);
                let mut found = t!(self.mapping_lookup(&mapping, &key));
                if found.is_none() {
                    let cell = cx.proto.data.cell_base as usize + c;
                    if let Value::Obj(o) = th.slot(base + cell) {
                        if let Kind::Cell(cell) = &o.kind {
                            found = cell.borrow().clone();
                        }
                    }
                }
                match found {
                    Some(v) => set!(a, v),
                    None => return Err(err(self.unbound_cell(&cx, c))),
                }
            }
            LOAD_FROM_DICT_OR_GLOBALS => {
                let name = self.const_name(&cx, i.aux);
                let mapping = r(th, b);
                let g = super::globals_of(cx.closure);
                let mut found = t!(self.mapping_lookup(&mapping, &name));
                if found.is_none() {
                    found = t!(self.load_global(&g, &name));
                }
                match found {
                    Some(v) => set!(a, v),
                    None => return Err(err(self.shared_name_err(&name))),
                }
            }
            LOAD_LOCALS => set!(a, Value::Obj(ns_of(&cx))),
            SETUP_ANNOTATIONS => {
                let ns = ns_of(&cx);
                if dict_get_str(&ns, "__annotations__").is_none() {
                    dict_set_str(&ns, "__annotations__", Value::dict(PyDict::new()));
                }
            }
            IMPORT_STAR => {
                let m = r(th, a);
                let ns = ns_of(&cx);
                t!(self.import_star(&m, &ns));
            }
            SETUP_WITH | BEFORE_ASYNC_WITH => {
                let mgr = r(th, a);
                let (enter, exit) = t!(self.lookup_context_methods(&mgr, op == BEFORE_ASYNC_WITH));
                set!(a, exit);
                let v = t!(self.call(&enter, Vec::new(), Vec::new()));
                set!(b, v);
            }
            WITH_CALL_EXIT => {
                let exit = r(th, b);
                let v = t!(self.call(&exit, vec![Value::None, Value::None, Value::None], Vec::new()));
                set!(a, v);
            }
            WITH_EXCEPT_START => {
                let (exit, exc) = (r(th, b), r(th, c));
                let ty = match &exc {
                    Value::Obj(e) => Value::Obj(self.type_of_obj(e)),
                    _ => Value::None,
                };
                let prev = std::mem::replace(&mut self.handled, exc.as_obj().cloned());
                let tb = match &exc {
                    Value::Obj(e) => match &e.kind {
                        Kind::Exception(d) => self.exc_tb(d),
                        _ => Value::None,
                    },
                    _ => Value::None,
                };
                let res = self.call(&exit, vec![ty, exc, tb], Vec::new());
                self.handled = prev;
                let v = t!(res);
                set!(a, v);
            }
            WITH_EXCEPT_END => {
                let (res, exc) = (r(th, a), r(th, b));
                if t!(self.truthy(&res)) {
                    return Ok(ExtFlow::Jump(i.aux as usize));
                }
                return Err(self.reraise(exc));
            }
            IMPORT_NAME => {
                let name = self.const_name(&cx, i.aux);
                let name = name.as_str_kind().unwrap_or("").to_string();
                let (level, from) = (r(th, b), r(th, c));
                let m = t!(self.import_name(&name, level.as_i64().unwrap_or(0) as usize, &from));
                set!(a, m);
            }
            IMPORT_FROM => {
                let name = self.const_name(&cx, i.aux);
                let m = r(th, b);
                let v = t!(self.import_from(&m, &name));
                set!(a, v);
            }
            LOAD_BUILD_CLASS => {
                let v = crate::vm::dict_get_str(&self.builtins, "__build_class__").unwrap_or(Value::None);
                set!(a, v);
            }
            LOAD_ASSERTION_ERROR => {
                let e = self.exc_type("AssertionError");
                set!(a, Value::Obj(e));
            }
            INTRINSIC1 => {
                let v = r(th, b);
                let out = if c as u32 == crate::bytecode::INTRINSIC1_PRINT {
                    t!(self.display_hook(v))
                } else {
                    t!(crate::builtins::typingm::intrinsic1(self, c as u32, v))
                };
                set!(a, out);
            }
            INTRINSIC2 => {
                let (x, y) = (r(th, b), r(th, c));
                let out = t!(crate::builtins::typingm::intrinsic2(self, i.aux, x, y));
                set!(a, out);
            }
            MATCH_SEQUENCE => {
                let v = self.match_is_sequence(th.slot(base + b));
                set!(a, Value::Bool(v));
            }
            MATCH_MAPPING => {
                let v = self.match_is_mapping(th.slot(base + b));
                set!(a, Value::Bool(v));
            }
            MATCH_LEN => {
                let v = r(th, b);
                let l = t!(self.len_of(&v));
                let n = i.aux as usize;
                set!(a, Value::Bool(if c != 0 { l >= n } else { l == n }));
            }
            MATCH_SEQ_ITEM => {
                let v = r(th, b);
                let items = t!(self.iterate_to_vec(&v));
                let k = i.aux as i32;
                let idx = if k < 0 { (items.len() as i32 + k) as usize } else { k as usize };
                set!(a, items.get(idx).cloned().unwrap_or(Value::None));
            }
            MATCH_STAR_SLICE => {
                let v = r(th, b);
                let items = t!(self.iterate_to_vec(&v));
                let (before, after) = ((i.aux & 0xffff) as usize, (i.aux >> 16) as usize);
                let end = items.len() - after;
                set!(a, Value::list(items[before..end].to_vec()));
            }
            MATCH_KEYS | MATCH_REST => {
                let keys: Vec<Value> = th.slots_mut(base + a, b).iter_mut().map(std::mem::take).collect();
                let subj = r(th, c);
                let v = if op == MATCH_KEYS {
                    t!(self.match_keys(&subj, &keys))
                } else {
                    t!(self.match_rest(&subj, &keys))
                };
                set!(a, v);
            }
            MATCH_CLASS => {
                let (cls, names) = (r(th, a), r(th, a + 1));
                let subj = r(th, b);
                let (npos, nkw) = ((i.aux & 0xffff) as usize, (i.aux >> 16) as usize);
                let v = t!(self.match_class(&subj, &cls, npos, nkw, &names));
                set!(a + 1, Value::Unbound);
                set!(a, v);
            }
            _ if (BIN_BASE..BIN_BASE + 13).contains(&op) => {
                let (x, y) = (r(th, b), r(th, c));
                let v = t!(self.binary_op(binop_of(op - BIN_BASE), &x, &y));
                set!(a, v);
            }
            _ if (INPLACE_BASE..INPLACE_BASE + 13).contains(&op) => {
                let (x, y) = (r(th, b), r(th, c));
                let v = t!(self.inplace_op(binop_of(op - INPLACE_BASE), x, &y));
                set!(a, v);
            }
            _ => {
                let e = self.new_exc_str("SystemError", &format!("unknown shared extension op {op}"));
                return Err(err(e));
            }
        }
        Ok(ExtFlow::Next)
    }

    /// A re-raise: the frame adds no traceback entry for it.
    fn reraise(&mut self, exc: Value) -> Value {
        self.no_tb = true;
        match exc {
            Value::Obj(e) => Value::Obj(e),
            _ => Value::Obj(self.new_exc_str("SystemError", "re-raise of a non-exception")),
        }
    }

    fn const_name(&self, cx: &ExtCtx<'_, Interp>, k: u32) -> Obj {
        match cx.proto.consts.get(k as usize) {
            Some(Value::Obj(o)) => o.clone(),
            _ => crate::object::Object::new(Kind::Str(PyStr::new("?"))),
        }
    }

    fn unbound_local(&mut self, cx: &ExtCtx<'_, Interp>, r: usize) -> Obj {
        let name = cx.proto.data.code.upgrade().and_then(|c| c.varnames.get(r).map(|s| s.to_string())).unwrap_or_default();
        self.new_exc_str(
            "UnboundLocalError",
            &format!("cannot access local variable '{}' where it is not associated with a value", name),
        )
    }

    fn unbound_cell(&mut self, cx: &ExtCtx<'_, Interp>, i: usize) -> Obj {
        let (name, free) = match cx.proto.data.code.upgrade() {
            Some(code) => {
                let free = i >= code.cellvars.len();
                let n = if free {
                    code.freevars.get(i - code.cellvars.len()).map(|s| s.to_string())
                } else {
                    code.cellvars.get(i).map(|s| s.to_string())
                };
                (n.unwrap_or_default(), free)
            }
            None => (String::new(), false),
        };
        if free {
            self.new_exc_str(
                "NameError",
                &format!("cannot access free variable '{}' where it is not associated with a value in enclosing scope", name),
            )
        } else {
            self.new_exc_str(
                "UnboundLocalError",
                &format!("cannot access local variable '{}' where it is not associated with a value", name),
            )
        }
    }

    pub(super) fn shared_name_err(&mut self, name: &Obj) -> Obj {
        let n = name.as_str_kind().unwrap_or("?").to_string();
        let e = self.new_exc_str("NameError", &format!("name '{}' is not defined", n));
        self.set_exc_attr(&e, "name", Value::str(&n));
        e
    }

    /// Whether [`drain_pending`](Interp::drain_pending) has something to run.
    #[inline]
    pub(crate) fn has_pending(&self) -> bool {
        crate::weak::has_pending() || crate::watch::has_pending()
    }

    /// Runs the pending weakref callbacks and watcher events.
    #[inline]
    pub(crate) fn drain_pending(&mut self) {
        if crate::weak::has_pending() {
            self.run_weak_callbacks();
        }
        if crate::watch::has_pending() {
            self.flush_watchers();
        }
    }

    /// CPython checks for signals when a native call returns.
    #[inline]
    pub(super) fn after_native_call(&mut self) -> R<()> {
        if lumen_os::signal::any_pending() {
            crate::builtins::signalm::check(self)?;
        }
        Ok(())
    }
}
