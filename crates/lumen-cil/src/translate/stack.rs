//! The abstract evaluation stack of the translator.
//!
//! IL is a stack machine; the shared bytecode is a register machine. Stack slot `d` lives in
//! register `S + d` (`S` = arguments + locals), so the register of a value follows from the
//! stack depth alone, and every path into a join point agrees on where each slot is. Between
//! joins the translator is lazy: an `ldarg` / `ldloc` pushes an *alias* of the local's own
//! register instead of copying it, and the alias is materialised into its stack register only
//! when something needs it there (a branch, a store to that local, a call window).

use crate::metadata::SigType;

/// The stack type of a value (ECMA-335 III.1.1): what the instruction selection keys on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    I4,
    I8,
    /// `native int`.
    NI,
    R4,
    R8,
    /// `O`: an object reference, `null` included.
    Ref,
    /// `&` and unmanaged pointers.
    Ptr,
}

impl Kind {
    pub fn is_int(self) -> bool {
        matches!(self, Kind::I4 | Kind::I8 | Kind::NI)
    }

    pub fn is_float(self) -> bool {
        matches!(self, Kind::R4 | Kind::R8)
    }
}

/// Where a stack entry's value is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Loc {
    /// In the register of its stack depth.
    Slot,
    /// In a local's or argument's own register (read-only alias).
    Reg(u8),
}

#[derive(Clone, Copy, Debug)]
pub struct Ent {
    pub kind: Kind,
    pub loc: Loc,
}

/// The kind of the result of a binary numeric operation, `None` when the operand kinds do not
/// combine (ECMA-335 III.1.5, tables 2 and 7).
pub fn promote(a: Kind, b: Kind) -> Option<Kind> {
    use Kind::*;
    Some(match (a, b) {
        (I4, I4) => I4,
        (I8, I8) => I8,
        (I4 | NI, I4 | NI) => NI,
        (R4, R4) => R4,
        (R4 | R8, R4 | R8) => R8,
        _ => return None,
    })
}

pub fn is_small_int(t: &SigType) -> bool {
    matches!(t, SigType::Bool | SigType::Char | SigType::I1 | SigType::U1 | SigType::I2 | SigType::U2 | SigType::I4 | SigType::U4)
}
