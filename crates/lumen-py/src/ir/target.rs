//! What the shared encoder ([`lumen_vm::ir::encode`]) asks of Python to write a module as bytecode:
//! constants, the data the interpreter keeps per function, and the operations that have no shared
//! instruction. Each of them is an instruction the interpreter already runs.

use std::cell::{OnceCell, RefCell};
use std::collections::BTreeMap;
use std::rc::{Rc, Weak};

use lumen_vm::aot_abi::dynamic::{self as abi, Intrinsic};
use lumen_vm::bytecode::{Op as B, Proto};
use lumen_vm::ir::encode::{Out, Placed, Prepared, Target};
use lumen_vm::ir::{Arith, Const, FuncId, Function, Module, Op, Operand, Part, Reg, Results, Spread};

use super::natives;
use super::UnitInfo;
use crate::bytecode::Code;
use crate::object::{is_name, SharedNames, Value, WeakObj};
use crate::pyint::BigInt;
use crate::shared::ext::*;
use crate::shared::ext::bound_operands;
use crate::shared::{CodeSlot, PyProto};
use crate::vm::Interp;

/// The functions of a module as the interpreter keeps them: a code object for each, which the
/// code objects of the functions that make closures of it hold.
pub(super) struct Bytecode {
    infos: BTreeMap<FuncId, UnitInfo>,
    codes: RefCell<BTreeMap<FuncId, Weak<Code>>>,
    names: SharedNames,
}

/// A module whose functions are written as bytecode when they first run. Its code objects hold it.
pub(crate) struct Unit {
    target: Bytecode,
    prepared: RefCell<Prepared>,
    shells: RefCell<BTreeMap<FuncId, Rc<Proto<Interp>>>>,
}

impl Unit {
    /// The code objects of every function of `prepared`, and the one of its first function.
    pub(super) fn start(target: Bytecode, prepared: Prepared) -> Result<Rc<Code>, String> {
        let main = *prepared.module.init.first().ok_or("a module without a main function")?;
        let unit = Rc::new(Unit { target, prepared: RefCell::new(prepared), shells: RefCell::default() });
        let mut made = BTreeMap::new();
        let code = unit.code(main, &mut made, &mut Vec::new())?;
        unit.target.codes.replace(made.iter().map(|(&id, code)| (id, Rc::downgrade(code))).collect());
        for (id, code) in made {
            *code.shared.later.borrow_mut() = Some((unit.clone(), id));
        }
        Ok(code)
    }

    /// The code object of function `id` and of the functions it makes closures of.
    fn code(&self, id: FuncId, made: &mut BTreeMap<FuncId, Rc<Code>>, active: &mut Vec<FuncId>) -> Result<Rc<Code>, String> {
        if let Some(code) = made.get(&id) {
            return Ok(code.clone());
        }
        let prepared = self.prepared.borrow();
        let f = prepared.module.functions.get(id).ok_or("a closure of a missing function")?;
        if active.contains(&id) {
            return Err(format!("{} makes closures of itself", f.name));
        }
        active.push(id);
        let mut consts = Vec::new();
        for i in &f.code {
            if let Op::Closure { function, .. } = i.op {
                consts.push(Value::Obj(Code::object(&self.code(function, made, active)?)));
            }
        }
        active.pop();
        let code = self.target.code(f, consts);
        made.insert(id, code.clone());
        Ok(code)
    }

    /// Writes function `id`, which is written once.
    pub(crate) fn write(&self, id: FuncId) -> Result<Rc<Proto<Interp>>, String> {
        self.prepared.borrow_mut().ready(&self.target, id)?;
        let proto = self.prepared.borrow().function(&self.target, id, &|f| self.shell(f));
        self.prepared.borrow_mut().forget(id);
        let proto = proto?;
        crate::shared::keep_interpreted(&proto);
        Ok(Rc::new(proto))
    }

    /// What closures of function `id` refer to: the interpreter makes a function of its code object.
    fn shell(&self, id: FuncId) -> Option<Rc<Proto<Interp>>> {
        if let Some(p) = self.shells.borrow().get(&id) {
            return Some(p.clone());
        }
        let code = self.target.codes.borrow().get(&id)?.clone();
        let data = PyProto {
            code,
            pcmap: Box::new([]),
            inplace: Box::new([]),
            nlocals: 0,
            low: 0,
            hi_base: 0,
            cell_base: 0,
            ncells: 0,
            nconsts: 0,
            dead: Box::new([]),
            gen: false,
            ns_at: 0,
            twin: false,
            ir: true,
        };
        let p = Rc::new(self.prepared.borrow().shell(id, data).ok()?);
        self.shells.borrow_mut().insert(id, p.clone());
        Some(p)
    }
}

fn byte(r: Reg) -> Result<u8, String> {
    u8::try_from(r).map_err(|_| format!("register {r} does not fit an operand"))
}

fn label_error(e: impl std::fmt::Debug) -> String {
    format!("{e:?}")
}

/// The operator number of a bitwise operator, which the interpreter writes as an extension
/// instruction.
fn bitwise(op: Arith) -> Option<u8> {
    Some(match op {
        Arith::Shl => 7,
        Arith::Shr => 8,
        Arith::Or => 9,
        Arith::Xor => 10,
        Arith::And => 11,
        _ => return None,
    })
}

impl Bytecode {
    pub(super) fn new(infos: BTreeMap<FuncId, UnitInfo>, names: SharedNames) -> Self {
        Self { infos, codes: RefCell::new(BTreeMap::new()), names }
    }

    /// Whether the function is the body of a module, whose names live in the namespace it runs in.
    fn namespace(&self, f: &Function) -> bool { self.infos.get(&f.origin).is_some_and(|i| i.namespace) }

    /// The code object of `f`, without what only its bytecode tells.
    fn code(&self, f: &Function, consts: Vec<Value>) -> Rc<Code> {
        let info = self.infos.get(&f.origin).cloned().unwrap_or_default();
        Rc::new(Code {
            name: info.name,
            qualname: info.qualname,
            filename: info.filename,
            first_line: info.first_line,
            line_table: OnceCell::new(),
            consts,
            names: Vec::new(),
            varnames: info.varnames,
            cellvars: info.cellvars,
            freevars: info.freevars,
            argcount: info.argcount,
            posonly: info.posonly,
            kwonly: info.kwonly,
            flags: info.flags,
            cell_args: Vec::new(),
            doc: info.doc.map(|d| Value::str(&d)),
            pyobj: RefCell::new(WeakObj::new()),
            info: OnceCell::new(),
            shared: CodeSlot::default(),
        })
    }

    /// The line of each instruction of `f`, where lines start and what its blocks hold there, as
    /// written.
    fn lines(&self, f: &Function, placed: &Placed) -> (Vec<u32>, crate::bytecode::CodeInfo) {
        // The set-up before the first line of the body is on no line, so it fires no line event.
        let mut line = 0;
        let lines = f
            .code
            .iter()
            .map(|i| {
                if i.at.line != 0 {
                    line = i.at.line;
                }
                line
            })
            .collect::<Vec<u32>>();
        let held = self.infos.get(&f.origin).map(|i| &i.held[..]).unwrap_or_default();
        let mut targets = vec![false; f.code.len() + 1];
        for i in &f.code {
            let handler = match i.op { Op::Enter { handler, .. } => Some(handler), _ => None };
            for t in i.op.target().into_iter().chain(handler) {
                if let Some(slot) = targets.get_mut(t) { *slot = true; }
            }
        }
        let line_starts = lumen_common::lineno::line_starts(&lines, &targets);
        let blocks = crate::jump::ir_blocks(f, held, &line_starts, &placed.registers);
        (lines, crate::bytecode::CodeInfo { line_starts, targets, blocks })
    }
}

fn big(negative: bool, magnitude: &[u8]) -> Value {
    let words = magnitude
        .chunks(8)
        .map(|c| {
            let mut w = [0u8; 8];
            w[..c.len()].copy_from_slice(c);
            u64::from_le_bytes(w)
        })
        .collect();
    Value::big(BigInt::from_words(negative, words))
}

impl Target<Interp> for Bytecode {
    fn constant(&self, value: &Const) -> Result<Value, String> {
        Ok(match value {
            Const::Nil | Const::Null => Value::None,
            Const::Hole => Value::Unbound,
            Const::Bool(b) => Value::Bool(*b),
            Const::Int(n) => Value::Int(*n),
            Const::Num(n) => Value::Float(*n),
            Const::Text(t) if is_name(t) => Value::Obj(self.names.borrow_mut().get(t)),
            Const::Text(t) => Value::str(std::str::from_utf8(t).map_err(|e| e.to_string())?),
            Const::Bytes(b) => Value::bytes(b.clone()),
            Const::Big { negative, magnitude } => big(*negative, magnitude),
            Const::Tuple(items) => Value::tuple(items.iter().map(|c| self.constant(c)).collect::<Result<_, _>>()?),
            Const::FrozenSet(items) => {
                let items = items.iter().map(|c| self.constant(c)).collect::<Result<Vec<_>, _>>()?;
                crate::compile::frozenset(items).ok_or("a frozenset constant that cannot be made")?
            }
            Const::Native(id) => natives::service(*id).ok_or_else(|| format!("the interpreter has no service {id:?}"))?,
            other => return Err(format!("Python has no constant {other:?}")),
        })
    }

    fn small(&self, value: &Const) -> Option<i16> {
        match value {
            Const::Int(n) => i16::try_from(*n).ok(),
            _ => None,
        }
    }

    fn binds(&self, f: &Function) -> bool {
        let collects = crate::bytecode::CO_VARARGS | crate::bytecode::CO_VARKEYWORDS;
        self.infos.get(&f.origin).is_some_and(|i| i.kwonly != 0 || i.flags & collects != 0)
    }

    fn calls(&self, service: Intrinsic) -> bool {
        natives::serves(service)
    }

    fn data(&self, module: &Module, function: FuncId, placed: &Placed) -> PyProto {
        let f = &module.functions[function];
        let code = self.codes.borrow().get(&function).and_then(Weak::upgrade).expect("a code object for every function");
        let (lines, info) = self.lines(f, placed);
        let _ = code.line_table.set(lines);
        let _ = code.info.set(info);
        let words = placed.start.last().copied().unwrap_or(0);
        let mut pcmap = vec![0u32; words];
        for (i, span) in placed.start.windows(2).enumerate() {
            for slot in pcmap.iter_mut().take(span[1]).skip(span[0]) {
                *slot = i as u32;
            }
        }
        let mut inplace: Vec<u32> = f
            .code
            .iter()
            .enumerate()
            .filter(|(_, i)| matches!(i.op, Op::Binary { in_place: true, .. }))
            .filter_map(|(i, _)| placed.main.get(i).map(|&w| w as u32))
            .collect();
        inplace.sort_unstable();
        let nlocals = code.varnames.len() as u16;
        PyProto {
            code: Rc::downgrade(&code),
            pcmap: pcmap.into(),
            inplace: inplace.into(),
            nlocals,
            low: nlocals,
            hi_base: 0,
            cell_base: 0,
            ncells: 0,
            nconsts: 0,
            dead: Box::new([]),
            gen: f.traits.generator || f.traits.asynchronous,
            ns_at: f.captures,
            twin: false,
            ir: true,
        }
    }

    fn releases(&self) -> bool { true }

    fn takes(&self, f: &Function, op: &Op) -> bool {
        match op {
            Op::GetGlobal { optional: false, .. } | Op::SetGlobal { .. } => self.namespace(f),
            // The interpreter tells the values of an asynchronous generator from what it awaits by a wrapper.
            Op::Yield { .. } => f.traits.generator && f.traits.asynchronous,
            Op::Release { .. } => true,
            _ => false,
        }
    }

    fn operation(&self, function: &Function, op: &Op, out: &mut Out<'_, Interp>) -> Result<bool, String> {
        match op {
            Op::Release { src } => {
                out.ext(DISCARD, byte(*src)?, 0, 0);
            }
            Op::CheckSet { src, name: Const::Text(name) } => {
                let info = self.infos.get(&function.origin).ok_or("a function without names")?;
                let at = info.varnames.iter().position(|n| n.as_bytes() == &name[..]).ok_or("checks a variable without a name")?;
                let (a, b, c) = bound_operands(at, byte(*src)?);
                out.ext(CHECK_BOUND, a, b, c);
            }
            Op::GetGlobal { dst, name, optional: false } if self.namespace(function) => {
                let k = out.constant(name)?;
                out.ext(LOAD_NAME, byte(*dst)?, 0, 0);
                out.aux(k);
            }
            Op::SetGlobal { name, src } if self.namespace(function) => {
                let k = out.constant(name)?;
                let src = byte(*src)?;
                let take = u8::from(!out.kept(src));
                out.ext(STORE_NAME, src, take, 0);
                out.aux(k);
            }
            Op::GetGlobal { dst, name: Const::Text(name), optional: true } => {
                let name = std::str::from_utf8(name).map_err(|e| e.to_string())?;
                let value = natives::named(name).ok_or_else(|| format!("the interpreter has no service {name}"))?;
                let k = out.konst(value);
                out.load_k(byte(*dst)?, k);
            }
            Op::Compare { dst, op: lumen_vm::ir::Compare::Same, lhs, rhs } => {
                out.ext(IS, byte(*dst)?, byte(*lhs)?, byte(*rhs)?);
            }
            Op::Binary { dst, op, lhs, rhs, in_place } => {
                let Some(index) = bitwise(*op) else { return Ok(false) };
                let rhs = match rhs {
                    Operand::Reg(r) => byte(*r)?,
                    Operand::Const(c) => {
                        let t = out.temp()?;
                        let k = out.constant(c)?;
                        out.load_k(t, k);
                        t
                    }
                };
                let base = if *in_place { INPLACE_BASE } else { BIN_BASE };
                out.ext(base + index, byte(*dst)?, byte(*lhs)?, rhs);
            }
            Op::Invert { dst, src } => {
                out.ext(UNARY_INVERT, byte(*dst)?, byte(*src)?, 0);
            }
            Op::Contains { dst, item, on } => {
                out.ext(IN, byte(*dst)?, byte(*item)?, byte(*on)?);
            }
            Op::Iterate { dst, src, .. } => {
                out.ext(GET_ITER, byte(*dst)?, byte(*src)?, 0);
            }
            Op::IterateAsync { dst, src } => {
                out.ext(GET_AITER, byte(*dst)?, byte(*src)?, 0);
            }
            Op::Next { dst, iterator, has } => {
                out.ext(FOR_ITER, byte(*dst)?, byte(*iterator)?, 0);
                let at = out.pc();
                out.aux(0);
                out.abc(B::LoadBool, byte(*has)?, 1, 0);
                let skip = out.jump(B::Jump, 0);
                let exit = out.pc();
                out.set_word(at, exit as u32);
                out.abc(B::LoadBool, byte(*has)?, 0, 0);
                out.here(skip).map_err(label_error)?;
            }
            Op::CloseIterator { result: None, .. } => {}
            Op::Unpack { first, count, src, how } => {
                let rest = match how {
                    Spread::Exact => 0,
                    Spread::Rest(i) => *i as u32 + 1,
                    Spread::Pad | Spread::Items => return Err("Python never pads an unpacking".into()),
                };
                out.ext(UNPACK_FWD, byte(*first)?, byte(*src)?, byte(*count)?);
                out.aux(rest);
            }
            Op::GetSlice { dst, on, range } => {
                out.ext(SLICE_GET, byte(*dst)?, byte(*on)?, byte(range[0])?);
            }
            Op::SetSlice { on, range, src } => {
                out.ext(SLICE_SET, byte(*on)?, byte(*src)?, byte(range[0])?);
            }
            Op::Delete { on, key, existed } => {
                out.ext(DEL_SUBSCR, byte(*on)?, byte(*key)?, 0);
                out.abc(B::LoadBool, byte(*existed)?, 1, 0);
            }
            Op::Format { dst, src, quoted, spec } => {
                let t = out.temp()?;
                out.abc(B::Move, t, byte(*src)?, 0);
                let spec_reg = match spec {
                    Some(s) => {
                        let u = out.temp()?;
                        out.abc(B::Move, u, byte(*s)?, 0);
                        1
                    }
                    None => 0,
                };
                out.ext(FORMAT, t, if *quoted { 2 } else { 0 }, spec_reg);
                out.abc(B::Move, byte(*dst)?, t, 0);
            }
            Op::New { dst, kind, items } => {
                let (code, count) = match *kind {
                    abi::MAP => (BUILD_MAP, items.len() / 2),
                    abi::SET => (BUILD_SET, items.len()),
                    abi::LIST => (BUILD_LIST, items.len()),
                    abi::TUPLE => (BUILD_TUPLE, items.len()),
                    _ => return Ok(false),
                };
                if items.windows(2).any(|w| w[0] + 1 != w[1]) { return Err("items are not in consecutive registers".into()); }
                let first = items.first().map_or(Ok(0), |&r| byte(r))?;
                let dst = byte(*dst)?;
                // The items move into the container, as CPython's stack does, unless a value that
                // is read later shares a register with them.
                let shared = (first..first.saturating_add(byte(items.len())?)).any(|p| p != dst && out.kept(p));
                if first == dst && !shared {
                    out.ext(code, dst, byte(count)?, 0);
                } else {
                    let from = first.checked_add(1).ok_or("items past the last register")?;
                    out.ext(code, dst, byte(count)?, from);
                    for p in first..first.saturating_add(byte(items.len())?) {
                        if p != dst && !out.kept(p) {
                            out.abc(B::LoadNil, p, 0, 0);
                        }
                    }
                }
            }
            Op::Append { to, items } => {
                for item in &items.regs {
                    out.ext(LIST_APPEND, byte(*to)?, byte(*item)?, 0);
                }
            }
            Op::Extend { to, from } => {
                out.ext(LIST_EXTEND, byte(*to)?, byte(*from)?, 0);
            }
            Op::CallList { dst, callee, receiver: None, parts, names } => {
                let [Part::All(list)] = &parts[..] else { return Ok(false) };
                let t = out.temp()?;
                let u = out.temp()?;
                out.abc(B::Move, t, byte(*callee)?, 0);
                out.abc(B::Move, u, byte(*list)?, 0);
                if let Some(n) = names {
                    let w = out.temp()?;
                    out.abc(B::Move, w, byte(*n)?, 0);
                }
                out.ext(CALL_EX, t, u8::from(names.is_some()), 0);
                out.abc(B::Move, byte(*dst)?, t, 0);
            }
            Op::InstanceOf { dst, src, class } => {
                out.ext(CHECK_EXC, byte(*dst)?, byte(*src)?, byte(*class)?);
            }
            Op::Throw { value, keeps_frames: false } => {
                out.ext(RAISE, byte(*value)?, 1, 0);
            }
            Op::Throw { value, keeps_frames: true } => {
                out.ext(RERAISE, byte(*value)?, 0, 0);
            }
            Op::Fail { code } => {
                let f = natives::named("__fail").ok_or("the interpreter has no failure service")?;
                let t = out.temp()?;
                let k = out.konst(f);
                out.load_k(t, k);
                out.operand(&Operand::Const(Const::Int(i64::from(*code))))?;
                out.abc(B::Call, t, 2, 1);
            }
            Op::Yield { values, results } if values.regs.len() == 1 && !values.open => {
                let v = byte(values.regs[0])?;
                match results {
                    Results::To { first, count: 1 } if byte(*first)? == v => {
                        out.ext(ASYNC_GEN_WRAP, v, v, 0);
                        out.abc(B::Yield, v, 2, 2);
                    }
                    Results::To { count: 0, .. } => {
                        let t = out.temp()?;
                        out.ext(ASYNC_GEN_WRAP, t, v, 0);
                        out.abc(B::Yield, t, 2, 1);
                    }
                    _ => return Err("an asynchronous generator yields where it resumes from elsewhere".into()),
                }
            }
            Op::Await { dst, src } => delegate(out, *dst, *src, GET_AWAITABLE, None)?,
            Op::Delegate { dst, src } => delegate(out, *dst, *src, GET_YIELD_FROM_ITER, None)?,
            Op::NextAsync { dst, iterator, has } => {
                let next = out.temp()?;
                out.ext(GET_ANEXT, next, byte(*iterator)?, 0);
                delegate(out, *dst, next as Reg, GET_AWAITABLE, Some(byte(*has)?))?;
            }
            // `async for` leaves an iterator it stops early as it is.
            Op::CloseAsync { .. } => {}
            _ => {
                let _ = function;
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// `dst` is what the awaitable or iterator `src` finishes with, after everything it yields has gone
/// to the caller. With `has`, StopAsyncIteration ends it too, and `has` says whether a value arrived.
fn delegate(out: &mut Out<'_, Interp>, dst: Reg, src: Reg, prepare: u8, has: Option<u8>) -> Result<(), String> {
    let t = out.temp()?;
    let u = out.temp()?;
    out.ext(prepare, t, byte(src)?, 0);
    let none = out.konst(Value::None);
    out.load_k(u, none);
    let start = out.ext(YIELD_FROM, t, u, has.map_or(0, |h| h + 1));
    let at = out.pc();
    out.aux(0);
    out.jump_to(B::JumpBack, 0, None, start).map_err(label_error)?;
    let exit = out.pc();
    out.set_word(at, exit as u32);
    out.abc(B::Move, byte(dst)?, t, 0);
    Ok(())
}
