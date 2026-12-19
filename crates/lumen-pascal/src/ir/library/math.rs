//! Numbers: random numbers, bit parts, logarithms and the arithmetic helpers.

use lumen_vm::aot_abi::dynamic::Intrinsic;
use lumen_vm::ir::{Arith, Builder, Compare, Const, Op, Operand};

use crate::ir::emit::*;

pub(super) fn random_int(o: &mut Builder, _end: usize) -> Result<(), String> {
    let one = int(o, 1);
    let args = o.regs(2);
    o.constant(args, Const::Int(0));
    o.library(args + 1, Intrinsic::Max, [0, one]);
    o.emit(Op::Binary { dst: args + 1, op: Arith::Sub, lhs: args + 1, rhs: Operand::Reg(one), in_place: false });
    o.library(0, Intrinsic::RandomNext, [args, args + 1]);
    Ok(())
}

pub(super) fn randomize(o: &mut Builder, _end: usize) -> Result<(), String> {
    let now = o.reg();
    o.library(now, Intrinsic::ClockWall, []);
    o.library(0, Intrinsic::RandomSeed, [now]);
    Ok(())
}

pub(super) fn sleep(_o: &mut Builder, _end: usize) -> Result<(), String> {
    Ok(())
}

pub(super) fn hi(o: &mut Builder, _end: usize) -> Result<(), String> {
    let (eight, mask) = (int(o, 8), int(o, 255));
    let shifted = o.reg();
    o.emit(Op::Binary { dst: shifted, op: Arith::UShr, lhs: 0, rhs: Operand::Reg(eight), in_place: false });
    o.emit(Op::Binary { dst: 0, op: Arith::And, lhs: shifted, rhs: Operand::Reg(mask), in_place: false });
    Ok(())
}

pub(super) fn lo(o: &mut Builder, _end: usize) -> Result<(), String> {
    let mask = int(o, 255);
    o.emit(Op::Binary { dst: 0, op: Arith::And, lhs: 0, rhs: Operand::Reg(mask), in_place: false });
    Ok(())
}
pub(super) fn log_n(o: &mut Builder, _end: usize) -> Result<(), String> {
    let (x, base) = (o.reg(), o.reg());
    o.library(x, Intrinsic::Log, [1]);
    o.library(base, Intrinsic::Log, [0]);
    o.emit(Op::Binary { dst: 0, op: Arith::Div, lhs: x, rhs: Operand::Reg(base), in_place: false });
    Ok(())
}
pub(super) fn sqr(o: &mut Builder, _end: usize) -> Result<(), String> {
    o.emit(Op::Binary { dst: 0, op: Arith::Mul, lhs: 0, rhs: Operand::Reg(0), in_place: false });
    Ok(())
}

pub(super) fn frac(o: &mut Builder, _end: usize) -> Result<(), String> {
    let whole = o.reg();
    o.library(whole, Intrinsic::Truncate, [0]);
    o.emit(Op::Binary { dst: 0, op: Arith::Sub, lhs: 0, rhs: Operand::Reg(whole), in_place: false });
    Ok(())
}

pub(super) fn pi(o: &mut Builder, _end: usize) -> Result<(), String> {
    o.constant(0, Const::Num(std::f64::consts::PI));
    Ok(())
}

pub(super) fn odd(o: &mut Builder, _end: usize) -> Result<(), String> {
    let one = int(o, 1);
    let zero = int(o, 0);
    let low = o.reg();
    o.emit(Op::Binary { dst: low, op: Arith::And, lhs: 0, rhs: Operand::Reg(one), in_place: false });
    o.emit(Op::Compare { dst: 0, op: Compare::Ne, lhs: low, rhs: zero });
    Ok(())
}
