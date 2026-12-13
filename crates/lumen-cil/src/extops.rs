//! The CIL extension opcodes in the shared bytecode (`lumen_vm::bytecode`, range
//! [`EXT_BASE`]`..=255`): what the translator emits beyond the core ops, for the runtime's
//! `Lang::ext` / `ext_fast` to execute.
//!
//! # Reserved ranges
//!
//! The 128 extension opcodes are split by area so that agents extending the runtime add ops
//! without colliding. Every area adds its ops inside its range, extends [`len`] and [`name`], and
//! documents them in its own module; nothing outside a range is touched.
//!
//! | range | owner | content |
//! |---|---|---|
//! | `128..=159` | P0 foundation | typed arithmetic, conversions, comparisons, static fields |
//! | `160..=175` | P1-1 objects | `newobj`, `ldfld` / `stfld`, `castclass` / `isinst`, `box` / `unbox`, arrays, `ldtoken`, virtual and interface calls |
//! | `176..=191` | P1-2 value types, pointers | struct copies, `ldflda` / `ldelema` / `ldloca`, `ldind` / `stind`, `initobj` / `cpobj` / `sizeof`, `calli` |
//! | `192..=207` | P1-3 exceptions | `throw`, `rethrow`, `leave`, `endfinally`, `endfilter`, runtime-raised exceptions |
//! | `208..=223` | P1-4 generics | dictionary lookups, generic virtual methods, static abstract calls |
//! | `224..=239` | P1-5 delegates and async | `ldftn` / `ldvirtftn`, delegate invoke, runtime-async awaits |
//! | `240..=247` | P1-6 corelib | intrinsics the base library needs inline |
//! | `248..=253` | P1-7 tests | diagnostic ops |
//! | `254` | debugger | [`TRAP`] (see `lumen_vm::bytecode::debug`) |
//! | `255` | shared VM | `BREAK`, reserved by `lumen_vm` |
//!
//! # Encoding
//!
//! Every op is an `Abc` word (`R(x)` is register `x` of the frame) optionally followed by one
//! auxiliary word. [`len`] gives the word count of each. The builder does not verify extension
//! operands; the translator reserves every register an op names.
//!
//! # P0 ops
//!
//! | op | words | semantics |
//! |---|---|---|
//! | [`ADD_I4`] `A B C` | 1 | `R(A) = R(B) + R(C)` on `int32`, wrapping |
//! | [`SUB_I4`] `A B C` | 1 | likewise `-` |
//! | [`MUL_I4`] `A B C` | 1 | likewise `*` |
//! | [`ARITH`] `A B C` | 2 | `R(A) = R(B) <aux> R(C)`; aux is an [`AOp`] (unary ops ignore `C`); operands dispatch on their tags (`int32`, `int64`, `native int`, floats), exactly as ECMA-335 III.1.5 |
//! | [`CONV`] `A B` | 2 | `R(A) = conv(R(B))`; aux encodes the target and the `.ovf` / `.un` flags ([`conv`]) |
//! | [`CMP`] `A B C` | 2 | `R(A) = R(B) <aux> R(C)` as `int32` 0 / 1; aux is a [`Cond`] |
//! | [`LDSFLD`] `A` | 2 | `R(A) =` static field `aux` (a `FieldId`), running the type's `.cctor` first when pending |
//! | [`STSFLD`] `A` | 2 | static field `aux` `= R(A)` |
//!
//! Not extension ops: comparisons that produce a value for `ceq` / `clt` / `cgt` and the
//! signed compare-and-branch family use the core `Eq` / `Lt` / ... and `JumpIfLt` / ... ops
//! (`Lang::compare_fast` knows every numeric pairing); `int64` and `float64` `+ - *` use the core
//! arithmetic ops (`HAS_INT`: `arith_int` wraps, which is `int64` CIL arithmetic).

use lumen_vm::bytecode::EXT_BASE;

pub const ADD_I4: u8 = EXT_BASE;
pub const SUB_I4: u8 = EXT_BASE + 1;
pub const MUL_I4: u8 = EXT_BASE + 2;
pub const ARITH: u8 = EXT_BASE + 3;
pub const CONV: u8 = EXT_BASE + 4;
pub const CMP: u8 = EXT_BASE + 5;
pub const LDSFLD: u8 = EXT_BASE + 6;
pub const STSFLD: u8 = EXT_BASE + 7;

/// P1-5 delegates and async (`224..=239`), documented in `delegates` and `async_rt`.
pub const LDFTN: u8 = 224;
pub const LDVIRTFTN: u8 = 225;
pub const NEWDELEGATE: u8 = 226;
pub const AWAIT: u8 = 227;
pub const ASYNC_START: u8 = 228;
pub const ASYNC_RET: u8 = 229;
pub const ASYNC_CALL: u8 = 230;

// ---- P1-2: value types, pointers (176..=191) ----------------------------------------------
//
// Every op is two words (the aux word follows). `R(A)`, `R(B)`, `R(C)` are registers.

/// `R(A) = *R(B)` read as the [`ind`] kind `aux`.
pub const LDIND: u8 = 176;
/// `*R(A) = R(B)` written as the [`ind`] kind `aux`.
pub const STIND: u8 = 177;
/// `R(A) = *R(B)` of the struct type `aux` (a copy).
pub const LDOBJ: u8 = 178;
/// `*R(A) = R(B)` of the struct type `aux`.
pub const STOBJ: u8 = 179;
/// `*R(A) = *R(B)` of the struct type `aux`.
pub const CPOBJ: u8 = 180;
/// Zero `*R(A)` in place; `aux` is the struct type, `u32::MAX` when it is a scalar or reference.
pub const INITOBJ: u8 = 181;
/// `R(A) =` a zeroed instance of the struct type `aux`.
pub const ZERO: u8 = 182;
/// `R(A) =` an independent copy of the value `R(B)` (a struct is cloned, anything else is moved).
pub const COPYVAL: u8 = 183;
/// Copy the struct `R(B)` into the existing struct `R(A)` (the identity of `R(A)` is kept).
pub const COPYINTO: u8 = 184;
/// `R(A) = &R(B).field` (`aux` is the `FieldId`).
pub const LDFLDA: u8 = 185;
/// `R(A) = R(B).field` through a struct, a managed pointer or an unmanaged one (`aux`: `FieldId`).
pub const LDFLDV: u8 = 186;
/// `R(A).field = R(B)`; a non-zero `C` stores a struct with value semantics.
pub const STFLDV: u8 = 187;
/// Unmanaged memory: the [`raw`] sub-operation in the low byte of `aux`.
pub const RAW: u8 = 188;
/// Pointer arithmetic and reinterpretation: the [`ptr`] sub-operation in the low byte of `aux`.
pub const PTROP: u8 = 189;
/// `R(A) = &` static field `aux`.
pub const LDSFLDA: u8 = 190;
/// `R(A) = &R(B)[R(C)]`; `aux` is the element type (`u32::MAX` for scalars and references).
pub const LDELEMA: u8 = 191;

/// Access kinds of [`LDIND`] / [`STIND`]: the width and signedness of the memory operand.
pub mod ind {
    pub const I1: u32 = 0;
    pub const U1: u32 = 1;
    pub const I2: u32 = 2;
    pub const U2: u32 = 3;
    pub const I4: u32 = 4;
    pub const U4: u32 = 5;
    pub const I8: u32 = 6;
    pub const R4: u32 = 7;
    pub const R8: u32 = 8;
    /// `native int` / unmanaged pointer.
    pub const I: u32 = 9;
    /// An object reference.
    pub const REF: u32 = 10;
}

/// Sub-operations of [`RAW`]; the block size or element size is in `aux >> 8`.
pub mod raw {
    /// `R(A) =` a zeroed block of `aux >> 8` bytes (the anchor that owns the memory).
    pub const NEW: u32 = 0;
    /// `R(A) =` the address of the block in `R(B)`.
    pub const ADDR: u32 = 1;
    /// `R(A) =` the address of a new zeroed block of `R(B)` bytes, owned by register `C`.
    pub const ALLOC: u32 = 2;
}

/// Sub-operations of [`PTROP`]; the element size is in `aux >> 8`.
pub mod ptr {
    /// `R(A) =` a pointer to the cell in `R(B)`.
    pub const CELL: u32 = 0;
    /// `R(A) = R(B) + R(C)` elements.
    pub const ADD: u32 = 1;
    /// `R(A) = R(B) + R(C)` bytes.
    pub const ADD_BYTES: u32 = 2;
    /// `R(A) = R(C) - R(B)` in bytes.
    pub const BYTE_OFFSET: u32 = 3;
    /// `R(A) = R(B)` is null.
    pub const IS_NULL: u32 = 4;
    /// `R(A) =` whether `R(B)` and `R(C)` are the same location.
    pub const ARE_SAME: u32 = 5;
    /// `R(A) =` the function value of the tagged function pointer in `R(B)` (`calli`).
    pub const FUNC: u32 = 6;
}

/// The debugger's trap (only in debugging twins; `lumen_vm::bytecode::debug::trap_op`).
pub const TRAP: u8 = 254;

/// First opcode of each area's range.
pub mod range {
    use super::EXT_BASE;
    pub const P0: (u8, u8) = (EXT_BASE, 159);
    pub const OBJECTS: (u8, u8) = (160, 175);
    pub const VALUE_TYPES: (u8, u8) = (176, 191);
    pub const EXCEPTIONS: (u8, u8) = (192, 207);
    pub const GENERICS: (u8, u8) = (208, 223);
    pub const DELEGATES_ASYNC: (u8, u8) = (224, 239);
    pub const COREEXT: (u8, u8) = (240, 247);
    pub const TESTS: (u8, u8) = (248, 253);
}

/// Words of the extension instruction `op` (for `Lang::ext_len`); 1 for an opcode no area
/// defines yet.
pub const fn len(op: u8) -> usize {
    match op {
        ARITH | CONV | CMP | LDSFLD | STSFLD => 2,
        LDFTN | LDVIRTFTN | NEWDELEGATE | AWAIT | ASYNC_START | ASYNC_RET | ASYNC_CALL => 2,
        LDIND..=LDELEMA => 2,
        _ => 1,
    }
}

/// The name of an extension opcode (disassembly).
pub const fn name(op: u8) -> Option<&'static str> {
    Some(match op {
        ADD_I4 => "AddI4",
        SUB_I4 => "SubI4",
        MUL_I4 => "MulI4",
        ARITH => "Arith",
        CONV => "Conv",
        CMP => "Cmp",
        LDSFLD => "LdSFld",
        STSFLD => "StSFld",
        LDFTN => "LdFtn",
        LDVIRTFTN => "LdVirtFtn",
        NEWDELEGATE => "NewDelegate",
        AWAIT => "Await",
        ASYNC_START => "AsyncStart",
        ASYNC_RET => "AsyncRet",
        ASYNC_CALL => "AsyncCall",
        LDIND => "LdInd",
        STIND => "StInd",
        LDOBJ => "LdObj",
        STOBJ => "StObj",
        CPOBJ => "CpObj",
        INITOBJ => "InitObj",
        ZERO => "Zero",
        COPYVAL => "CopyVal",
        COPYINTO => "CopyInto",
        LDFLDA => "LdFldA",
        LDFLDV => "LdFldV",
        STFLDV => "StFldV",
        RAW => "Raw",
        PTROP => "PtrOp",
        LDSFLDA => "LdSFldA",
        LDELEMA => "LdElemA",
        TRAP => "Trap",
        _ => return None,
    })
}

/// The operation of an [`ARITH`] op (its aux word).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum AOp {
    Add,
    Sub,
    Mul,
    Div,
    DivUn,
    Rem,
    RemUn,
    And,
    Or,
    Xor,
    Shl,
    Shr,
    ShrUn,
    Neg,
    Not,
    AddOvf,
    AddOvfUn,
    SubOvf,
    SubOvfUn,
    MulOvf,
    MulOvfUn,
}

impl AOp {
    pub const ALL: [AOp; 21] = [
        AOp::Add,
        AOp::Sub,
        AOp::Mul,
        AOp::Div,
        AOp::DivUn,
        AOp::Rem,
        AOp::RemUn,
        AOp::And,
        AOp::Or,
        AOp::Xor,
        AOp::Shl,
        AOp::Shr,
        AOp::ShrUn,
        AOp::Neg,
        AOp::Not,
        AOp::AddOvf,
        AOp::AddOvfUn,
        AOp::SubOvf,
        AOp::SubOvfUn,
        AOp::MulOvf,
        AOp::MulOvfUn,
    ];

    pub fn from_u32(n: u32) -> Option<AOp> {
        Self::ALL.get(n as usize).copied()
    }

    pub fn is_unary(self) -> bool {
        matches!(self, AOp::Neg | AOp::Not)
    }
}

/// The condition of a [`CMP`] op (its aux word). The `Un` forms are unsigned for integers and
/// references, and true on unordered operands for floats.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Cond {
    Eq,
    Ne,
    Lt,
    LtUn,
    Le,
    LeUn,
    Gt,
    GtUn,
    Ge,
    GeUn,
}

impl Cond {
    pub const ALL: [Cond; 10] =
        [Cond::Eq, Cond::Ne, Cond::Lt, Cond::LtUn, Cond::Le, Cond::LeUn, Cond::Gt, Cond::GtUn, Cond::Ge, Cond::GeUn];

    pub fn from_u32(n: u32) -> Option<Cond> {
        Self::ALL.get(n as usize).copied()
    }
}

/// The aux word of a [`CONV`] op: target in the low byte, flags above.
pub mod conv {
    pub const I1: u32 = 0;
    pub const I2: u32 = 1;
    pub const I4: u32 = 2;
    pub const I8: u32 = 3;
    pub const U1: u32 = 4;
    pub const U2: u32 = 5;
    pub const U4: u32 = 6;
    pub const U8: u32 = 7;
    pub const I: u32 = 8;
    pub const U: u32 = 9;
    pub const R4: u32 = 10;
    pub const R8: u32 = 11;
    /// `conv.r.un`: an unsigned integer to a float (`R8`).
    pub const R_UN: u32 = 12;
    /// The `.ovf` forms: throw `OverflowException` when the value does not fit.
    pub const OVF: u32 = 1 << 8;
    /// The `.un` forms: the source integer is unsigned.
    pub const UN: u32 = 1 << 9;
}
