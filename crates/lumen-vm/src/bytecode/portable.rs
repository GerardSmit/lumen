//! Allocator-free interpreter profile. A verified program borrows immutable
//! VM words, and a call borrows a separate frame from the embedding host.
//! No JIT, language loader, extension dispatch or implicit dynamic fallback.
//!
//! The first profile accepts straight-line binary64 kernels. Adapters must
//! have proved numeric operands and IEEE arithmetic before choosing it.
#[cfg(feature = "portable-package")]
pub mod package;

use super::{decode_core, ArithOp, Op};
use super::op::RegType;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    Frame,
    Budget,
    Decode(usize),
    Unsupported(usize),
    Unbound(usize),
    Constant(usize),
    Return(usize),
}

/// A single-entry module consumes one frame and at most `words` words.
/// Straight-line flow bounds execution even when inputs contain NaNs.
#[derive(Clone, Copy)]
pub struct Limits {
    pub registers: usize,
    pub words: usize,
    pub constants: usize,
}

#[derive(Clone, Copy)]
pub struct Program<'a> {
    code: &'a [u32],
    constants: &'a [f64],
    params: usize,
    frame: usize,
}

impl<'a> Program<'a> {
    /// Validate the complete instruction stream before providing an entry.
    /// No implicit arguments, extra code after a return or dead unsupported
    /// operations are permitted in this profile.
    pub fn verify(
        code: &'a [u32], constants: &'a [f64], params: usize, frame: usize, limits: Limits,
    ) -> Result<Self, Error> {
        Self::checked(code, constants, params, frame, limits, false)
    }

    fn checked(
        code: &'a [u32], constants: &'a [f64], params: usize, frame: usize,
        limits: Limits, yielding: bool,
    ) -> Result<Self, Error> {
        if params > frame || !(1..=256).contains(&frame) { return Err(Error::Frame); }
        if frame > limits.registers || code.len() > limits.words || constants.len() > limits.constants {
            return Err(Error::Budget);
        }
        let program = Self { code, constants, params, frame };
        program.walk(&mut Check::new(frame, params), 0, yielding)?;
        Ok(program)
    }

    pub fn registers(self) -> usize { self.frame }
    pub fn parameters(self) -> usize { self.params }

    /// The first `parameters()` slots contain the bound arguments. Unused
    /// slots have no initial value and are never read before being written.
    pub fn run(self, frame: &mut [f64]) -> Result<f64, Error> {
        let regs = frame.get_mut(..self.frame).ok_or(Error::Frame)?;
        match self.walk(&mut Execute(regs), 0, false)? {
            Exit::Returned(value) => Ok(value),
            #[cfg(feature = "portable-generator")]
            Exit::Yield { pc, .. } => Err(Error::Unsupported(pc)),
        }
    }

    fn walk<D: Dispatch>(
        self, d: &mut D, mut pc: usize, _yielding: bool,
    ) -> Result<Exit<D::Value>, Error> {
        while pc < self.code.len() {
            let at = pc;
            let i = decode_core(self.code, at).ok_or(Error::Decode(at))?;
            pc += usize::from(i.len);
            let op = i.op().ok_or(Error::Decode(at))?;
            let k = |index: usize| self.constants.get(index).copied()
                .map(D::number).ok_or(Error::Constant(at));
            let x = match op {
                Op::Nop => continue,
                Op::Move => d.read(i.b(), at)?,
                Op::LoadInt => D::number(i.d() as f64),
                Op::LoadK => k(i.du())?,
                Op::LoadKX => k(i.aux as usize)?,
                Op::Neg => D::neg(d.read(i.b(), at)?),
                Op::Return => {
                    if i.b() != 2 || pc != self.code.len() { return Err(Error::Return(at)); }
                    return d.read(i.a(), at).map(Exit::Returned);
                }
                #[cfg(feature = "portable-generator")]
                Op::Yield if _yielding && i.b() == 2 && i.c() == 2 => {
                    // Exactly one value out and one back into the same
                    // already bound register. Validate the suffix too.
                    let value = d.read(i.a(), at)?;
                    if D::VERIFY { continue; }
                    return Ok(Exit::Yield { pc, reg: i.a(), value });
                }
                _ => {
                    let kind = ArithOp::of(op).ok_or(Error::Unsupported(at))?;
                    if !matches!(op.reg_type(), None | Some(RegType::F64))
                        || !matches!(kind, ArithOp::Add | ArithOp::Sub | ArithOp::Mul | ArithOp::Div) {
                        return Err(Error::Unsupported(at));
                    }
                    let a = d.read(i.b(), at)?;
                    let b = if op.arithmetic_constant() { k(i.c())? } else { d.read(i.c(), at)? };
                    D::binary(kind, a, b).ok_or(Error::Unsupported(at))?
                }
            };
            d.write(i.a(), at, x)?;
        }
        Err(Error::Return(pc))
    }
}

enum Exit<T> {
    Returned(T),
    #[cfg(feature = "portable-generator")]
    Yield { pc: usize, reg: usize, value: T },
}

// One instruction walk for preflight and execution. Validation records
// definite assignment only. Arithmetic cannot run during verification.
trait Dispatch {
    #[cfg(feature = "portable-generator")]
    const VERIFY: bool;
    type Value;
    fn read(&self, reg: usize, pc: usize) -> Result<Self::Value, Error>;
    fn write(&mut self, reg: usize, pc: usize, v: Self::Value) -> Result<(), Error>;
    fn number(n: f64) -> Self::Value;
    fn neg(v: Self::Value) -> Self::Value;
    fn binary(op: ArithOp, x: Self::Value, y: Self::Value) -> Option<Self::Value>;
}

struct Check {
    bound: [u32; 8],
    frame: usize,
}

impl Check {
    fn new(frame: usize, params: usize) -> Self {
        let mut bound = [0; 8];
        for (i, word) in bound.iter_mut().enumerate() {
            let count = params.saturating_sub(i * 32).min(32);
            *word = ((1u64 << count) - 1) as u32;
        }
        Self { bound, frame }
    }
}

impl Dispatch for Check {
    #[cfg(feature = "portable-generator")]
    const VERIFY: bool = true;
    type Value = ();
    fn read(&self, reg: usize, pc: usize) -> Result<(), Error> {
        if reg >= self.frame { return Err(Error::Frame); }
        let word = self.bound.get(reg / 32).ok_or(Error::Frame)?;
        if *word & (1 << (reg % 32)) == 0 { return Err(Error::Unbound(pc)); }
        Ok(())
    }
    fn write(&mut self, reg: usize, _: usize, _: ()) -> Result<(), Error> {
        if reg >= self.frame { return Err(Error::Frame); }
        *self.bound.get_mut(reg / 32).ok_or(Error::Frame)? |= 1 << (reg % 32);
        Ok(())
    }
    fn number(_: f64) {}
    fn neg(_: ()) {}
    fn binary(_: ArithOp, _: (), _: ()) -> Option<()> { Some(()) }
}

struct Execute<'a>(&'a mut [f64]);

impl Dispatch for Execute<'_> {
    #[cfg(feature = "portable-generator")]
    const VERIFY: bool = false;
    type Value = f64;
    fn read(&self, reg: usize, _: usize) -> Result<f64, Error> {
        self.0.get(reg).copied().ok_or(Error::Frame)
    }
    fn write(&mut self, reg: usize, _: usize, v: f64) -> Result<(), Error> {
        *self.0.get_mut(reg).ok_or(Error::Frame)? = v;
        Ok(())
    }
    fn number(n: f64) -> f64 { n }
    fn neg(v: f64) -> f64 { -v }
    fn binary(op: ArithOp, x: f64, y: f64) -> Option<f64> { op.ieee(x, y) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bytecode::{insn::{abc, ad}, EXT_BASE};
    const LIMITS: Limits = Limits { registers: 4, words: 8, constants: 1 };
    const RETURN: u32 = abc(Op::Return as u8, 0, 2, 0);

    #[test]
    fn numeric_arguments_constants_and_scratch_share_one_frame() {
        let code = [abc(Op::MulF64 as u8, 2, 0, 1), abc(Op::AddK as u8, 0, 2, 0), RETURN];
        let p = Program::verify(&code, &[2.25], 2, 3, LIMITS).unwrap();
        let mut frame = [2.0, -3.0, f64::NAN, 42.0];
        assert_eq!(p.run(&mut frame), Ok(-3.75));
        assert_eq!(frame[3], 42.);
        assert_eq!(p.run(&mut frame[..2]), Err(Error::Frame));
    }

    #[test]
    fn parameters_can_end_at_any_bitset_boundary() {
        let limits = Limits { registers: 256, words: 1, constants: 0 };
        for n in [1, 31, 32, 33, 255, 256] {
            let code = [abc(Op::Return as u8, (n - 1) as u8, 2, 0)];
            let p = Program::verify(&code, &[], n, 256, limits).unwrap();
            assert_eq!(p.run(&mut [3.0; 256]), Ok(3.0));
            assert_eq!(Program::verify(&code, &[], n - 1, 256, limits).err(), Some(Error::Unbound(0)));
        }
    }

    #[test]
    fn refuse_bad_operands_and_extensions_before_execution() {
        let verify = |code: &[u32]| Program::verify(code, &[], 1, 2, LIMITS).map(|_| ());
        assert_eq!(verify(&[abc(EXT_BASE, 0, 0, 0)]), Err(Error::Decode(0)));
        assert_eq!(verify(&[Op::LoadKX as u32]), Err(Error::Decode(0)));
        assert_eq!(verify(&[ad(Op::LoadK as u8, 0, 0), RETURN]), Err(Error::Constant(0)));
        assert_eq!(verify(&[abc(Op::Move as u8, 0, 1, 0), RETURN]), Err(Error::Unbound(0)));
        assert_eq!(verify(&[abc(Op::Move as u8, 2, 0, 0), RETURN]), Err(Error::Frame));
        assert_eq!(verify(&[abc(Op::AddI32 as u8, 0, 0, 0), RETURN]), Err(Error::Unsupported(0)));
        assert_eq!(verify(&[ad(Op::Jump as u8, 0, -1), RETURN]), Err(Error::Unsupported(0)));
        assert_eq!(verify(&[RETURN, RETURN]), Err(Error::Return(0)));
        assert_eq!(verify(&[0; 9]), Err(Error::Budget));
    }
}
