//! The `%find` program: the index of the first item whose name, the part before `=`, is the key, or -1.

use lumen_vm::aot_abi::dynamic::Intrinsic;
use lumen_vm::ir::{Args, Arith, Builder, Compare, Const, Function, Op, Operand};

use crate::ir::emit::range;

pub(super) fn find_program(name: &str, arity: u8) -> Result<Function, String> {
    let mut b = Builder::new(name, usize::from(arity));
    b.function().required = 0;
    let (items, wanted) = (0, b.reg());
    b.library(wanted, Intrinsic::TextUpper, [1]);
    let (found, zero, equals) = (b.reg(), b.reg(), b.reg());
    b.constant(zero, Const::Int(0));
    b.constant(equals, Const::text("="));
    let at = b.regs(3);
    b.emit(Op::Length { dst: at, src: items });
    b.binary(at, Arith::Sub, at, Operand::Const(Const::Int(1)));
    b.constant(at + 1, Const::Int(1));
    b.constant(at + 2, Const::Int(0));
    let (missing, body, next, done) = (b.label(), b.label(), b.label(), b.label());
    b.emit(Op::ForPrep { at, exit: missing });
    b.bind(body);
    let (item, end, key) = (b.reg(), b.reg(), b.reg());
    b.copy(found, at + 2);
    b.emit(Op::GetIndex { dst: item, on: items, key: found });
    b.library(end, Intrinsic::TextFind, [item, equals]);
    b.emit(Op::BranchCompare { op: Compare::Lt, lhs: end, rhs: zero, when: true, to: next });
    let part = range(&mut b, None, Some(end));
    b.emit(Op::GetSlice { dst: key, on: item, range: [part, part + 1, part + 2] });
    b.library(key, Intrinsic::TextUpper, [key]);
    b.emit(Op::BranchCompare { op: Compare::Eq, lhs: key, rhs: wanted, when: true, to: done });
    b.bind(next);
    b.emit(Op::ForLoop { at, body });
    b.bind(missing);
    b.constant(found, Const::Int(-1));
    b.bind(done);
    b.ret(Args::one(found));
    b.finish()
}
