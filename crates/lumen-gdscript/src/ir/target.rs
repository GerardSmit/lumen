//! What the shared encoder ([`lumen_vm::ir::encode`]) asks of GDScript to write a module as
//! bytecode for the interpreter: constants, the data every function keeps, and the operations that
//! have an extension instruction.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use lumen_vm::aot_abi::dynamic as abi;
use lumen_vm::bytecode::Op as B;
use lumen_vm::heap::Gc;
use lumen_vm::ir::encode::{Out, Placed, Target};
use lumen_vm::ir::{Arith, Compare, Const, FuncId, Function, Intrinsic, Module, Op, Over, Reg, Type};

use super::FnInfo;
use crate::compile::GdProto;
use crate::lang::ext;
use crate::obj::Obj;
use crate::runtime::Runtime;
use crate::types::TypeSpec;
use crate::value::{vt, Value};

/// The number `ext::BIN` takes for `x in y`.
const IN: u32 = 17;

/// Everything the interpreter keeps of a function beyond its instructions, as the frontend knows it.
pub(super) struct Bytecode {
    /// The path errors show.
    pub path: Rc<str>,
    /// The constants the runtime made itself: instances of its value types.
    pub instances: Vec<(Const, Value)>,
    /// The runtime's own function or class behind each service that is an ordinary call.
    pub services: Vec<(Intrinsic, Value)>,
    /// The class object of each layout.
    pub layouts: Vec<Gc<Obj>>,
    /// The class of each native the lowering named, in its order.
    pub natives: Vec<Option<Gc<Obj>>>,
    pub infos: BTreeMap<FuncId, FnInfo>,
    /// The declared result of the functions that have one; the others return anything.
    pub results: BTreeMap<FuncId, TypeSpec>,
    /// The types the checks of each function refer to, by the number the frontend gave it.
    pub types: RefCell<BTreeMap<FuncId, Vec<TypeSpec>>>,
}

fn byte(r: Reg) -> Result<u8, String> {
    u8::try_from(r).map_err(|_| format!("register {r} does not fit an operand"))
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// The operator number `ext::BIN` takes.
fn operator(op: Arith) -> Result<u32, String> {
    Ok(match op {
        Arith::Shl => 6,
        Arith::Shr => 7,
        Arith::And => 8,
        Arith::Or => 9,
        Arith::Xor => 10,
        other => return Err(format!("GDScript has no operator {other:?}")),
    })
}

impl Bytecode {
    fn type_index(&self, function: &Function, ty: TypeSpec) -> u32 {
        let mut all = self.types.borrow_mut();
        let list = all.entry(function.origin).or_default();
        let at = list.iter().position(|t| *t == ty).unwrap_or_else(|| {
            list.push(ty);
            list.len() - 1
        });
        at as u32
    }

    /// `COERCE` of `reg` to `ty` in place.
    fn coerce(&self, function: &Function, reg: u8, ty: TypeSpec, out: &mut Out<'_, Runtime>) {
        let k = self.type_index(function, ty);
        out.ext(ext::COERCE, reg, 0, 0);
        out.aux(k);
    }

    /// Registers that follow each other, as an instruction that takes a run needs them.
    fn run(regs: &[Reg]) -> Result<u8, String> {
        if regs.windows(2).any(|w| w[1] != w[0] + 1) {
            return Err("the items of a collection are not in consecutive registers".into());
        }
        regs.first().map_or(Ok(0), |&r| byte(r))
    }

    fn library(&self, dst: Reg, id: Intrinsic, args: &[Reg], out: &mut Out<'_, Runtime>) -> Result<bool, String> {
        let (d, first) = (byte(dst)?, args.first().map(|&r| byte(r)).transpose()?.unwrap_or(0));
        match id {
            Intrinsic::ToInteger => {
                out.ext(ext::CONV, d, first, 1);
            }
            Intrinsic::ToNumber => {
                out.ext(ext::CONV, d, first, 0);
            }
            Intrinsic::TypeCode => {
                out.ext(ext::TYPE_CODE, d, first, 0);
            }
            Intrinsic::TypeLabel => {
                Self::run(args)?;
                out.ext(ext::TYPE_LABEL, d, first, 0);
            }
            Intrinsic::Bind if args.len() == 1 => {
                out.ext(ext::CALLABLE, d, first, 0);
            }
            Intrinsic::Bind => {
                let [f, this] = args else { return Err("a bound function takes the function and its receiver".into()) };
                out.ext(ext::BIND, d, byte(*f)?, byte(*this)?);
            }
            Intrinsic::Assert => {
                let cond = byte(*args.first().ok_or("an assertion without a condition")?)?;
                let message = match args.get(1) {
                    Some(&m) => byte(m)?,
                    None => {
                        let t = out.temp()?;
                        out.abc(B::LoadNil, t, 0, 0);
                        t
                    }
                };
                out.ext(ext::ASSERT, cond, message, 0);
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}

impl Target<Runtime> for Bytecode {
    fn constant(&self, value: &Const) -> Result<Value, String> {
        Ok(match value {
            Const::Nil | Const::Null => Value::Nil,
            Const::Bool(b) => Value::Bool(*b),
            Const::Int(i) => Value::Int(*i),
            Const::Num(n) => Value::Float(*n),
            Const::Text(t) => Value::string(text(t)),
            Const::Symbol(t) => Value::name(&text(t)),
            Const::Native(id) => self.services.iter().find(|(s, _)| s == id).map(|(_, v)| v.clone()).ok_or_else(|| format!("the interpreter has no function for {id:?}"))?,
            Const::Value(_) => self.instances.iter().find(|(c, _)| c == value).map(|(_, v)| v.clone()).ok_or_else(|| format!("the interpreter did not make {value:?}"))?,
            other => return Err(format!("GDScript has no constant {other:?}")),
        })
    }

    fn small(&self, value: &Const) -> Option<i16> {
        match value {
            Const::Int(n) => i16::try_from(*n).ok(),
            _ => None,
        }
    }

    fn calls(&self, service: Intrinsic) -> bool {
        self.services.iter().any(|(s, _)| *s == service)
    }

    fn binds(&self, function: &Function) -> bool {
        self.infos.get(&function.origin).is_some_and(|i| i.rest || i.required < i.nuser)
    }

    fn compares(&self, op: Compare) -> bool {
        !matches!(op, Compare::Same | Compare::Strict)
    }

    fn data(&self, module: &Module, function: FuncId, placed: &Placed) -> GdProto {
        let f = &module.functions[function];
        let info = self.infos.get(&f.origin).cloned().unwrap_or(FnInfo { nuser: 0, required: 0, rest: false, coroutine: false, is_static: false });
        let locals = f
            .locals
            .iter()
            .filter_map(|l| {
                let reg = placed.registers.get(l.reg).copied().flatten().and_then(|r| u8::try_from(r).ok())?;
                Some((reg, Rc::from(&*l.name)))
            })
            .collect();
        GdProto {
            path: self.path.clone(),
            func: f.name.as_str().into(),
            types: self.types.borrow().get(&f.origin).cloned().unwrap_or_default(),
            nuser: info.nuser,
            required: info.required,
            rest: info.rest,
            coroutine: info.coroutine,
            is_static: info.is_static,
            ret: self.results.get(&f.origin).cloned().unwrap_or(TypeSpec::Variant),
            locals,
            catch: placed.frame_handler,
        }
    }

    fn operation(&self, function: &Function, op: &Op, out: &mut Out<'_, Runtime>) -> Result<bool, String> {
        match op {
            Op::Binary { dst, op: arith, lhs, rhs, .. } => {
                let rhs = out.operand(rhs)?;
                out.ext(ext::BIN, byte(*dst)?, byte(*lhs)?, rhs);
                out.aux(operator(*arith)?);
            }
            Op::Contains { dst, item, on } => {
                out.ext(ext::BIN, byte(*dst)?, byte(*item)?, byte(*on)?);
                out.aux(IN);
            }
            Op::Invert { dst, src } => {
                out.ext(ext::UNOP, byte(*dst)?, byte(*src)?, 1);
            }
            Op::Compare { dst, op: Compare::Strict, lhs, rhs } => {
                out.ext(ext::MATCH, byte(*dst)?, byte(*lhs)?, byte(*rhs)?);
            }
            Op::Convert { dst, src, to, .. } if *to & super::CLASS_CONVERSION != 0 => {
                let at = (*to & !super::CLASS_CONVERSION) as usize;
                let class = self.natives.get(at).cloned().flatten().ok_or("a check against a native class the runtime does not have")?;
                let (d, s) = (byte(*dst)?, byte(*src)?);
                if d != s {
                    out.abc(B::Move, d, s, 0);
                }
                self.coerce(function, d, TypeSpec::Object(class), out);
            }
            Op::Convert { dst, src, to, .. } => {
                let ty = match *to {
                    abi::INT => vt::INT,
                    abi::NUM => vt::FLOAT,
                    abi::BOOL => vt::BOOL,
                    other if other & super::TYPED_CONVERSION != 0 => i64::from(other & !super::TYPED_CONVERSION),
                    other => return Err(format!("GDScript converts to no type {other}")),
                };
                let (d, s) = (byte(*dst)?, byte(*src)?);
                if d != s {
                    out.abc(B::Move, d, s, 0);
                }
                self.coerce(function, d, TypeSpec::Builtin(ty), out);
            }
            Op::Typed { reg, ty: Type::Object(layout), proven: false } => {
                let class = self.layouts.get(*layout).ok_or("a layout without a class")?;
                self.coerce(function, byte(*reg)?, TypeSpec::Object(class.clone()), out);
            }
            Op::CopyValue { dst, src } => {
                out.ext(ext::COPYVALUE, byte(*dst)?, byte(*src)?, 0);
            }
            Op::InstanceOf { dst, src, class } => {
                out.ext(ext::INSTANCEOF, byte(*dst)?, byte(*src)?, byte(*class)?);
            }
            Op::New { dst, kind: abi::LIST, items } => {
                let first = Self::run(items)?;
                out.ext(ext::NEWARRAY, byte(*dst)?, first, 0);
                out.aux(items.len() as u32);
            }
            Op::New { dst, kind: abi::MAP, items } => {
                if items.len() % 2 != 0 {
                    return Err("a map of keys and values that do not pair up".into());
                }
                let first = Self::run(items)?;
                out.ext(ext::NEWDICT, byte(*dst)?, first, 0);
                out.aux((items.len() / 2) as u32);
            }
            Op::Await { dst, src } => {
                out.ext(ext::AWAIT, byte(*dst)?, byte(*src)?, 0);
            }
            Op::Iterate { dst, src, over: Over::Default } => {
                out.ext(ext::ITER_NEW, byte(*dst)?, byte(*src)?, 0);
            }
            Op::Next { dst, iterator, has } => {
                out.ext(ext::ITER_NEXT, byte(*dst)?, byte(*iterator)?, byte(*has)?);
            }
            Op::GetParent { dst, receiver, after, name } => {
                let k = out.constant(name)?;
                out.ext(ext::PARENT, byte(*dst)?, byte(*receiver)?, byte(*after)?);
                out.aux(k);
            }
            Op::BranchNil { test, when, empty, to } => {
                out.ext(ext::JNIL, byte(*test)?, u8::from(*when), u8::from(*empty));
                let pc = out.pc();
                out.aux(0);
                out.refer(pc, *to, |_, _, place| place as u32);
            }
            Op::Library { dst, id, args } => return self.library(*dst, *id, args, out),
            _ => return Ok(false),
        }
        Ok(true)
    }
}
