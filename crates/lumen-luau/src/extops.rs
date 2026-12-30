//! Luau's extension opcodes in the shared bytecode (`lumen_vm::bytecode`, range
//! [`EXT_BASE`]`..=255`): what the compiler (`compile`) emits beyond the core ops, for the
//! runtime's `Lang::ext` to execute.
//!
//! Every op is an `Abc` word (`R(x)` is register `x` of the frame, `K(x)` constant `x`),
//! optionally followed by one auxiliary word. The builder does not verify extension operands;
//! the compiler reserves every register they name in the frame.
//!
//! | op | words | semantics |
//! |---|---|---|
//! | [`NEW_TABLE`] `A` | 2 | `R(A) = {}`; aux: array size hint in bits 16..32, hash size hint in bits 0..16 (saturated) |
//! | [`NEW_FIELDS`] `A B C` | 2 | `R(A) = {}` with the value `R(B + 2 * i + 1)` under the name `R(B + 2 * i)`, for `i in 0..C`; the names are the same each time; `K(aux)`: a table of the instruction's own, for how the tables are laid out |
//! | [`SET_LIST`] `A B C` | 2 | `R(A)[aux + i] = R(B + i)` for `i in 0..C-1` (raw stores); `C == 0`: up to the top (after a multret call or `...`); aux: the first array index (1-based) |
//! | [`TO_STRING`] `A B` | 1 | `R(A) = tostring(R(B))` as string interpolation converts (`luaL_tolstring`, honouring `__tostring`, which must return a string) |
//! | [`NEW_CLASS`] `A B C` | 2 | `R(A) = K(aux)`, the class object the declaration starts from (see `CompileTarget::class_const`), open when bit 0 of `C` is set; with a superclass `R(B)` (`B != 255`) a new class flattening `R(B)` and `K(aux)` (`luaR_inheritclass`) |
//! | [`CLASS_METHOD`] `A B C` | 2 | store the function `R(C)` as a method of the class `R(A)`: public (`B` = [`VIS_PUBLIC`]) under the name `K(aux)`, private under private method index `aux` |
//! | [`DEFINE`] `A B C` | 1 | store the function `R(C)` as the public method `R(B)` of the class `R(A)` |
//! | [`GET_PRIVATE`] `A B C` | 2 | `R(A) =` the private member of `R(B)` declared by the class `R(C)`; aux: the index among that class's own private fields (or private methods with bit 8), bit 9 ([`PRIVATE_NAMECALL`]) also sets `R(A + 1) = R(B)` |
//! | [`SET_PRIVATE`] `A B C` | 2 | store `R(A)` in the private field of `R(B)` declared by the class `R(C)`; aux as for [`GET_PRIVATE`] |
//! | [`GET_IMPORT`] `A C` | 2 | `R(A) =` the global `K(aux + 1)`, indexed by `K(aux + 2)` and `K(aux + 3)` for `C` = 2, 3 (`luaV_getimport`); `K(aux)` caches the value resolved when the chunk was loaded into a safe environment, used while the closure's environment stays safe |
//! | [`COVERAGE`] | 1 | count one execution of this instruction for `Runtime::coverage` (compiled in only with `Options::coverage_level`) |
//! | [`GET_ENV`] `A` | 1 | `R(A) =` the environment of the running function, as `getfenv(1)` gives it |
//! | [`GET_UDATA_FIELD`] `A B C` | 2 | `R(A) = R(B)[K(aux)]` for `R(B)`, a parameter annotated with host userdata type `C` (`Options::userdata_types`): in native code `Runtime::userdata_access` may answer first (upstream's codegen `userdataAccess` hook); otherwise, and always in the interpreter, an ordinary field read |
//!
//! A class declaration compiles to `NEW_CLASS`, a copy of the class into a hidden local (the
//! `C` operand of private accesses in methods), then one `CLASS_METHOD` per method, each closure
//! created right before it so methods capture the finished class. Instantiation (`C { x = 1 }`,
//! `C(...)`) is an ordinary `Call` on the class object, and public member access ordinary
//! indexing.
//!
//! Not extension ops: comparisons use only `Eq` / `Ne` / `Lt` / `Le` (`a > b` compiles as
//! `b < a`, `a >= b` as `b <= a`, after evaluating `a` then `b`; `Ne` is `not (a == b)`);
//! `typeof` and the standard library are natives; generic `for` over `pairs` / `ipairs` / `next`
//! / tables takes the core `ForGenCall` with `Lang::iter_prep` / `iter_next` fast paths.

use lumen_vm::bytecode::EXT_BASE;

pub const NEW_TABLE: u8 = EXT_BASE;
pub const SET_LIST: u8 = EXT_BASE + 1;
pub const TO_STRING: u8 = EXT_BASE + 2;
pub const NEW_CLASS: u8 = EXT_BASE + 3;
pub const CLASS_METHOD: u8 = EXT_BASE + 4;
pub const GET_PRIVATE: u8 = EXT_BASE + 5;
pub const SET_PRIVATE: u8 = EXT_BASE + 6;
pub const GET_IMPORT: u8 = EXT_BASE + 7;
pub const COVERAGE: u8 = EXT_BASE + 8;
pub const GET_UDATA_FIELD: u8 = EXT_BASE + 9;
/// Store `R(C)` under the name `R(B)` in the class `R(A)`.
pub const DEFINE: u8 = EXT_BASE + 11;
pub const GET_ENV: u8 = EXT_BASE + 12;
pub const NEW_FIELDS: u8 = EXT_BASE + 13;
/// The debugger's trap (only in debugging twins; `lumen_vm::bytecode::debug::trap_op`).
pub const TRAP: u8 = EXT_BASE + 10;

/// [`GET_PRIVATE`] aux bits: a private method (not a field), and the namecall form.
pub const PRIVATE_STATIC: u32 = 1 << 8;
pub const PRIVATE_NAMECALL: u32 = 1 << 9;

/// Class method visibility ([`CLASS_METHOD`] `B`).
pub const VIS_PUBLIC: u8 = 0;
pub const VIS_PRIVATE: u8 = 1;

/// [`NEW_CLASS`] `B` without a superclass.
pub const NO_SUPER: u8 = 255;

/// [`NEW_CLASS`] `C` bit: the class is `open`.
pub const CLASS_OPEN: u8 = 1;

/// Words of the extension instruction `op` (for `Lang::ext_len`); 0 for an opcode Luau does not
/// define.
pub const fn ext_len(op: u8) -> usize {
    match op {
        NEW_TABLE | NEW_FIELDS | SET_LIST | NEW_CLASS | CLASS_METHOD | GET_PRIVATE | SET_PRIVATE | GET_IMPORT | GET_UDATA_FIELD => 2,
        TO_STRING | COVERAGE | TRAP | DEFINE | GET_ENV => 1,
        _ => 0,
    }
}

/// The name of an extension opcode (disassembly).
pub const fn name(op: u8) -> Option<&'static str> {
    Some(match op {
        NEW_TABLE => "NewTable",
        NEW_FIELDS => "NewFields",
        SET_LIST => "SetList",
        TO_STRING => "ToString",
        NEW_CLASS => "NewClass",
        CLASS_METHOD => "ClassMethod",
        GET_PRIVATE => "GetPrivate",
        SET_PRIVATE => "SetPrivate",
        GET_IMPORT => "GetImport",
        COVERAGE => "Coverage",
        GET_UDATA_FIELD => "GetUdataField",
        TRAP => "Trap",
        DEFINE => "Define",
        GET_ENV => "GetEnv",
        _ => return None,
    })
}

/// The [`NEW_TABLE`] aux word for the size hints.
pub fn table_sizes(array: usize, hash: usize) -> u32 {
    (array.min(0xffff) as u32) << 16 | hash.min(0xffff) as u32
}
