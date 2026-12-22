//! Inline the same arithmetic on physical words as on unboxed registers.
//! A one-limb input is always nonnegative. Subtraction, multiplication
//! and left shifts can outgrow that representation.
use super::{abi, big, Arith, Intrinsic, Lower, Op, Operand, Rules};
use crate::ir::{self, Reg};
use lumen_codegen::{Block, IntCC, MemKind, Type};
use std::collections::{BTreeMap, BTreeSet};

/// A use of the low limb by a width conversion. Check the actual callable
/// and its width before changing any word. Other inputs of operations in
/// the slice must also be integers, so no user conversions can run.
pub(in super::super) struct Cut {
    pub function: Reg,
    pub width: Reg,
    pub inputs: BTreeSet<Reg>,
}

#[derive(Clone, Copy, PartialEq)]
enum Source { Live(Reg), Low, Big, Other }

impl Cut {
    pub(in super::super) fn find(f: &ir::Function, ends: &ir::live::Ends, pc: usize, dst: Reg) -> Option<Self> {
        if dst < f.params || f.locals.iter().any(|l| l.reg == dst) { return None; }
        let mut values = BTreeMap::from([(dst, Source::Low)]);
        let mut inputs = BTreeSet::new();
        // Keep the search linear in the program size even for a single
        // very long basic block. Branches or user effects end the proof.
        for (next, i) in f.code.iter().enumerate().skip(pc + 1).take(32) {
            let from = |r: Reg| values.get(&r).copied().unwrap_or(Source::Live(r));
            let (r, value) = match &i.op {
                Op::Nop | Op::Line { .. } => continue,
                Op::Copy { dst, src } => (*dst, from(*src)),
                Op::Const { dst, value } => (*dst, if big::literal(value).is_some() { Source::Big } else { Source::Other }),
                Op::Binary { dst, op: Arith::Xor | Arith::And | Arith::Or | Arith::Add | Arith::Sub | Arith::Mul,
                             lhs, rhs, in_place: false } => {
                    let x = from(*lhs);
                    let y = match rhs {
                        Operand::Reg(y) => from(*y),
                        Operand::Const(c) if big::literal(c).is_some() => Source::Big,
                        _ => return None,
                    };
                    if ![x, y].contains(&Source::Low) { return None; }
                    for source in [x, y] {
                        match source {
                            Source::Live(s) => { inputs.insert(s); }
                            Source::Other => return None,
                            _ => {}
                        }
                    }
                    (*dst, Source::Low)
                }
                Op::Call { callee, args, receiver, .. } if !args.open => {
                    let [bits, value] = args.regs.as_slice() else { return None };
                    let (Source::Live(function), Source::Live(width)) = (from(*callee), from(*bits)) else { return None };
                    if from(*value) != Source::Low || receiver.is_some_and(|r| from(r) == Source::Low) { return None; }
                    if values.iter().any(|(&r, &v)| v == Source::Low && !ends.ends(next, r)) { return None; }
                    return Some(Self { function, width, inputs });
                }
                _ => return None,
            };
            if value == Source::Low && (r < f.params || f.locals.iter().any(|l| l.reg == r)) { return None; }
            values.insert(r, value);
        }
        None
    }
}

impl Lower<'_, '_, '_> {
    fn check_cut(&mut self, cut: Cut, slow: Block) {
        let id = self.bits(MemKind::I64, cut.function as u32);
        let mask = self.b.iconst(Type::I64, Intrinsic::BigAsUintN as u32 as i64);
        let mut tests = vec![
            self.has_tag(cut.function as u32, abi::NATIVE),
            self.b.icmp(IntCC::Eq, id, mask),
            self.has_tag(cut.width as u32, abi::NUM),
        ];
        for r in cut.inputs { tests.push(self.has_tag(r as u32, abi::BIG_UINT)); }
        let hit = self.all(&tests);
        self.check(hit, slow);
        let bits = self.bits(MemKind::F64, cut.width as u32);
        big::width(&mut self.b, bits, slow);
    }

    /// The caller emits the general operation at the returned block.
    pub(super) fn limb(&mut self, op: Arith, a: u32, x: u32, rhs: &Operand) -> Option<Block> {
        if !self.limbs || !big::supported(op) || !self.rules.has(Rules::DISTINCT_BIGINTS)
            || self.tag_of(x).is_some_and(|tag| tag != abi::BIG_UINT) { return None; }
        let y = match rhs {
            Operand::Reg(r) if self.tag_of(*r as u32).is_none_or(|tag| tag == abi::BIG_UINT) => None,
            Operand::Const(c) => Some(big::literal(c)?),
            _ => return None,
        };
        let slow = self.b.create_block();
        let mut tests = vec![self.has_tag(x, abi::BIG_UINT), self.plain(a)];
        let y = match (y, rhs) {
            (Some(y), _) => self.b.iconst(Type::I64, y as i64),
            (_, Operand::Reg(r)) => {
                tests.push(self.has_tag(*r as u32, abi::BIG_UINT));
                self.bits(MemKind::I64, *r as u32)
            }
            _ => unreachable!(),
        };
        let pair = self.all(&tests);
        self.check(pair, slow);
        let mut low = false;
        if self.overlay.is_none() && self.flow.handlers(self.state).is_empty() && self.f.frame_handler.is_none()
            && matches!(op, Arith::Add | Arith::Sub | Arith::Shl | Arith::Mul) {
            if let Some(cut) = Cut::find(self.f, &self.ends, self.pc, a as usize) {
                self.check_cut(cut, slow);
                low = true;
            }
        }
        let x = self.bits(MemKind::I64, x);
        let value = big::binary(&mut self.b, op, x, y, low, slow);
        let tag = self.int(abi::BIG_UINT);
        self.put(a, tag, MemKind::I64, value);
        Some(slow)
    }

    pub(super) fn compare_limbs(&mut self, op: crate::bytecode::CmpOp, x: u32, y: u32, done: Block) {
        let other = self.b.create_block();
        let tests = [self.has_tag(x, abi::BIG_UINT), self.has_tag(y, abi::BIG_UINT)];
        let hit = self.all(&tests);
        self.check(hit, other);
        let (a, b) = (self.bits(MemKind::I64, x), self.bits(MemKind::I64, y));
        let flag = big::compare(&mut self.b, op, a, b);
        self.b.jump(done, &[flag]);
        self.b.switch_to_block(other);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn width_proof_tracks_copies_and_rejects_live_high_bits() {
        let mut b = ir::Builder::new("cap", 4);
        let (product, alias) = (b.reg(), b.reg());
        b.binary(product, Arith::Mul, 2, 3_usize);
        b.copy(alias, product);
        b.binary(alias, Arith::Sub, alias, 2_usize);
        b.call(alias, 0, [1, alias]);
        b.ret([product]);
        let mut f = b.finish().unwrap();
        let find = |f: &ir::Function| Cut::find(f, &ir::live::Ends::of(f), 0, product);
        assert!(find(&f).is_none());
        f.code.last_mut().unwrap().op = Op::Return { values: ir::Args::none() };
        let cut = find(&f).unwrap();
        assert_eq!((cut.function, cut.width, cut.inputs), (0, 1, BTreeSet::from([2])));
        let Op::Binary { op, .. } = &mut f.code[2].op else { panic!() };
        *op = Arith::Shr;
        assert!(find(&f).is_none());
        f.code[2].op = Op::SetGlobal { name: ir::Const::text("value"), src: alias };
        assert!(find(&f).is_none());
    }
}
