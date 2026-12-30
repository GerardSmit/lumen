//! What the shared encoder ([`lumen_vm::ir::encode`]) asks of Luau to write a module as bytecode.
use std::collections::BTreeMap;

use lumen_vm::aot_abi::dynamic as abi;
use lumen_vm::ir::encode::{Out, Placed, Target};
use lumen_vm::ir::{Const, FuncId, Function, Intrinsic, Module, Op, Reg};

use crate::compile::{ClassShape, CompileTarget};
use crate::extops;
use crate::lang::ProtoInfo;
use crate::runtime::Runtime;
use crate::value::Value;

/// The data of the functions of a module, by the number the frontend gave them.
pub(super) struct Bytecode {
    pub(super) infos: BTreeMap<FuncId, ProtoInfo>,
}

fn byte(r: Reg) -> Result<u8, String> {
    u8::try_from(r).map_err(|_| format!("register {r} does not fit an operand"))
}

impl Target<Runtime> for Bytecode {
    fn constant(&self, value: &Const) -> Result<Value, String> {
        Ok(match value {
            Const::Nil => Value::Nil,
            Const::Bool(b) => Value::Bool(*b),
            Const::Num(n) => Value::Num(*n),
            Const::Text(t) => Runtime::str_const(t),
            other => return Err(format!("Luau has no constant {other:?}")),
        })
    }

    fn small(&self, value: &Const) -> Option<i16> {
        let Const::Num(n) = value else { return None };
        let small = *n as i16;
        (f64::from(small).to_bits() == n.to_bits()).then_some(small)
    }

    fn one_number(&self) -> bool { true }

    // 128 MB, for 4,000 values that are all alive at once.
    fn pairs(&self) -> usize { 1 << 23 }

    fn data(&self, module: &Module, function: FuncId, _: &Placed) -> ProtoInfo {
        self.infos[&module.functions[function].origin].clone()
    }

    fn operation(&self, _: &Function, op: &Op, out: &mut Out<'_, Runtime>) -> Result<bool, String> {
        match op {
            Op::NewSized { dst, kind: abi::MAP, items, keys } => {
                out.ext(extops::NEW_TABLE, byte(*dst)?, 0, 0);
                out.aux(extops::table_sizes(*items as usize, *keys as usize));
            }
            Op::New { dst, kind: abi::MAP, items }
                if !items.is_empty() && items.len() % 2 == 0 && !items.contains(dst) && items.windows(2).all(|w| w[1] == w[0] + 1) =>
            {
                let k = out.konst(crate::obj::new_table(crate::table::Table::default()));
                out.ext(extops::NEW_FIELDS, byte(*dst)?, byte(items[0])?, byte(items.len() / 2)?);
                out.aux(k);
            }
            Op::New { dst, kind: abi::MAP, items } if items.len() % 2 == 0 && !items.contains(dst) => {
                out.ext(extops::NEW_TABLE, byte(*dst)?, 0, 0);
                out.aux(extops::table_sizes(0, items.len() / 2));
                for pair in items.chunks(2) {
                    out.abc(lumen_vm::bytecode::Op::SetIndex, byte(pair[1])?, byte(*dst)?, byte(pair[0])?);
                }
            }
            Op::GetPath { dst, names } => {
                // The first constant holds the value once the chunk is loaded.
                let run: Vec<Const> = std::iter::once(Const::Nil).chain(names.iter().cloned()).collect();
                let k = out.constants(&run)?;
                out.ext(extops::GET_IMPORT, byte(*dst)?, 0, byte(names.len())?);
                out.aux(k);
            }
            Op::GetHostField { dst, on, name, class } => {
                let k = out.constant(name)?;
                out.ext(extops::GET_UDATA_FIELD, byte(*dst)?, byte(*on)?, byte(*class as Reg)?);
                out.aux(k);
            }
            Op::Reached => { out.ext(extops::COVERAGE, 0, 0, 0); }
            Op::NewClass { dst, name: Const::Text(name), bases, members: Some(m) } => {
                fn texts(names: &[Const]) -> Vec<&[u8]> { names.iter().filter_map(|n| match n { Const::Text(t) => Some(&t[..]), _ => None }).collect() }
                let mut methods = texts(&m.methods);
                if !methods.contains(&&b"__init"[..]) { methods.push(b"__init"); }
                let shape = ClassShape { name, props: texts(&m.fields), private_props: m.private_fields, methods, private_methods: m.private_methods };
                let k = out.konst(Runtime::class_const(&shape));
                let base = bases.first().map_or(Ok(extops::NO_SUPER), |&r| byte(r))?;
                out.ext(extops::NEW_CLASS, byte(*dst)?, base, if m.open { extops::CLASS_OPEN } else { 0 });
                out.aux(k);
            }
            Op::Define { on, key, src, .. } => {
                out.ext(extops::DEFINE, byte(*on)?, byte(*key)?, byte(*src)?);
            }
            Op::SetPrivate { on, member, src, .. } if member.shared => {
                out.ext(extops::CLASS_METHOD, byte(*on)?, extops::VIS_PRIVATE, byte(*src)?);
                out.aux(member.index);
            }
            Op::SetPrivate { on, class, member, src } => {
                out.ext(extops::SET_PRIVATE, byte(*src)?, byte(*on)?, byte(*class)?);
                out.aux(member.index);
            }
            Op::GetPrivate { dst, on, class, member } => {
                out.ext(extops::GET_PRIVATE, byte(*dst)?, byte(*on)?, byte(*class)?);
                out.aux(member.index | if member.shared { extops::PRIVATE_STATIC } else { 0 });
            }
            Op::SetRun { on, at, items } => {
                let first = match items.regs.first() {
                    Some(&r) => byte(r)?,
                    None => out.open().ok_or("open values without a place")?,
                };
                let count = if items.open { 0 } else { byte(items.regs.len() + 1)? };
                out.ext(extops::SET_LIST, byte(*on)?, first, count);
                out.aux(*at);
            }
            Op::Library { dst, id: Intrinsic::ToText, args } if args.len() == 1 => {
                out.ext(extops::TO_STRING, byte(*dst)?, byte(args[0])?, 0);
            }
            Op::Library { dst, id: Intrinsic::Globals, args } if args.is_empty() => {
                out.ext(extops::GET_ENV, byte(*dst)?, 0, 0);
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}
