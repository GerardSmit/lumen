//! Register operands and backwards liveness shared by frame promotion and hot inlining.
use super::{insn, Insn, Lang, Op};
use crate::bytecode::op::CMP_NEGATE;

/// How an instruction names a register in one of its `A`, `B`, `C` fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operand {
    /// No register: unused, or an immediate.
    None,
    Read,
    /// Always written when the instruction completes, after its inputs were read.
    Write,
    /// The first of this many consecutive registers it reads.
    Reads(u8),
    /// The first of this many consecutive registers it writes.
    Writes(u8),
}

/// What an extension instruction does with the memory a language gives each frame besides its
/// registers ([`Lang::storage`]). A function in place keeps its part of it in its caller's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Storage {
    /// `R(A)` = the address of this many zeroed bytes, a multiple of eight, until the frame's
    /// [`Storage::Close`]. `counted`: there are references in it to release.
    Open { bytes: u32, counted: bool },
    /// Give up the block at `R(A)`.
    Close,
    /// `R(A)` = the address of a copy of the plain value at `R(B)` that outlives the block.
    Return,
    /// Copy the value at `R(B)`, which a callee returned, to `R(A)`.
    Take,
    /// `R(A)` = an address in the block at `R(B)`.
    Address,
    /// Right before a return: hand this many owners, from `R(A)` on, to the caller.
    Transfer { count: u8 },
    /// After a call: take what it handed over, if anything, into `R(A)`.
    Adopt,
}

/// Whether control may also arrive at the instruction after the current
/// one. LoadBool always takes its explicit target, even for an offset of zero.
pub(super) fn falls_through(i: &Insn) -> bool {
    !i.op().is_some_and(|op| op.has(crate::bytecode::flags::TERM) || op == Op::LoadBool)
}

/// The register operands of core instruction `i`, the one in its auxiliary word included;
/// `None` for an op that does not move to another frame.
fn core_operands(i: &Insn) -> Option<([Operand; 3], Option<u8>)> {
    use Operand::*;
    let (b, c) = (i.b() as u8, i.c() as u8);
    Some((
        match i.op()?.untyped() {
            Op::Nop | Op::Jump | Op::JumpBack | Op::JumpX => [None; 3],
            Op::Move | Op::Neg | Op::Not | Op::IsKind => [Write, Read, None],
            Op::LoadNil => [Writes(b.checked_add(1)?), None, None],
            Op::LoadBool if c == 0 => [Write, None, None],
            Op::LoadInt | Op::LoadK | Op::LoadKX => [Write, None, None],
            Op::Add | Op::Sub | Op::Mul | Op::Div | Op::IDiv | Op::Mod | Op::Pow | Op::Eq | Op::Ne | Op::Lt | Op::Le
            | Op::Gt | Op::Ge => [Write, Read, Read],
            Op::JumpIf | Op::JumpIfNot | Op::JumpIfNil => [Read, None, None],
            Op::JumpIfEq | Op::JumpIfNe | Op::JumpIfLt | Op::JumpIfLe | Op::JumpIfGt | Op::JumpIfGe => {
                return Some(([Read, None, None], Some(i.aux as u8)));
            }
            Op::Call if b != 0 && c != 0 => [Reads(b), None, None],
            Op::Return if b == 1 => [None; 3],
            Op::Return if b == 2 => [Read, None, None],
            _ => return Option::None,
        },
        Option::None,
    ))
}

pub(super) fn operands<L: Lang>(i: &Insn) -> Option<([Operand; 3], Option<u8>)> {
    match i.op() {
        Some(_) => core_operands(i),
        None => L::ext_operands(i).map(|o| (o, None)),
    }
}

/// `i` with its registers renamed by `regs` and its constants moved up by `konst`.
pub(super) fn rename<L: Lang>(mut i: Insn, regs: &[u8], konst: usize) -> Insn {
    let (ops, aux) = operands::<L>(&i).expect("a known instruction");
    for (shift, op) in [8, 16, 24].into_iter().zip(ops) {
        if op != Operand::None {
            let r = regs[(i.word >> shift & 0xff) as usize] as u32;
            i.word = i.word & !(0xff << shift) | r << shift;
        }
    }
    if let Some(r) = aux {
        i.aux = i.aux & CMP_NEGATE | regs[r as usize] as u32;
    }
    let k = match i.op() {
        Some(Op::LoadK) => i.du() + konst,
        Some(Op::LoadKX) => i.aux as usize + konst,
        _ => return i,
    };
    load_const(i.a() as u8, k)
}

/// Load constant `k` into register `a`.
pub(super) fn load_const(a: u8, k: usize) -> Insn {
    match i16::try_from(k) {
        Ok(d) => Insn { word: insn::ad(Op::LoadK as u8, a, d), aux: 0, aux2: 0, len: 1 },
        Err(_) => Insn { word: insn::abc(Op::LoadKX as u8, a, 0, 0), aux: k as u32, aux2: 0, len: 2 },
    }
}

type Regs = [u64; 4];

fn set(s: &mut Regs, r: usize, on: bool) {
    let bit = 1 << (r % 64);
    if on {
        s[(r / 64) & 3] |= bit;
    } else {
        s[(r / 64) & 3] &= !bit;
    }
}

pub(super) fn has(s: &Regs, r: usize) -> bool {
    s[(r / 64) & 3] >> (r % 64) & 1 != 0
}

/// Turn the registers live after `i` into the ones live before it.
pub(super) fn step_back<L: Lang>(i: &Insn, live: &mut Regs) {
    if i.op() == Some(Op::Call) && i.b() != 0 && i.c() != 0 {
        // The window is gone once the call is over; its result is written back into it.
        for r in i.a()..256 {
            set(live, r, r < i.a() + i.b());
        }
        return;
    }
    let Some((ops, aux)) = operands::<L>(i) else {
        *live = [u64::MAX; 4];
        return;
    };
    let fields = ops.into_iter().zip([i.a(), i.b(), i.c()]);
    for (op, r) in fields.clone() {
        match op {
            Operand::Write => set(live, r, false),
            Operand::Writes(n) => (r..r + n as usize).for_each(|r| set(live, r, false)),
            _ => {}
        }
    }
    for (op, r) in fields.chain(aux.map(|r| (Operand::Read, r as usize))) {
        match op {
            Operand::Read => set(live, r, true),
            Operand::Reads(n) => (r..r + n as usize).for_each(|r| set(live, r, true)),
            _ => {}
        }
    }
}
