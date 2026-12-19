//! The extension instructions. `R(x)` is a register, `K(x)` a constant, `aux` the word after the
//! instruction (only in those listed as two words long).

use lumen_vm::bytecode::EXT_BASE;

/// `R(A) = global aux`. Two words. Script variables and procedures are numbered slots of the
/// runtime whose address never changes.
pub const LDGLOB: u8 = EXT_BASE;
/// `global aux = R(A)`. Two words.
pub const STGLOB: u8 = EXT_BASE + 1;
/// `R(A) = R(B)` converted as the [`Conv`] `C` says. A value that cannot be converted (a `Variant`
/// holding something else) throws `erTypeMismatch`.
pub const CONV: u8 = EXT_BASE + 2;
/// `R(A) = R(B) op R(C)` with the [`Bits`] operation `aux`, on integers or booleans. Two words.
pub const BITS: u8 = EXT_BASE + 3;
/// `R(A) = not R(B)`: logical on a boolean, bitwise on an integer.
pub const NOT: u8 = EXT_BASE + 4;
/// `R(A) = a copy of R(B)`: records and static arrays are copied with what they contain by
/// value, everything else (dynamic arrays included) is shared.
pub const COPY: u8 = EXT_BASE + 5;
/// `R(A) = field aux of record R(B)`. Two words.
pub const FIELD: u8 = EXT_BASE + 6;
/// `field aux of record R(B) = R(A)`. Two words.
pub const SETFIELD: u8 = EXT_BASE + 7;
/// `R(A) = a reference to element R(C) of array R(B)` (counted from 0); throws `ErOutOfRange`.
pub const REFEL: u8 = EXT_BASE + 8;
/// `R(A) = a reference to field aux of record R(B)`. Two words.
pub const REFFLD: u8 = EXT_BASE + 9;
/// `R(A) = a reference to global aux`. Two words.
pub const REFGLOB: u8 = EXT_BASE + 10;
/// `R(A) = what the cell or reference R(B) refers to`.
pub const REFGET: u8 = EXT_BASE + 11;
/// `what the cell or reference R(A) refers to = R(B)`.
pub const REFSET: u8 = EXT_BASE + 12;
/// `R(A) = string R(A) with the character at index R(B) (from 1) replaced by character R(C)`;
/// throws `ErOutOfRange` (`Out of string range`).
pub const STRSET: u8 = EXT_BASE + 13;
/// `R(A) = a dynamic array of the C values R(B), R(B+1), ..`.
pub const MKARR: u8 = EXT_BASE + 14;
/// `R(A) = a set of the C pairs (lo, hi) at R(B), R(B+1), ..`: every ordinal of each range.
pub const MKSET: u8 = EXT_BASE + 15;
/// `R(A) = ordinal R(B) in set R(C)`.
pub const IN: u8 = EXT_BASE + 16;
/// Throw `R(A)`: the `Value::Exc` a handler received.
pub const THROW: u8 = EXT_BASE + 17;
/// A handler starts: `R(A)` (a `Value::Exc`) becomes the exception `ExceptionType`,
/// `ExceptionParam` and `RaiseLastException` refer to.
pub const CATCH: u8 = EXT_BASE + 18;
/// `R(A) = R(B) is an instance of host class K(aux)` (a `Value::Str` with the class name). Two
/// words.
pub const ISCLS: u8 = EXT_BASE + 19;
/// `R(A) = R(B)` when it is nil or an instance of host class `K(aux)`, else throws
/// `erInterfaceNotSupported`. Two words.
pub const ASCLS: u8 = EXT_BASE + 20;
/// `R(A) = character R(C) of string R(B)` (from 1); throws `ErOutOfRange`.
pub const STRGET: u8 = EXT_BASE + 21;
/// `R(A) = the length of R(B)`: a string in characters, an array in elements, nil 0.
pub const LENGTH: u8 = EXT_BASE + 22;
/// `R(A) = R(A) with length R(B)`: a dynamic array is copied when others share it, new elements
/// are copies (as `COPY`) of `R(C)`; a string is padded with `#0`.
pub const SETLEN: u8 = EXT_BASE + 23;
/// `R(A) = set R(A) with (aux 1) or without (aux 0) ordinal R(B)`. Two words.
pub const SETBIT: u8 = EXT_BASE + 24;
/// `R(A) = not R(B)` of a boolean (`NOT` is the integer or `Variant` form).
pub const NOTB: u8 = EXT_BASE + 25;
/// `BITS` on two booleans. Two words.
pub const BOOLBITS: u8 = EXT_BASE + 26;
/// `R(A) = R(B) op R(C)` on sets: union (aux 0), difference (1) or intersection (2). Two words.
pub const SETOP: u8 = EXT_BASE + 27;
/// `MKARR` for a static array: the array is copied by value.
pub const MKSTATIC: u8 = EXT_BASE + 28;
/// `SETLEN` of a string.
pub const SETSTRLEN: u8 = EXT_BASE + 29;
/// Only in standalone code: the body of library function `aux` of a standalone program. Two words.
pub const LIBCALL: u8 = EXT_BASE + 30;
/// Only in standalone code: gives every global its initial value.
pub const INITGLOBALS: u8 = EXT_BASE + 31;
/// Throws `erNullVariantError` when `R(A)` is Null.
pub const NOTNULL: u8 = EXT_BASE + 32;
/// Add the C values R(B), R(B+1), .. to the end of array R(A).
pub const APPEND: u8 = EXT_BASE + 33;
/// Array R(A), which nothing else holds, becomes a record with the same fields.
pub const TORECORD: u8 = EXT_BASE + 34;
/// `R(A) = a new exception` with the message R(B).
pub const NEWEXC: u8 = EXT_BASE + 35;
/// `R(A) = R(B)` and `R(C)` are the same: equal scalars of one kind, or one object.
pub const SAME: u8 = EXT_BASE + 36;
/// Continue at `aux` when R(A) is nil (or Null when B is 2) as B bit 0 says. Two words.
pub const BRNIL: u8 = EXT_BASE + 37;
/// Continue at `aux` when R(A) and R(B) are the same as C says. Two words.
pub const BRSAME: u8 = EXT_BASE + 38;
/// `R(A) = R(B)[R(C) : R(C+1)]` of a string or an array: counted from 0, clamped, nil is the end.
pub const SLICE: u8 = EXT_BASE + 39;
/// `R(A) = the integers R(B) .. R(C)` (end exclusive) that a set can hold, as an array.
pub const RANGE: u8 = EXT_BASE + 40;
/// `R(A) = a set of the ordinals in array R(B)`.
pub const SETFROM: u8 = EXT_BASE + 41;
/// `R(A) = a set of the C ordinals R(B), R(B+1), ..`.
pub const SETOF: u8 = EXT_BASE + 42;
/// `R(A) = an array of R(B) copies (as `COPY`) of R(C)`.
pub const FILLED: u8 = EXT_BASE + 43;
/// `R(A) = text R(B) repeated R(C) times`.
pub const REPEAT: u8 = EXT_BASE + 44;
/// `R(A) = the text of the C character codes R(B), R(B+1), ..`.
pub const UNITS: u8 = EXT_BASE + 45;
/// `R(A) = the code of the UTF-16 unit at index R(C) (from 0) of text R(B)`.
pub const UNITAT: u8 = EXT_BASE + 46;
/// `R(A) = R(B) rounded to the nearest whole number, halves away from zero`.
pub const ROUND: u8 = EXT_BASE + 47;
/// `R(A) = R(B) op K(aux)` with the [`Bits`] operation C, on integers or booleans. Two words.
pub const BITSK: u8 = EXT_BASE + 48;
/// Give the array in `A` itself `R[B]` elements, new ones as `R[C]`.
pub const RESIZE: u8 = EXT_BASE + 49;
/// `R(A) = R(B) is a host object of the class named R(C) or of one that extends it`.
pub const ISOF: u8 = EXT_BASE + 50;

/// Whether `op` is followed by an auxiliary word.
pub const fn has_aux(op: u8) -> bool {
    matches!(
        op,
        LDGLOB | STGLOB | BITS | FIELD | SETFIELD | REFFLD | REFGLOB | ISCLS | ASCLS | SETBIT | BOOLBITS | SETOP | LIBCALL | BRNIL | BRSAME | BITSK
    )
}

/// The conversions of [`CONV`]. The integer kinds cut to that many bits (`Byte(300)` is 44).
/// From a `Variant`, numbers convert between each other, strings to numbers and back, and
/// booleans to integers.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Conv {
    U8,
    I8,
    U16,
    I16,
    U32,
    I32,
    I64,
    /// `Single`: a float rounded to 32 bits.
    F32,
    /// `Double` / `Extended`
    F64,
    /// `Currency`: a float rounded to 4 decimals.
    Currency,
    Bool,
    /// The character with this code, or the only character of a string.
    Char,
    /// A character or any `Variant` to a string.
    Str,
    /// The code of a character, the ordinal of a boolean, or an integer as it is.
    Ord,
    /// `Ord` of a value known to be a boolean.
    OrdBool,
    /// `Ord` of a value known to be a character.
    OrdChar,
    /// A character from a `Variant` that holds a character or a string.
    CharOf,
}

impl Conv {
    pub const ALL: [Conv; 17] = [
        Conv::U8,
        Conv::I8,
        Conv::U16,
        Conv::I16,
        Conv::U32,
        Conv::I32,
        Conv::I64,
        Conv::F32,
        Conv::F64,
        Conv::Currency,
        Conv::Bool,
        Conv::Char,
        Conv::Str,
        Conv::Ord,
        Conv::OrdBool,
        Conv::OrdChar,
        Conv::CharOf,
    ];
    pub fn from_u8(c: u8) -> Conv {
        Conv::ALL[c as usize]
    }
}

/// The operations of [`BITS`].
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bits {
    And,
    Or,
    Xor,
    /// The count is cut to 6 bits.
    Shl,
    /// Fills with zeros (the operand is first seen as unsigned in its own width, which the
    /// compiler's `CONV` has done).
    Shr,
}

impl Bits {
    pub fn from_u32(n: u32) -> Bits {
        [Bits::And, Bits::Or, Bits::Xor, Bits::Shl, Bits::Shr][n as usize]
    }
}

/// Added to the kind of an exception to give the `code` that compiled programs store.
pub const USER_BASE: i64 = 0x5041_5300;

/// The global that holds the exception a handler received.
pub const EXCEPTION_GLOBAL: &str = "pas.exc";
