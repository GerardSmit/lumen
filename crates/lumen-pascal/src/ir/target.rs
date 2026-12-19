//! What the shared encoder ([`lumen_vm::ir::encode`]) asks of Pascal to write a module as
//! bytecode: constants, the data of a function and the operations that have an instruction of the
//! language. Names the program reads as globals reach its own slots and the host functions of the
//! runtime.

use std::collections::BTreeMap;
use std::rc::Rc;

use lumen_vm::aot_abi::dynamic as abi;
use lumen_vm::bytecode::Op as B;
use lumen_vm::ir::encode::{Out, Placed, Target};
use lumen_vm::ir::{Arith, Compare, Const, FuncId, Function, Intrinsic, Module, Op, Operand, Reg};

use crate::extops::{self as ex, Bits, Conv};
use crate::lang::PasProto;
use crate::ops;
use crate::runtime::Runtime;
use crate::value::Value;

use super::library::LIB_PREFIX;
use super::{CLASS, GLOBALS, HOST_CLASS_PREFIX};

/// The name of a script procedure is this and the number of its global slot.
pub(super) const PROC_PREFIX: &str = "pas.p.";
/// The host function that `Max` of two integers is.
pub(super) const INTEGER_MAX: &str = "!maxint";

pub(super) struct Bytecode {
    /// The host functions of the program, by the key of their library name.
    natives: BTreeMap<String, Value>,
    /// What the list of global variables is: a container that indexes the slots of the runtime.
    globals: Value,
}

impl Bytecode {
    pub(super) fn new(natives: BTreeMap<String, Value>) -> Self {
        Bytecode { natives, globals: ops::globals_container() }
    }

    fn native(&self, id: &Intrinsic) -> Result<Value, String> {
        match id {
            Intrinsic::Max => self.natives.get(INTEGER_MAX).cloned().ok_or_else(|| format!("the runtime has no {INTEGER_MAX}")),
            other => Err(format!("{other:?} is no function of the runtime")),
        }
    }

    /// `dst` gets what the program calls `name`.
    fn name(&self, dst: u8, name: &Const, out: &mut Out<'_, Runtime>) -> Result<(), String> {
        let Const::Text(bytes) = name else { return Err(format!("{name:?} is no name of a program")) };
        let text = std::str::from_utf8(bytes).map_err(|_| "a name that is not UTF-8".to_string())?;
        if text == GLOBALS {
            let k = out.konst(self.globals.clone());
            out.load_k(dst, k);
        } else if text == CLASS {
            out.abc(B::LoadNil, dst, 0, 0);
        } else if let Some(slot) = text.strip_prefix(PROC_PREFIX).and_then(|n| n.parse::<u32>().ok()) {
            out.ext(ex::LDGLOB, dst, 0, 0);
            out.aux(slot);
        } else if let Some(class) = text.strip_prefix(HOST_CLASS_PREFIX) {
            let k = out.konst(Value::str(class));
            out.load_k(dst, k);
        } else if let Some(key) = text.strip_prefix(LIB_PREFIX) {
            match self.natives.get(key) {
                Some(f) => {
                    let k = out.konst(f.clone());
                    out.load_k(dst, k);
                }
                None => {
                    out.abc(B::LoadNil, dst, 0, 0);
                }
            }
        } else {
            return Err(format!("the program has no global {text}"));
        }
        Ok(())
    }
}

fn byte(r: Reg) -> Result<u8, String> {
    u8::try_from(r).map_err(|_| format!("register {r} does not fit an operand"))
}

/// The first register of values that the instruction takes behind each other, and how many.
fn run(regs: &[Reg]) -> Result<(u8, u8), String> {
    if regs.windows(2).any(|w| w[0] + 1 != w[1]) {
        return Err("operands are not in consecutive registers".into());
    }
    let count = u8::try_from(regs.len()).map_err(|_| format!("{} values do not fit one instruction", regs.len()))?;
    Ok((regs.first().map_or(Ok(0), |&r| byte(r))?, count))
}

/// The word of a branch to an instruction: the place of the instruction.
fn place(_: u32, _: usize, place: usize) -> u32 {
    place as u32
}

/// A word after the instruction that continues at instruction `to`.
fn branch(out: &mut Out<'_, Runtime>, to: usize) {
    let pc = out.pc();
    out.aux(0);
    out.refer(pc, to, place);
}

fn bits_of(op: &Arith) -> Option<Bits> {
    Some(match op {
        Arith::And => Bits::And,
        Arith::Or => Bits::Or,
        Arith::Xor => Bits::Xor,
        Arith::Shl => Bits::Shl,
        Arith::UShr => Bits::Shr,
        _ => return None,
    })
}

impl Target<Runtime> for Bytecode {
    fn constant(&self, value: &Const) -> Result<Value, String> {
        Ok(match value {
            Const::Nil | Const::Hole => Value::Nil,
            Const::Null => Value::Null,
            Const::Bool(b) => Value::Bool(*b),
            Const::Int(n) => Value::Int(*n),
            Const::Int32(n) => Value::Int(i64::from(*n)),
            Const::Num(x) => Value::Float(*x),
            Const::Float32(x) => Value::Float(f64::from(*x)),
            Const::Text(t) => Value::str(std::str::from_utf8(t).map_err(|_| "text that is not UTF-8".to_string())?),
            Const::Native(id) => self.native(id)?,
            other => return Err(format!("Pascal has no constant {other:?}")),
        })
    }

    fn small(&self, value: &Const) -> Option<i16> {
        match value {
            Const::Int(n) => i16::try_from(*n).ok(),
            Const::Int32(n) => i16::try_from(*n).ok(),
            _ => None,
        }
    }

    fn calls(&self, id: Intrinsic) -> bool {
        matches!(id, Intrinsic::Max)
    }

    fn data(&self, module: &Module, function: FuncId, placed: &Placed) -> PasProto {
        let f = &module.functions[function];
        let name: Rc<str> = if module.init.contains(&function) { "".into() } else { f.name.as_str().into() };
        let mut cols: Vec<(u32, u32)> = Vec::new();
        for (i, inst) in f.code.iter().enumerate() {
            let col = u32::from(inst.at.column);
            if cols.last().is_none_or(|c| c.1 != col) {
                cols.push((placed.start[i] as u32, col));
            }
        }
        PasProto { name, cols }
    }

    fn operation(&self, _: &Function, op: &Op, out: &mut Out<'_, Runtime>) -> Result<bool, String> {
        match op {
            Op::Typed { proven: false, .. } => {}
            Op::GetGlobal { dst, name, optional: true } => self.name(byte(*dst)?, name, out)?,
            Op::Binary { dst, op, lhs, rhs, .. } => {
                let Some(bits) = bits_of(op) else { return Ok(false) };
                let (d, l) = (byte(*dst)?, byte(*lhs)?);
                match rhs {
                    Operand::Reg(r) => {
                        out.ext(ex::BITS, d, l, byte(*r)?);
                        out.aux(bits as u32);
                    }
                    Operand::Const(c) => {
                        let k = out.constant(c)?;
                        out.ext(ex::BITSK, d, l, bits as u8);
                        out.aux(k);
                    }
                }
            }
            Op::Invert { dst, src } => {
                out.ext(ex::NOT, byte(*dst)?, byte(*src)?, 0);
            }
            Op::Convert { dst, src, to, .. } => {
                let conv = match *to {
                    abi::INT => Conv::I64,
                    abi::INT32 => Conv::I32,
                    abi::NUM => Conv::F64,
                    abi::FLOAT32 => Conv::F32,
                    abi::BOOL => Conv::Bool,
                    other => return Err(format!("no conversion to {other}")),
                };
                out.ext(ex::CONV, byte(*dst)?, byte(*src)?, conv as u8);
            }
            Op::Format { dst, src, quoted: false, spec: None } => {
                out.ext(ex::CONV, byte(*dst)?, byte(*src)?, Conv::Str as u8);
            }
            Op::Contains { dst, item, on } => {
                out.ext(ex::IN, byte(*dst)?, byte(*item)?, byte(*on)?);
            }
            Op::GetSlice { dst, on, range } => {
                run(range)?;
                out.ext(ex::SLICE, byte(*dst)?, byte(*on)?, byte(range[0])?);
            }
            Op::New { dst, kind, items } => {
                let code = match *kind {
                    abi::LIST => ex::MKARR,
                    abi::VALUE => ex::MKSTATIC,
                    abi::SET => ex::SETOF,
                    other => return Err(format!("Pascal has no container of kind {other}")),
                };
                let (first, count) = run(items)?;
                out.ext(code, byte(*dst)?, first, count);
                out.reserve(first.checked_add(count).ok_or("values past the last register")?);
            }
            Op::NewRepeated { dst, kind: abi::LIST | abi::VALUE, count, fill } => {
                out.ext(ex::FILLED, byte(*dst)?, byte(*count)?, byte(*fill)?);
            }
            Op::Append { to, items } if !items.open => {
                let (first, count) = run(&items.regs)?;
                out.ext(ex::APPEND, byte(*to)?, first, count);
                out.reserve(first.checked_add(count).ok_or("values past the last register")?);
            }
            Op::UseLayout { class, .. } => {
                out.ext(ex::TORECORD, byte(*class)?, 0, 0);
                out.changes(byte(*class)?);
            }
            Op::CopyValue { dst, src } => {
                out.ext(ex::COPY, byte(*dst)?, byte(*src)?, 0);
            }
            Op::Construct { dst, args, .. } if args.len() == 1 => {
                out.ext(ex::NEWEXC, byte(*dst)?, byte(args[0])?, 0);
            }
            Op::InstanceOf { dst, src, class } => {
                out.ext(ex::ISOF, byte(*dst)?, byte(*src)?, byte(*class)?);
            }
            Op::Throw { value, .. } => {
                out.ext(ex::THROW, byte(*value)?, 0, 0);
            }
            Op::Compare { dst, op: Compare::Same, lhs, rhs } => {
                out.ext(ex::SAME, byte(*dst)?, byte(*lhs)?, byte(*rhs)?);
            }
            Op::BranchCompare { op: Compare::Same, lhs, rhs, when, to } => {
                out.ext(ex::BRSAME, byte(*lhs)?, byte(*rhs)?, u8::from(*when));
                branch(out, *to);
            }
            Op::BranchNil { test, when, empty, to } => {
                out.ext(ex::BRNIL, byte(*test)?, u8::from(*when) | if *empty { 2 } else { 0 }, 0);
                branch(out, *to);
            }
            Op::Library { dst, id, args } => return library(out, byte(*dst)?, id, args),
            _ => return Ok(false),
        }
        Ok(true)
    }
}

/// A service of the runtime that has an instruction of its own.
fn library(out: &mut Out<'_, Runtime>, dst: u8, id: &Intrinsic, args: &[Reg]) -> Result<bool, String> {
    let arg = |n: usize| args.get(n).copied().ok_or_else(|| format!("{id:?} needs {} operands", n + 1)).and_then(byte);
    match id {
        Intrinsic::SetUnion | Intrinsic::SetDifference | Intrinsic::SetIntersection => {
            out.ext(ex::SETOP, dst, arg(0)?, arg(1)?);
            out.aux(match id {
                Intrinsic::SetUnion => 0,
                Intrinsic::SetDifference => 1,
                _ => 2,
            });
        }
        Intrinsic::Range => {
            out.ext(ex::RANGE, dst, arg(0)?, arg(1)?);
        }
        Intrinsic::SetFrom => {
            out.ext(ex::SETFROM, dst, arg(0)?, 0);
        }
        Intrinsic::TextCharAt => {
            out.abc(B::GetIndex, dst, arg(0)?, arg(1)?);
        }
        Intrinsic::TextUnitAt => {
            out.ext(ex::UNITAT, dst, arg(0)?, arg(1)?);
        }
        Intrinsic::TextFromUnits if args.len() == 1 => {
            out.ext(ex::CONV, dst, arg(0)?, Conv::Char as u8);
        }
        Intrinsic::TextFromUnits => {
            let (first, count) = run(args)?;
            out.ext(ex::UNITS, dst, first, count);
            out.reserve(first.checked_add(count).ok_or("values past the last register")?);
        }
        Intrinsic::TextRepeat => {
            out.ext(ex::REPEAT, dst, arg(0)?, arg(1)?);
        }
        Intrinsic::ListResize => {
            out.ext(ex::RESIZE, arg(0)?, arg(1)?, arg(2)?);
        }
        Intrinsic::RoundAway => {
            out.ext(ex::ROUND, dst, arg(0)?, 0);
        }
        _ => return Ok(false),
    }
    Ok(true)
}
