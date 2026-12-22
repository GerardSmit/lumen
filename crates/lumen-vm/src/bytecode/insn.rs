//! Instruction word encoding and the decoder a verifier, disassembler or JIT front end walks.

use super::op::{Aux, Format, Op, EXT_BASE};
#[cfg(feature = "hosted")]
use super::{Lang, Proto};

/// `op | A << 8 | B << 16 | C << 24`
#[inline]
pub const fn abc(op: u8, a: u8, b: u8, c: u8) -> u32 {
    op as u32 | (a as u32) << 8 | (b as u32) << 16 | (c as u32) << 24
}

/// `op | A << 8 | D << 16` (`D` signed).
#[inline]
pub const fn ad(op: u8, a: u8, d: i16) -> u32 {
    op as u32 | (a as u32) << 8 | ((d as u16) as u32) << 16
}

/// `op | E << 8` (`E` signed, 24 bits).
#[inline]
pub const fn e(op: u8, e: i32) -> u32 {
    op as u32 | ((e as u32) << 8)
}

#[inline(always)]
pub const fn op_of(w: u32) -> u8 {
    w as u8
}
#[inline(always)]
pub const fn a_of(w: u32) -> usize {
    (w >> 8) as u8 as usize
}
#[inline(always)]
pub const fn b_of(w: u32) -> usize {
    (w >> 16) as u8 as usize
}
#[inline(always)]
pub const fn c_of(w: u32) -> usize {
    (w >> 24) as usize
}
#[inline(always)]
pub const fn d_of(w: u32) -> isize {
    (w as i32 >> 16) as isize
}
#[inline(always)]
pub const fn e_of(w: u32) -> isize {
    (w as i32 >> 8) as isize
}

/// Whether `call` is a `Call` that is the last thing its function does: the word after the
/// instruction, `next`, is a [marked](Op::Return) `Return` of just what the call gives.
#[inline(always)]
pub const fn in_tail(call: u32, next: u32) -> bool {
    (op_of(call) == Op::Call as u8 || op_of(call) == Op::CallWide as u8)
        && op_of(next) == Op::Return as u8
        && c_of(next) != 0
        && a_of(next) == a_of(call)
        && b_of(next) == c_of(call)
}

/// Range of `D`.
pub const D_MIN: i32 = i16::MIN as i32;
pub const D_MAX: i32 = i16::MAX as i32;
/// Range of `E`.
pub const E_MIN: i32 = -(1 << 23);
pub const E_MAX: i32 = (1 << 23) - 1;

/// One decoded instruction: its word, auxiliary words and length in words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Insn {
    pub word: u32,
    /// First auxiliary word (0 when none).
    pub aux: u32,
    /// Second auxiliary word (0 when none).
    pub aux2: u32,
    /// Words, the instruction word included.
    pub len: u8,
}

/// The `c` of a `SetField` that gives an object which is still being made a field of its own, whatever its
/// prototypes say of the name (in the long form of an `Aux::KeyIc` op).
pub const DEFINES: usize = 2;

impl Insn {
    #[inline]
    pub fn opcode(&self) -> u8 {
        op_of(self.word)
    }
    /// The core op (`None` for an extension opcode).
    #[inline]
    pub fn op(&self) -> Option<Op> {
        Op::from_u8(self.opcode())
    }
    #[inline]
    pub fn is_ext(&self) -> bool {
        self.opcode() >= EXT_BASE
    }
    #[inline]
    pub fn a(&self) -> usize {
        a_of(self.word)
    }
    #[inline]
    pub fn b(&self) -> usize {
        b_of(self.word)
    }
    #[inline]
    pub fn c(&self) -> usize {
        c_of(self.word)
    }
    #[inline]
    pub fn d(&self) -> isize {
        d_of(self.word)
    }
    /// `D` unsigned (constant and prototype indexes).
    #[inline]
    pub fn du(&self) -> usize {
        (self.word >> 16) as usize
    }
    #[inline]
    pub fn e(&self) -> isize {
        e_of(self.word)
    }
    /// The constant index of an [`Aux::KeyIc`] op.
    #[inline]
    pub fn k(&self) -> usize {
        if self.c() == 0 {
            (self.aux & 0xffff) as usize
        } else {
            self.aux as usize
        }
    }
    /// Whether a `SetField` defines the field (see [`DEFINES`]).
    #[inline]
    pub fn defines(&self) -> bool {
        self.c() == DEFINES
    }
    /// The IC slot of an [`Aux::KeyIc`] op.
    #[inline]
    pub fn ic(&self) -> usize {
        if self.c() == 0 {
            (self.aux >> 16) as usize
        } else {
            self.aux2 as usize
        }
    }

    /// Where a branch of the instruction at `pc` goes, for ops with a branch offset
    /// ([`flags::JUMP`](super::flags::JUMP)).
    pub fn target(&self, pc: usize) -> Option<usize> {
        let op = self.op()?;
        if !op.has(super::flags::JUMP) {
            return None;
        }
        let next = pc.checked_add(self.len as usize)?;
        let off = match op {
            Op::LoadBool => self.c() as isize,
            _ if op.info().format == Format::E => self.e(),
            _ => self.d(),
        };
        next.checked_add_signed(off)
    }
}

/// Decode the instruction at `pc`. `None` past the end, for an unknown core opcode, or when its
/// auxiliary words run past the end.
#[cfg(feature = "hosted")]
pub fn decode<L: Lang>(code: &[u32], pc: usize) -> Option<Insn> {
    decode_with(code, pc, |op, word| Some(L::ext_len(op, word).max(1)))
}

/// Decode core instructions without a language or host. An extension
/// has no implicit size here and must be rejected before dispatch.
pub fn decode_core(code: &[u32], pc: usize) -> Option<Insn> {
    decode_with(code, pc, |_, _| None)
}

fn decode_with(code: &[u32], pc: usize, extension: impl FnOnce(u8, u32) -> Option<usize>) -> Option<Insn> {
    let word = *code.get(pc)?;
    let op = op_of(word);
    let len = if op >= EXT_BASE {
        extension(op, word)?
    } else {
        match Op::from_u8(op)?.aux() {
            Aux::None => 1,
            Aux::One => 2,
            Aux::KeyIc => {
                if c_of(word) == 0 {
                    2
                } else {
                    3
                }
            }
        }
    };
    let words = code.get(pc..pc.checked_add(len)?)?;
    Some(Insn {
        word,
        aux: words.get(1).copied().unwrap_or(0),
        aux2: words.get(2).copied().unwrap_or(0),
        len: u8::try_from(len).ok()?,
    })
}

/// The instructions of a prototype in order, as `(pc, insn)`. [`Op::Capture`] words come out
/// as their own instructions.
#[cfg(feature = "hosted")]
pub struct Insns<'a, L: Lang> {
    proto: &'a Proto<L>,
    pc: usize,
}

#[cfg(feature = "hosted")]
impl<'a, L: Lang> Insns<'a, L> {
    pub fn new(proto: &'a Proto<L>) -> Self {
        Insns { proto, pc: 0 }
    }
}

#[cfg(feature = "hosted")]
impl<L: Lang> Iterator for Insns<'_, L> {
    type Item = (usize, Insn);

    fn next(&mut self) -> Option<(usize, Insn)> {
        let insn = self.proto.insn(self.pc)?;
        let pc = self.pc;
        self.pc += insn.len as usize;
        Some((pc, insn))
    }
}

/// A one-line rendering of `insn` (disassembly, tests).
#[cfg(feature = "hosted")]
pub fn render(insn: &Insn) -> String {
    match insn.op() {
        None => format!("EXT{} {:#010x}", insn.opcode(), insn.word),
        Some(op) => {
            let i = op.info();
            let mut s = match i.format {
                Format::Abc => format!("{} {} {} {}", i.name, insn.a(), insn.b(), insn.c()),
                Format::Ad => format!("{} {} {}", i.name, insn.a(), insn.d()),
                Format::E => format!("{} {}", i.name, insn.e()),
            };
            match i.aux {
                Aux::None => {}
                Aux::One => s += &format!(" [{:#x}]", insn.aux),
                Aux::KeyIc => s += &format!(" k{} ic{}", insn.k(), insn.ic()),
            }
            s
        }
    }
}

#[cfg(test)]
mod core_tests {
    use super::*;

    #[test]
    fn decoder_accepts_exactly_the_declared_instruction_length() {
        for &op in Op::ALL {
            for c in [0, 1] {
                let code = [abc(op as u8, 0, 0, c), 17, 29];
                let width = match op.info().aux {
                    Aux::None => 1,
                    Aux::One => 2,
                    Aux::KeyIc => 2 + usize::from(c),
                };
                assert!(decode_core(&code[..width - 1], 0).is_none());
                let i = decode_core(&code, 0).unwrap();
                assert_eq!(usize::from(i.len), width);
                assert_eq!(i.aux, if width > 1 { 17 } else { 0 });
                assert_eq!(i.aux2, if width > 2 { 29 } else { 0 });
            }
        }
        assert!(decode_core(&[0], usize::MAX).is_none());
    }
}
