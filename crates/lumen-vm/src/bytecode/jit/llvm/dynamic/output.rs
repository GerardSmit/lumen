//! Eliminate the managed context when the complete effects of all initializers
//! are writes of known bytes. Only resolved IR intrinsics can qualify. Never
//! infer a callee from a source name, or run user code during compilation.
use crate::ir::{self, Const, Global, Intrinsic, Op, Results};
use lumen_codegen::{Function, FunctionBuilder, Signature, Type};
use lumen_llvm::{Import, Module};
use std::collections::BTreeMap;

type Write = (u32, Vec<u8>);

#[derive(Clone, Copy)]
enum Known<'a> {
    Text(&'a [u8]),
    Native(Intrinsic),
    Closure,
}

fn display(id: Intrinsic, args: &[ir::Reg], known: &BTreeMap<ir::Reg, Known<'_>>) -> Option<Write> {
    let (sep, end, channel) = id.output()?;
    let mut line = Vec::new();
    for (n, reg) in args.iter().enumerate() {
        let Known::Text(bytes) = known.get(reg)? else { return None };
        if n != 0 { line.extend_from_slice(sep.as_bytes()); }
        line.extend_from_slice(bytes);
    }
    line.extend_from_slice(end.as_bytes());
    Some((channel, line))
}

pub(super) fn plan(program: &ir::Module) -> Option<Vec<Write>> {
    if !program.exports.is_empty() || program.init.is_empty() { return None; }
    // A standalone host can neither inspect the globals nor call into the
    // module. Track changes across initializers and decline any affected read.
    let mut assigned = std::collections::BTreeSet::new();
    let mut writes = Vec::new();
    for &index in &program.init {
        let f = program.functions.get(index)?;
        if f.traits.generator || f.traits.asynchronous || f.traits.promise || f.traits.elsewhere
            || f.required != 0 || f.captures != 0 { return None; }
        let mut known = BTreeMap::new();
        let mut pc = 0;
        loop {
            let op = &f.code.get(pc)?.op;
            let value = match op {
                Op::Nop | Op::Line { .. } => None,
                Op::Const { dst, value: Const::Text(bytes) } => {
                    // Escaped code units need the language text decoder.
                    if bytes.contains(&lumen_common::smuggle::LEAD) || std::str::from_utf8(bytes).is_err() { return None; }
                    Some((*dst, Known::Text(bytes.as_slice())))
                }
                Op::Const { dst, value: Const::Native(id) } => Some((*dst, Known::Native(*id))),
                Op::Const { value: Const::Nil | Const::Null | Const::Bool(_) | Const::Num(_) | Const::Int(_), .. }
                | Op::Release { .. } | Op::Clear { .. } => None,
                Op::Copy { dst, src } => known.get(src).copied().map(|v| (*dst, v)),
                Op::Closure { dst, captures, .. } if captures.is_empty() => Some((*dst, Known::Closure)),
                Op::SetGlobal { name: Const::Text(name), src } if matches!(known.get(src), Some(Known::Closure)) => {
                    assigned.insert(name);
                    None
                }
                Op::GetGlobal { dst, name: Const::Text(name), .. } if !assigned.contains(name) => {
                    let mut matches = program.library.globals.iter().filter(|(n, _)| n.as_bytes() == name);
                    let (_, Global::Value(Const::Native(id))) = matches.next()? else { return None };
                    if matches.next().is_some() { return None; }
                    Some((*dst, Known::Native(*id)))
                }
                Op::Library { id, args, .. } => {
                    writes.push(display(*id, args, &known)?);
                    None
                }
                Op::Call { callee, receiver: None, args, results: Results::To { .. } } if !args.open => {
                    let Known::Native(id) = known.get(callee)? else { return None };
                    writes.push(display(*id, &args.regs, &known)?);
                    None
                }
                Op::Jump { to } if *to > pc => { pc = *to; continue; }
                Op::Return { values } if !values.open => break,
                _ => return None,
            };
            op.visit(&mut |reg, written| if written { known.remove(&reg); });
            known.extend(value);
            pc += 1;
        }
    }
    Some(writes)
}

pub(super) fn emit(module: &mut Module, writes: &[Write]) -> Result<(), String> {
    use Type::{I32, I64};
    let name = "lumen_program_start";
    let mut f = Function::new(name, Signature::new(vec![], vec![I32]));
    let mut b = FunctionBuilder::new(&mut f);
    b.create_entry_block();
    if !writes.is_empty() {
        let sig = Signature::new(vec![I32, I64, I32], vec![]);
        module.import(0, "lumen_host_write", sig.clone(), Import { pointers: &[(1, 1)], ..Default::default() })?;
        let write = b.func.import_function(sig, 0);
        let mut literals = BTreeMap::new();
        for (channel, bytes) in writes {
            let next = u32::try_from(literals.len() + 1).map_err(|_| "too many output literals")?;
            let id = *literals.entry(bytes).or_insert(next);
            if id == next { module.byte_literal(id, bytes)?; }
            let channel = b.iconst(I32, i64::from(*channel));
            let addr = b.symbol_addr(id);
            let len = b.iconst(I32, bytes.len() as i64);
            b.call_fn(write, &[channel, addr, len]);
        }
    }
    let ok = b.iconst(I32, 0);
    b.ret(&[ok]);
    b.finish();
    module.define(name, &f)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ir::Builder;

    #[test]
    fn only_a_proven_global_callee_can_bypass_dispatch() {
        let mut b = Builder::new("init", 0);
        let (callee, text, dst) = (b.reg(), b.reg(), b.reg());
        b.get_global(callee, "display");
        b.constant(text, "hello");
        b.call(dst, callee, [text]);
        b.ret([]);
        let mut m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() };
        assert_eq!(plan(&m), None);
        m.library.globals.push(("display".into(), Global::Value(Const::Native(Intrinsic::Write))));
        assert_eq!(plan(&m), Some(vec![(0, b"hello".to_vec())]));
        m.library.globals[0].1 = Global::Value(Const::Native(Intrinsic::Throw));
        assert_eq!(plan(&m), None);
    }

    #[test]
    fn streams_preserve_boundaries_and_register_lifetimes() {
        let mut b = Builder::new("init", 0);
        let (x, y, dst) = (b.reg(), b.reg(), b.reg());
        b.constant(x, Const::text("a\0"));
        b.copy(y, x);
        b.emit(Op::library(dst, Intrinsic::PrintTabs, [x, y]));
        b.emit(Op::library(x, Intrinsic::PrintError, [y]));
        b.emit(Op::library(dst, Intrinsic::Write, []));
        b.ret([]);
        let mut m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() };
        assert_eq!(plan(&m), Some(vec![(0, b"a\0\ta\0\n".to_vec()), (1, b"a\0\n".to_vec()), (0, vec![])]));
        m.functions[0].code[4].op = Op::library(dst, Intrinsic::Write, [x]);
        assert_eq!(plan(&m), None);
        m.functions[0].code[4].op = Op::SetGlobal { name: Const::text("out"), src: y };
        assert_eq!(plan(&m), None);
    }
}
