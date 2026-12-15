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

/// P1-1 objects (`160..=175`). Operands are registers; `aux` is the second word.
///
/// | op | words | semantics |
/// |---|---|---|
/// | [`NEWOBJ`] `A` | 2 | `R(A) =` a zeroed instance of type `aux` (the constructor is a separate call) |
/// | [`LDFLD`] `A B` | 2 | `R(A) =` field of object `R(B)` (or of the value `R(B)` points at, see [`field_aux`]) |
/// | [`STFLD`] `A B` | 2 | field of `R(A)` `= R(B)` |
/// | [`LDVIRT`] `A B` | 2 | `R(A) =` the method that virtual method `aux` runs on `R(B)`; a value-type target gets `R(A+1)` rewritten to a pointer to the boxed value |
/// | [`CASTCLASS`] `A B` | 2 | `R(A) = R(B)` when it is null or an instance of type `aux`, else `InvalidCastException` |
/// | [`ISINST`] `A B` | 2 | `R(A) = R(B)` when it is an instance of type `aux`, else null |
/// | [`NEWARR`] `A B` | 2 | `R(A) =` a zeroed array of type `aux` with `R(B)` elements |
/// | [`LDELEM`] `A B C` | 2 | `R(A) = R(B)[R(C)]`; `aux` is the element [`Store`](crate::types::Store) |
/// | [`STELEM`] `A B C` | 2 | `R(A)[R(B)] = R(C)`; `aux` is the store, [`ELEM_CHECKED`] for `stelem.ref` |
/// | [`LDLEN`] `A B` | 1 | `R(A) =` length of `R(B)` as `native int` |
/// | [`BOX`] `A B` | 2 | `R(A) =` a box of type `aux` holding `R(B)` |
/// | [`UNBOX`] `A B` | 2 | `R(A) =` the value of type `aux` in box `R(B)` |
/// | [`NULLCHK`] `A` | 1 | `NullReferenceException` when `R(A)` is null |
/// | [`NEWMDARR`] `A B` | 2 | `R(A) =` a zeroed multi-dimensional array of type `aux` with the lengths in `R(B)..` |
/// | [`MDELEM`] `A B C` | 2 | element of array `R(B)` at the indices in `R(C)..`; `aux` is `rank | store << 8 | `[`MD_SET`]; a set stores `R(A)` |
/// | [`INITARR`] `A` | 2 | copy the data of RVA field `aux` into array `R(A)` |
pub const NEWOBJ: u8 = 160;
pub const LDFLD: u8 = 161;
pub const STFLD: u8 = 162;
pub const LDVIRT: u8 = 163;
pub const CASTCLASS: u8 = 164;
pub const ISINST: u8 = 165;
pub const NEWARR: u8 = 166;
pub const LDELEM: u8 = 167;
pub const STELEM: u8 = 168;
pub const LDLEN: u8 = 169;
pub const BOX: u8 = 170;
pub const UNBOX: u8 = 171;
pub const NULLCHK: u8 = 172;
pub const NEWMDARR: u8 = 173;
pub const MDELEM: u8 = 174;
pub const INITARR: u8 = 175;

/// `STELEM` aux flag: check the stored object against the array's element type.
pub const ELEM_CHECKED: u32 = 1 << 8;
/// `MDELEM` aux flag: a store rather than a load.
pub const MD_SET: u32 = 1 << 16;
/// P1-3 exceptions (`192..=207`).
/// `throw`: `R(A)` is the exception (null: `NullReferenceException`). Starts a new stack trace.
pub const THROW: u8 = 192;
/// `rethrow`: `R(A)` is the exception of the enclosing catch; its stack trace is kept.
pub const RETHROW: u8 = 193;
/// The first instruction of a try region's catch entry (the `PushHandler` target): `R(A)` holds
/// the exception, aux is the region index. Searches for a catching clause when the exception is
/// new (first pass, running filters), then continues at the clause the second pass selects, or
/// keeps unwinding.
pub const EH_ENTER: u8 = 194;
/// `endfinally` / `endfault`: `R(A)` is the finally's continuation (a `leave` target index, or
/// -1 to keep unwinding `R(B)`), aux the finally index.
pub const ENDFINALLY: u8 = 195;
/// `endfilter` of a filter proto, before its `Return`: copies the filter's registers `0..aux`
/// (the arguments and locals of the method it belongs to) back into the frame that owns them.
pub const ENDFILTER: u8 = 196;
/// `MDELEM` aux flag: the address of the element rather than its value.
pub const MD_ADDR: u32 = 1 << 17;

/// P1-2 value types and pointers (`176..=191`). Structs live inline at their CoreCLR offsets;
/// a struct value on the stack is a `Ptr` to its bytes. Operands are registers.
///
/// | op | words | semantics |
/// |---|---|---|
/// | [`FRAME`] `A` | 2 | `R(A) =` the frame's storage anchor: a zeroed block of block type `aux` on the runtime's frame stack (an object with [`FRAME_HEAP`]) |
/// | [`FRAME_END`] `A` | 2 | release the frame stack down to the anchor `R(A)` and the references of block type `aux`; with [`FRAME_TRIM`] only drop what deeper frames left (an exception was caught) |
/// | [`LEA`] `A B` | 2 | `R(A) =` pointer to byte `aux` of the block anchored by `R(B)` |
/// | [`COPY`] `A B` | 2 | copy the struct of type `aux` at `R(B)` to `R(A)`, counting and releasing the references |
/// | [`ZERO`] `A` | 2 | zero the struct of type `aux` at `R(A)` |
/// | [`LDIND`] `A B` | 2 | `R(A) =` the value at pointer `R(B)`, stored as [`Store`](crate::types::Store) `aux` |
/// | [`STIND`] `A B` | 2 | the value at pointer `R(A)` `= R(B)` stored as `aux` |
/// | [`ADDR`] `A B` | 2 | `R(A) =` pointer to the field `aux` ([`field_aux`](crate::objects::field_aux)) of `R(B)` |
/// | [`LDELEMA`] `A B C` | 2 | `R(A) =` pointer to element `R(C)` of array `R(B)` |
/// | [`BOXV`] `A B` | 2 | `R(A) =` a box of struct type `aux` holding the struct at `R(B)` |
/// | [`UNBOXV`] `A B` | 2 | `R(A) =` pointer to the value in box `R(B)` when it is of type `aux` |
/// | [`RETV`] `A B` | 2 | `R(A) =` pointer to the return buffer holding a copy of the struct of type `aux` at `R(B)` |
/// | [`TAKE`] `A B` | 2 | move the struct of type `aux` out of the return buffer `R(B)` into `R(A)` |
/// | [`LDSFLDA`] `A` | 2 | `R(A) =` pointer to the storage of static field `aux` |
/// | [`LOCALLOC`] `A B` | 2 | `R(A) =` pointer to `R(B)` zeroed bytes released with the frame |
/// | [`FNPTR`] `A B` | 2 | `R(A) =` the function a function pointer `R(B)` names; with `aux` = site + 1, the native function at the address `R(B)` called through unmanaged `calli` site `aux - 1` (`pinvoke::register_calli`) |
pub const FRAME: u8 = 176;
pub const FRAME_END: u8 = 177;
pub const LEA: u8 = 178;
pub const COPY: u8 = 179;
pub const ZERO: u8 = 180;
pub const LDIND: u8 = 181;
pub const STIND: u8 = 182;
pub const ADDR: u8 = 183;
pub const LDELEMA: u8 = 184;
pub const BOXV: u8 = 185;
pub const UNBOXV: u8 = 186;
pub const RETV: u8 = 187;
pub const TAKE: u8 = 188;
pub const LDSFLDA: u8 = 189;
pub const LOCALLOC: u8 = 190;
pub const FNPTR: u8 = 191;

/// `FRAME` aux flag: the block is an object (kept alive by the anchor) rather than frame-stack
/// memory, for bodies that are suspended and resumed out of order.
pub const FRAME_HEAP: u32 = 1 << 31;
/// `FRAME_END` aux flag: see [`FRAME_END`].
pub const FRAME_TRIM: u32 = 1 << 30;
/// LDIND aux flags: an atomic read-modify-write of the location R(B), operand R(C) (R(C+1) is
/// the comparand of a compare-exchange). The result is the old value, or the new one for ATOMIC_ADD.
pub const ATOMIC_XCHG: u32 = 1 << 24;
pub const ATOMIC_ADD: u32 = 1 << 25;
pub const ATOMIC_CAS: u32 = 1 << 26;
/// For single COPY, ZERO and TAKE, nonzero C is the byte size of a reference-free
/// struct. BLOCK and ELEMS use C as a register instead.
/// COPY / ZERO aux: a block operation, memmove(R(A), R(B), R(C)) / memset(R(A), R(B), R(C)).
pub const BLOCK: u32 = 1 << 31;
/// `COPY` aux flag: copy `R(C)` consecutive elements of the type in the low bits (`memmove` that
/// counts the references of each element).
pub const ELEMS: u32 = 1 << 29;

/// P1-5 delegates and async (`224..=239`), documented in `delegates` and `async_rt`.
pub const LDFTN: u8 = 224;
pub const LDVIRTFTN: u8 = 225;
pub const NEWDELEGATE: u8 = 226;
pub const AWAIT: u8 = 227;
pub const ASYNC_START: u8 = 228;
pub const ASYNC_RET: u8 = 229;
pub const ASYNC_CALL: u8 = 230;

/// Interior-pointer pinning (see `docs/languages/csharp.md`): `XFER A B` copies the objects held
/// by the pin registers `R(A)..R(A+B)` to the transfer list; `ADOPT A` moves the transfer list
/// into pin register `R(A)` (one object, or an `object[]` of them).
pub const XFER: u8 = 240;
pub const ADOPT: u8 = 241;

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
        ARITH | CONV | CMP | LDSFLD | STSFLD | EH_ENTER | ENDFINALLY | ENDFILTER => 2,
        NEWOBJ | LDFLD | STFLD | LDVIRT | CASTCLASS | ISINST | NEWARR | LDELEM | STELEM | BOX | UNBOX | NEWMDARR | MDELEM | INITARR => 2,
        FRAME..=FNPTR => 2,
        LDFTN | LDVIRTFTN | NEWDELEGATE | AWAIT | ASYNC_START | ASYNC_RET | ASYNC_CALL => 2,
        crate::generics::GLOOKUP | crate::generics::GLDSFLD | crate::generics::GSTSFLD | crate::generics::GVMTARGET => 2,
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
        NEWOBJ => "NewObj",
        LDFLD => "LdFld",
        STFLD => "StFld",
        LDVIRT => "LdVirt",
        CASTCLASS => "CastClass",
        ISINST => "IsInst",
        NEWARR => "NewArr",
        LDELEM => "LdElem",
        STELEM => "StElem",
        LDLEN => "LdLen",
        BOX => "Box",
        UNBOX => "Unbox",
        NULLCHK => "NullChk",
        NEWMDARR => "NewMdArr",
        MDELEM => "MdElem",
        INITARR => "InitArr",
        FRAME => "Frame",
        FRAME_END => "FrameEnd",
        LEA => "Lea",
        COPY => "Copy",
        ZERO => "Zero",
        LDIND => "LdInd",
        STIND => "StInd",
        ADDR => "Addr",
        LDELEMA => "LdElemA",
        BOXV => "BoxV",
        UNBOXV => "UnboxV",
        RETV => "RetV",
        TAKE => "Take",
        LDSFLDA => "LdSFldA",
        LOCALLOC => "LocAlloc",
        FNPTR => "FnPtr",
        LDFTN => "LdFtn",
        LDVIRTFTN => "LdVirtFtn",
        NEWDELEGATE => "NewDelegate",
        AWAIT => "Await",
        ASYNC_START => "AsyncStart",
        ASYNC_RET => "AsyncRet",
        ASYNC_CALL => "AsyncCall",
        crate::generics::GLOOKUP => "GLookup",
        crate::generics::GLDSFLD => "GLdSFld",
        crate::generics::GSTSFLD => "GStSFld",
        crate::generics::GVMTARGET => "GvmTarget",
        THROW => "Throw",
        RETHROW => "Rethrow",
        EH_ENTER => "EhEnter",
        ENDFINALLY => "EndFinally",
        ENDFILTER => "EndFilter",
        XFER => "Xfer",
        ADOPT => "Adopt",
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
    Abs,
    Min,
    Max,
    IsNaN,
    ToBits,
    FromBits,
}

impl AOp {
    pub const ALL: [AOp; 27] = [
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
        AOp::Abs,
        AOp::Min,
        AOp::Max,
        AOp::IsNaN,
        AOp::ToBits,
        AOp::FromBits,
    ];

    pub fn from_u32(n: u32) -> Option<AOp> {
        Self::ALL.get(n as usize).copied()
    }

    pub fn is_unary(self) -> bool {
        matches!(self, AOp::Neg | AOp::Not | AOp::Abs | AOp::IsNaN | AOp::ToBits | AOp::FromBits)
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
