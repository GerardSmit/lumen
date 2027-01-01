//! The IR: a typed SSA control-flow graph.
//!
//! A [`Function`] owns its instructions, values and blocks in flat arenas. Every value has one
//! definition — an instruction result or a block parameter — and a fixed [`Type`]. Blocks take
//! parameters instead of phi nodes; a branch passes one argument per target parameter.
//! Instructions are grouped into blocks in layout order, and each block ends with exactly one
//! terminator.
//!
//! Semantics are those of machine integers and IEEE floats, with a few rules the front ends rely
//! on (all documented on the opcode):
//! - integer division by zero and signed `MIN / -1` are undefined — front ends guard them;
//!   `srem(MIN, -1)` is defined as 0;
//! - shift and rotate amounts are taken modulo the bit width;
//! - float `min`/`max` propagate NaN and order `-0 < +0` (the WebAssembly rules);
//! - float-to-int conversions come in saturating and unchecked forms; the unchecked form is
//!   undefined out of range and front ends guard it.

pub use crate::values::{InstList, ValueList};
use std::fmt;

/// A value's type. Pointers are `I64` on native targets and `I32` or `I64` on wasm32 (see
/// [`crate::wasm::Config::ptr32`]); an `I32` address is zero-extended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Type {
    I32,
    I64,
    F32,
    F64,
    V128,
}

impl Type {
    pub fn is_int(self) -> bool {
        matches!(self, Type::I32 | Type::I64)
    }
    pub fn is_float(self) -> bool {
        matches!(self, Type::F32 | Type::F64)
    }
    pub fn bits(self) -> u32 {
        match self {
            Type::I32 | Type::F32 => 32,
            Type::I64 | Type::F64 => 64,
            Type::V128 => 128,
        }
    }
}

macro_rules! entity {
    ($name:ident, $prefix:literal) => {
        #[derive(Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
        #[repr(transparent)]
        pub struct $name(pub u32);
        impl $name {
            #[inline]
            pub fn index(self) -> usize {
                self.0 as usize
            }
        }
        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, concat!($prefix, "{}"), self.0)
            }
        }
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, concat!($prefix, "{}"), self.0)
            }
        }
    };
}

entity!(Value, "v");
entity!(Block, "block");
entity!(Inst, "inst");
entity!(FuncRef, "fn");
entity!(SigRef, "sig");

/// A function signature. Generated code follows the platform C calling convention for it, unless it
/// is [`Signature::own`].
#[derive(Clone, Debug, PartialEq, Eq, Hash, Default)]
pub struct Signature {
    pub params: Vec<Type>,
    pub results: Vec<Type>,
    pub own: bool,
}

impl Signature {
    pub fn new(params: Vec<Type>, results: Vec<Type>) -> Signature {
        Signature { params, results, own: false }
    }

    /// The signature of a function that mostly generated code calls. On x86-64 it follows the System V
    /// convention on every platform: it saves no float register. The other backends use the platform's.
    pub fn own(params: Vec<Type>, results: Vec<Type>) -> Signature {
        Signature { params, results, own: true }
    }
}

/// A function a [`Call`](InstData::Call) can target, resolved to an address when the caller is
/// finalized.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtFunc {
    pub sig: SigRef,
    /// Front-end identifier, passed back to the resolver.
    pub id: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UnaryOp {
    /// Count leading zeros (int).
    Clz,
    /// Count trailing zeros (int).
    Ctz,
    /// Population count (int).
    Popcnt,
    /// `x == 0` as I32 (int).
    Eqz,
    /// Sign-extend the low 8 bits in place (int).
    Sext8,
    /// Sign-extend the low 16 bits in place (int).
    Sext16,
    /// Sign-extend the low 32 bits in place (I64).
    Sext32,
    Fneg,
    Fabs,
    Sqrt,
    Ceil,
    Floor,
    /// Round toward zero (float).
    Trunc,
    /// Round to nearest, ties to even (float).
    Nearest,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BinaryOp {
    Iadd,
    Isub,
    Imul,
    /// The upper half of the whole product of two unsigned integers, of I64 alone.
    UmulHigh,
    /// Signed division; undefined for a zero divisor or `MIN / -1`.
    Sdiv,
    /// Unsigned division; undefined for a zero divisor.
    Udiv,
    /// Signed remainder; undefined for a zero divisor, and 0 for `MIN % -1`.
    Srem,
    /// Unsigned remainder; undefined for a zero divisor.
    Urem,
    Band,
    Bor,
    Bxor,
    /// Shift left by the amount modulo the width.
    Ishl,
    /// Logical shift right by the amount modulo the width.
    Ushr,
    /// Arithmetic shift right by the amount modulo the width.
    Sshr,
    Rotl,
    Rotr,
    Fadd,
    Fsub,
    Fmul,
    Fdiv,
    /// NaN-propagating minimum with `-0 < +0`.
    Fmin,
    /// NaN-propagating maximum with `-0 < +0`.
    Fmax,
    Fcopysign,
    /// Remainder of an F64 with the sign of the dividend. The divisor is a whole number from 1 up to
    /// [`BinaryOp::MOST_DIVISOR`]. Unless that is a constant power of two, the dividend is at most
    /// [`BinaryOp::MOST_DIVIDEND`] from zero. The result is any number for others.
    Frem,
}

impl BinaryOp {
    /// See [`BinaryOp::Frem`].
    pub const MOST_DIVISOR: f64 = (1u64 << 51) as f64;
    /// See [`BinaryOp::Frem`].
    pub const MOST_DIVIDEND: f64 = (1u64 << 52) as f64;

    pub fn is_commutative(self) -> bool {
        use BinaryOp::*;
        matches!(self, Iadd | Imul | UmulHigh | Band | Bor | Bxor | Fadd | Fmul)
    }
}

/// Integer comparison conditions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IntCC {
    Eq,
    Ne,
    Slt,
    Sle,
    Sgt,
    Sge,
    Ult,
    Ule,
    Ugt,
    Uge,
}

impl IntCC {
    /// The condition with operands swapped (`a cc b` == `b cc.swap() a`).
    pub fn swap(self) -> IntCC {
        use IntCC::*;
        match self {
            Eq => Eq,
            Ne => Ne,
            Slt => Sgt,
            Sle => Sge,
            Sgt => Slt,
            Sge => Sle,
            Ult => Ugt,
            Ule => Uge,
            Ugt => Ult,
            Uge => Ule,
        }
    }
    /// The negated condition.
    pub fn inverse(self) -> IntCC {
        use IntCC::*;
        match self {
            Eq => Ne,
            Ne => Eq,
            Slt => Sge,
            Sle => Sgt,
            Sgt => Sle,
            Sge => Slt,
            Ult => Uge,
            Ule => Ugt,
            Ugt => Ule,
            Uge => Ult,
        }
    }
}

/// Ordered float comparisons (false when either operand is NaN), plus `Ne` (true when unordered).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FloatCC {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ConvOp {
    /// I64 → I32, keep the low bits.
    Wrap,
    /// I32 → I64, sign-extend.
    Sext,
    /// I32 → I64, zero-extend.
    Uext,
    /// Signed int → float.
    FromSint,
    /// Unsigned int → float.
    FromUint,
    /// Float → signed int, truncating; undefined out of range or for NaN.
    ToSint,
    /// Float → unsigned int, truncating; undefined out of range or for NaN.
    ToUint,
    /// Float → signed int, truncating and saturating (NaN → 0).
    ToSintSat,
    /// Float → unsigned int, truncating and saturating (NaN → 0).
    ToUintSat,
    /// Float → signed int, truncating; out of range or for NaN the least or the greatest
    /// integer, or 0: converted back, not the operand again (but for the power of two just past
    /// the greatest). Tests cheaply whether a float is an integer.
    ToSintAny,
    /// The signed integer that the float is. It is known to be one, and not negative zero, wherever the
    /// result is used; of others it gives what [`ConvOp::ToSintAny`] does.
    ToSintWhole,
    /// Truncate and reduce modulo 2^32 (what ECMAScript calls ToInt32); NaN/infinity -> 0.
    ToInt32Modulo,
    /// F32 → F64.
    Promote,
    /// F64 → F32.
    Demote,
    /// Same-width reinterpretation of the bits.
    Bitcast,
}

/// Width and extension of a memory access. The loaded value's type is [`MemKind::ty`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MemKind {
    I32,
    I64,
    F32,
    F64,
    V128,
    I32S8,
    I32U8,
    I32S16,
    I32U16,
    I64S8,
    I64U8,
    I64S16,
    I64U16,
    I64S32,
    I64U32,
}

impl MemKind {
    /// Type of the value loaded or stored.
    pub fn ty(self) -> Type {
        use MemKind::*;
        match self {
            I32 | I32S8 | I32U8 | I32S16 | I32U16 => Type::I32,
            I64 | I64S8 | I64U8 | I64S16 | I64U16 | I64S32 | I64U32 => Type::I64,
            F32 => Type::F32,
            F64 => Type::F64,
            V128 => Type::V128,
        }
    }
    /// Bytes accessed.
    pub fn bytes(self) -> u32 {
        use MemKind::*;
        match self {
            I32S8 | I32U8 | I64S8 | I64U8 => 1,
            I32S16 | I32U16 | I64S16 | I64U16 => 2,
            I32 | F32 | I64S32 | I64U32 => 4,
            I64 | F64 => 8,
            V128 => 16,
        }
    }
    pub fn is_signed(self) -> bool {
        use MemKind::*;
        matches!(self, I32S8 | I32S16 | I64S8 | I64S16 | I64S32)
    }
}

/// A region of memory for alias analysis: accesses in two different known classes never overlap,
/// except that [`AliasClass::HEAP`] contains the parts numbered [`AliasClass::HEAP_PARTS`]
/// (disjoint from one another), which front ends use to tell apart kinds of heap memory, and one of
/// these, [`AliasClass::FIELDS`], those numbered [`AliasClass::FIELD_PARTS`].
/// [`AliasClass::UNKNOWN`] may overlap anything; the other predefined classes describe the JIT's
/// memory, and front ends may number further disjoint regions up to [`AliasClass::LAST`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct AliasClass(pub u8);

impl AliasClass {
    pub const UNKNOWN: AliasClass = AliasClass(0);
    /// The JIT frame header and its local slots.
    pub const FRAME: AliasClass = AliasClass(1);
    /// The JIT's operand stack and scratch slots.
    pub const STACK: AliasClass = AliasClass(2);
    /// Object fields, element storage and other engine heap memory.
    pub const HEAP: AliasClass = AliasClass(3);
    pub const OTHER: AliasClass = AliasClass(4);
    /// What an engine keeps of the free memory for its objects. A call that writes anything may take
    /// some or give some back.
    pub const BOXES: AliasClass = AliasClass(31);
    pub const LAST: u8 = 63;
    /// The numbers of the parts of [`AliasClass::HEAP`].
    pub const HEAP_PARTS: std::ops::RangeInclusive<u8> = 16..=28;
    /// The headers, descriptions and words of objects, a part of [`AliasClass::HEAP`] for front ends whose data lies
    /// in these and in buffers.
    pub const OBJECTS: AliasClass = AliasClass(16);
    /// The contents of buffers of plain bytes, a part of [`AliasClass::HEAP`] in which no object lies.
    pub const BYTES: AliasClass = AliasClass(24);
    /// The values of the fields of objects, a part of [`AliasClass::HEAP`].
    pub const FIELDS: AliasClass = AliasClass(17);
    /// The numbers of the parts of [`AliasClass::FIELDS`]: the fields with different names are never in
    /// one place ([`crate::FunctionBuilder::field_part`]).
    pub const FIELD_PARTS: std::ops::RangeInclusive<u8> = 32..=63;

    pub fn is_known(self) -> bool {
        self.0 != 0
    }

    /// Whether accesses in the two classes may overlap.
    pub fn may_alias(self, other: AliasClass) -> bool {
        AliasSet::of(self).may_touch(other)
    }

    /// The class with its number clamped to [`AliasClass::LAST`], as [`AliasSet`] stores it.
    pub fn clamped(self) -> AliasClass {
        AliasClass(self.0.min(AliasClass::LAST))
    }
}

/// A set of [`AliasClass`]es (bit `n` is class `n`); a set holding [`AliasClass::UNKNOWN`]
/// is [`AliasSet::ALL`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct AliasSet(pub u64);

impl AliasSet {
    pub const NONE: AliasSet = AliasSet(0);
    pub const ALL: AliasSet = AliasSet(u64::MAX);

    const FIELD_PARTS: AliasSet = AliasSet(u64::MAX << *AliasClass::FIELD_PARTS.start());
    const HEAP_PARTS: AliasSet =
        AliasSet((1 << (*AliasClass::HEAP_PARTS.end() + 1)) - (1 << *AliasClass::HEAP_PARTS.start()) | AliasSet::FIELD_PARTS.0);

    /// The memory an access in `class` may touch: the class, and for [`AliasClass::HEAP`] and
    /// [`AliasClass::FIELDS`] their parts, or for one of the parts what that is a part of.
    /// [`AliasSet::may_touch`] tests one class, so a part's set does not reach its sibling parts.
    pub fn of(class: AliasClass) -> AliasSet {
        if !class.is_known() {
            return AliasSet::ALL;
        }
        let c = class.clamped().0;
        AliasSet(1 << c).union(AliasSet::parts(class)).union(AliasSet::around(class))
    }

    /// The parts of `class`.
    pub fn parts(class: AliasClass) -> AliasSet {
        match class {
            AliasClass::HEAP => AliasSet::HEAP_PARTS,
            AliasClass::FIELDS => AliasSet::FIELD_PARTS,
            _ => AliasSet::NONE,
        }
    }

    /// The classes that `class` is a part of.
    pub fn around(class: AliasClass) -> AliasSet {
        if AliasClass::HEAP_PARTS.contains(&class.0) {
            AliasSet(1 << AliasClass::HEAP.0)
        } else if AliasClass::FIELD_PARTS.contains(&class.0) {
            AliasSet(1 << AliasClass::HEAP.0 | 1 << AliasClass::FIELDS.0)
        } else {
            AliasSet::NONE
        }
    }

    pub fn with(self, class: AliasClass) -> AliasSet {
        self.union(AliasSet::of(class))
    }

    /// The set minus a known class (`ALL.without(FRAME)`: everything but the frame) and its parts.
    pub fn without(self, class: AliasClass) -> AliasSet {
        if !class.is_known() {
            return self;
        }
        AliasSet(self.0 & !(1 << class.clamped().0 | AliasSet::parts(class).0))
    }

    pub fn union(self, other: AliasSet) -> AliasSet {
        AliasSet(self.0 | other.0)
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Whether memory of `class` may be in the set.
    pub fn may_touch(self, class: AliasClass) -> bool {
        if class.is_known() {
            self.0 & (1 << class.clamped().0) != 0
        } else {
            self.0 != 0
        }
    }
}

/// What is known of what a store writes to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum StoreTo {
    #[default]
    Any,
    /// Private, writable, non-atomic storage. The store cannot trap and
    /// only the bytes visible to later observations matter. This permits
    /// removing an unchanged or completely overwritten write, never moving
    /// the store across a guard or omitting a barrier.
    Writeback,
}

/// What the value of a load or store is. Only a target with the most significant byte first tells the last two from
/// the first one: the code generators other than LLVM have little-endian targets alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum Holds {
    #[default]
    Any,
    /// The loaded integer is a length, offset or position in 0..=2^40. A 32-bit
    /// load also fits a signed i32. This must hold wherever the load can run.
    Length,
    /// Of a [`MemKind::I64`]: two words of 32 bits, each as the target has it. The one at the lower address is the low half of the value.
    Halves,
    /// Bytes, of which the one at the lowest address is the lowest one of the value. The address can be any.
    Bytes,
    /// An element of a buffer that can begin at any byte: the address need not be a multiple of the element's size.
    Loose,
}

/// What makes the address of a load or store dereferenceable, see [`MemFlags::stable`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum Stable {
    #[default]
    No,
    Yes,
    /// All that has the address that this is off has the location: only what tells that it is such an
    /// address makes it dereferenceable, not what else is read there (the length of a list and where its
    /// elements are, not an element).
    Header,
}

/// What the optimizer may assume about a load or store; the default assumes nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct MemFlags {
    pub class: AliasClass,
    /// The location is never written while the function runs (by it or anything it calls), so
    /// loads of it may be merged and moved past any store or call.
    pub readonly: bool,
    /// The address is always dereferenceable, so the load may run where the program would not
    /// have run it (hoisted out of a conditional or ahead of a loop's first test).
    pub notrap: bool,
    /// The address is dereferenceable wherever the values it is computed from are what the
    /// branches leading to the load found them to be: no branch on something that changes
    /// while the address stays the same is what makes it so (a field of an object whose kind
    /// was checked, not an element whose index was). In a loop where the address is invariant,
    /// the load may then run in the preheader once the invariant conditions leading to it hold.
    pub stable: Stable,
    /// Plain, non-atomic memory valid at this program point. Adjacent accesses
    /// with these flags may be combined into an unaligned access of their
    /// exact union. This does not authorize speculation across a guard.
    pub packable: bool,
    /// This store identifies a temporary field of an entry pointer. The
    /// field is plain, valid memory, accessed only via this pointer or its
    /// derivatives. Its final contents are unobservable on return or trap.
    /// The optimizer must still prove that the pointer does not escape.
    pub scratch: bool,
    /// What is known of a store.
    pub store: StoreTo,
    pub holds: Holds,
}

impl MemFlags {
    /// Inclusive limit on a 64-bit length.
    pub const MAX_LENGTH: u64 = 1 << 40;

    /// Largest possible length for the width in memory, before any extension.
    pub fn length_max(self, kind: MemKind) -> Option<u64> {
        if self.holds != Holds::Length {
            return None;
        }
        match kind {
            MemKind::I32 | MemKind::I64S32 | MemKind::I64U32 => Some(i32::MAX as u64),
            MemKind::I64 => Some(Self::MAX_LENGTH),
            _ => None,
        }
    }

    pub const DEFAULT: MemFlags = MemFlags {
        class: AliasClass::UNKNOWN,
        readonly: false,
        notrap: false,
        stable: Stable::No,
        packable: false,
        scratch: false,
        store: StoreTo::Any,
        holds: Holds::Any,
    };

    pub fn new(class: AliasClass) -> MemFlags {
        debug_assert!(class.0 <= AliasClass::LAST, "alias class {} out of range", class.0);
        MemFlags {
            class,
            ..MemFlags::DEFAULT
        }
    }

    pub fn holds(mut self, holds: Holds) -> MemFlags {
        self.holds = holds;
        self
    }

    /// The same without a claim that the value is a length.
    pub fn any_length(self) -> MemFlags {
        if self.holds == Holds::Length { self.holds(Holds::Any) } else { self }
    }

    pub fn readonly(mut self) -> MemFlags {
        self.readonly = true;
        self
    }

    pub fn notrap(mut self) -> MemFlags {
        self.notrap = true;
        self
    }

    pub fn scratch(mut self) -> MemFlags {
        self.scratch = true;
        self
    }

    pub fn writeback(mut self) -> MemFlags {
        self.store = StoreTo::Writeback;
        self
    }

    pub fn packable(mut self) -> MemFlags {
        self.packable = true;
        self
    }

    pub fn stable(mut self) -> MemFlags {
        self.stable = self.stable.max(Stable::Yes);
        self
    }

    pub fn header(mut self) -> MemFlags {
        self.stable = Stable::Header;
        self
    }

    pub fn is_stable(self) -> bool {
        self.stable != Stable::No
    }

    pub fn is_writeback(self) -> bool {
        self.store == StoreTo::Writeback
    }

    pub fn length(self) -> MemFlags { self.holds(Holds::Length) }

    pub fn loose(self) -> MemFlags { self.holds(Holds::Loose) }
}

impl fmt::Display for MemFlags {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.class {
            AliasClass::UNKNOWN => write!(f, "any")?,
            AliasClass::FRAME => write!(f, "frame")?,
            AliasClass::STACK => write!(f, "stack")?,
            AliasClass::HEAP => write!(f, "heap")?,
            AliasClass::OTHER => write!(f, "other")?,
            AliasClass(n) => write!(f, "class{n}")?,
        }
        if self.readonly {
            write!(f, " readonly")?;
        }
        if self.notrap {
            write!(f, " notrap")?;
        }
        if self.scratch {
            write!(f, " scratch")?;
        }
        if self.is_writeback() {
            write!(f, " writeback")?;
        }
        if self.packable {
            write!(f, " packable")?;
        }
        match self.stable {
            Stable::No => {}
            Stable::Yes => write!(f, " stable")?,
            Stable::Header => write!(f, " header")?,
        }
        match self.holds {
            Holds::Any => {}
            Holds::Length => write!(f, " length")?,
            Holds::Halves => write!(f, " halves")?,
            Holds::Bytes => write!(f, " bytes")?,
            Holds::Loose => write!(f, " loose")?,
        }
        Ok(())
    }
}

/// The memory a call may read and write; the default may touch everything. Calls are never
/// moved or removed; the effects only say which loads and known memory contents survive them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CallEffects {
    pub reads: AliasSet,
    pub writes: AliasSet,
    /// Of the memory of one class in `writes`, the only bytes the call writes: those off one
    /// of its arguments.
    pub at: Option<ArgWrite>,
    /// All it does is to bring memory up to date for its arguments: a call of it that the function
    /// would not come to, or not yet, does no harm.
    pub early: bool,
}

/// `bytes` bytes from `offset` off the call's argument `arg`, all the memory of `class` that
/// the call writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ArgWrite {
    pub arg: u8,
    pub class: AliasClass,
    pub offset: i32,
    pub bytes: u32,
}

impl Default for CallEffects {
    fn default() -> CallEffects {
        CallEffects::CLOBBERS_ALL
    }
}

impl CallEffects {
    pub const CLOBBERS_ALL: CallEffects = CallEffects {
        reads: AliasSet::ALL,
        writes: AliasSet::ALL,
        at: None,
        early: false,
    };
    /// Touches no memory the function can see.
    pub const READNONE: CallEffects = CallEffects {
        reads: AliasSet::NONE,
        writes: AliasSet::NONE,
        at: None,
        early: false,
    };
    /// Reads anything, writes nothing.
    pub const READONLY: CallEffects = CallEffects {
        reads: AliasSet::ALL,
        writes: AliasSet::NONE,
        at: None,
        early: false,
    };

    /// The same for a call that may be [`CallEffects::early`].
    pub fn early(self) -> CallEffects {
        CallEffects { early: true, ..self }
    }

    /// Reads only `reads`, writes nothing.
    pub fn reads(reads: AliasSet) -> CallEffects {
        CallEffects { reads, writes: AliasSet::NONE, at: None, early: false }
    }

    /// Reads anything, writes only `writes` (and [`AliasClass::BOXES`]).
    pub fn writes(writes: AliasSet) -> CallEffects {
        CallEffects { reads: AliasSet::ALL, writes: writes.with(AliasClass::BOXES), at: None, early: false }
    }

    /// Reads anything, writes `writes` and, of `at.class`, only the bytes `at` names.
    pub fn writes_at(writes: AliasSet, at: ArgWrite) -> CallEffects {
        CallEffects {
            reads: AliasSet::ALL,
            writes: writes.with(at.class).with(AliasClass::BOXES),
            at: Some(at),
            early: false,
        }
    }
}

/// A branch target with the arguments for its parameters.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct BlockCall {
    pub block: Block,
    pub args: ValueList,
}

/// How often a branch goes its first way, of 256 times; 0 when that is not known. Only an estimate: branches are
/// the same whatever their odds.
#[derive(Clone, Copy, Debug, Default)]
pub struct Odds(pub u8);

impl Odds {
    /// Those of a branch that went the first way `then` times and the other one `else_` times.
    pub fn of(then: u32, else_: u32) -> Odds {
        // (A way that was never gone may still be.)
        let share = 256 * (u64::from(then) + 1) / (u64::from(then) + u64::from(else_) + 2);
        Odds(share.clamp(1, 255) as u8)
    }

    /// Those of the branch with its ways changed about.
    pub fn flipped(self) -> Odds {
        Odds(self.0.wrapping_neg())
    }
}

impl PartialEq for Odds {
    fn eq(&self, _: &Odds) -> bool {
        true
    }
}
impl Eq for Odds {}
impl std::hash::Hash for Odds {
    fn hash<H: std::hash::Hasher>(&self, _: &mut H) {}
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum InstData {
    /// Optional read-prefetch hint; never changes program semantics or accesses memory in the oracle.
    Prefetch {
        addr: Value,
        offset: i32,
    },
    Vzero,
    VectorBinary {
        op: VectorOp,
        args: [Value; 2],
    },
    /// A 128-bit constant: `lo` holds bytes 0..8, `hi` bytes 8..16.
    Vconst {
        lo: u64,
        hi: u64,
    },
    /// Every lane set to the scalar `arg` (of `lane.ty()`).
    Vsplat {
        lane: Lane,
        arg: Value,
    },
    /// Lane `idx` of `arg` as a scalar of `lane.ty()`.
    Vextract {
        lane: Lane,
        idx: u8,
        arg: Value,
    },
    Iconst {
        ty: Type,
        imm: i64,
    },
    /// Load a pointer from a symbolic GOT slot. `id` is resolved by the AOT linker.
    SymbolAddr {
        id: u32,
    },
    F32const {
        bits: u32,
    },
    F64const {
        bits: u64,
    },
    Unary {
        op: UnaryOp,
        arg: Value,
    },
    Binary {
        op: BinaryOp,
        args: [Value; 2],
    },
    /// Signed arithmetic on I32 (or I64 for IaddOv / IsubOv): the wrapped result, of the
    /// operands' type, and an I32 overflow flag (0/1).
    CheckedBinary {
        op: CheckedOp,
        args: [Value; 2],
    },
    /// `args[0] cc args[1]` as I32 0/1.
    IntCmp {
        cc: IntCC,
        args: [Value; 2],
    },
    /// `args[0] cc args[1]` as I32 0/1.
    FloatCmp {
        cc: FloatCC,
        args: [Value; 2],
    },
    /// `cond != 0 ? if_true : if_false`; `cond` is I32.
    Select {
        cond: Value,
        if_true: Value,
        if_false: Value,
    },
    Convert {
        op: ConvOp,
        to: Type,
        arg: Value,
    },
    /// Load from the raw address `addr + offset` (`addr` is I64, or I32 on wasm32).
    Load {
        kind: MemKind,
        addr: Value,
        offset: i32,
    },
    /// Store `value`'s low [`MemKind::bytes`] to the raw address `addr + offset`.
    Store {
        kind: MemKind,
        addr: Value,
        value: Value,
        offset: i32,
    },
    /// Call a known function.
    Call {
        func: FuncRef,
        args: ValueList,
    },
    /// Call the function at address `callee` (I64, or an I32 table index on wasm32) with
    /// signature `sig`.
    CallIndirect {
        sig: SigRef,
        callee: Value,
        args: ValueList,
    },
    /// Leave through the function's trap exit with `code`.
    Trap {
        code: u32,
    },
    /// Trap with `code` when `cond` (I32) is nonzero.
    TrapIf {
        cond: Value,
        code: u32,
    },
    Jump {
        dest: BlockCall,
    },
    /// Branch to `then` when `cond` (I32) is nonzero, else to `else_`.
    Brif {
        cond: Value,
        then: BlockCall,
        else_: BlockCall,
        odds: Odds,
    },
    /// Branch to `targets[index]`, or `default` when `index` (I32, unsigned) is out of range.
    BrTable {
        index: Value,
        targets: Box<[BlockCall]>,
        default: BlockCall,
    },
    Return {
        args: ValueList,
    },
}

/// Every pass walks over all of them.
#[cfg(target_pointer_width = "64")]
const _: () = assert!(size_of::<InstData>() == 40);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CheckedOp {
    IaddOv,
    IsubOv,
    ImulOv,
}

/// Lane arithmetic wraps for I32; floating minimum/maximum have the scalar IEEE semantics.
/// Comparisons produce all-one or all-zero lane masks. AndNot is `a & !b`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VectorOp {
    I32x4Add,
    I32x4Mul,
    I32x4Min,
    I32x4Max,
    I32x4Eq,
    I32x4Lt,
    F64x2Add,
    F64x2Mul,
    F64x2Min,
    F64x2Max,
    F64x2Eq,
    F64x2Lt,
    And,
    AndNot,
    Or,
    I32x4Sub,
    F64x2Sub,
    F64x2Div,
    F32x4Add,
    F32x4Sub,
    F32x4Mul,
    F32x4Div,
    F32x4Min,
    F32x4Max,
    F32x4Eq,
    F32x4Lt,
    Xor,
}

impl VectorOp {
    /// The lane layout the operation reads, or `None` for bitwise operations.
    pub fn lane(self) -> Option<Lane> {
        use VectorOp::*;
        Some(match self {
            And | AndNot | Or | Xor => return None,
            I32x4Add | I32x4Sub | I32x4Mul | I32x4Min | I32x4Max | I32x4Eq | I32x4Lt => Lane::I32,
            F32x4Add | F32x4Sub | F32x4Mul | F32x4Div | F32x4Min | F32x4Max | F32x4Eq | F32x4Lt => {
                Lane::F32
            }
            F64x2Add | F64x2Sub | F64x2Mul | F64x2Div | F64x2Min | F64x2Max | F64x2Eq | F64x2Lt => {
                Lane::F64
            }
        })
    }
}

/// The lane layout of a vector for [`InstData::Vsplat`] and [`InstData::Vextract`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Lane {
    I32,
    F32,
    F64,
}

impl Lane {
    /// The scalar type of one lane.
    pub fn ty(self) -> Type {
        match self {
            Lane::I32 => Type::I32,
            Lane::F32 => Type::F32,
            Lane::F64 => Type::F64,
        }
    }
    pub fn count(self) -> u8 {
        match self {
            Lane::F64 => 2,
            _ => 4,
        }
    }
}

impl InstData {
    pub fn is_terminator(&self) -> bool {
        matches!(
            self,
            InstData::Trap { .. }
                | InstData::Jump { .. }
                | InstData::Brif { .. }
                | InstData::BrTable { .. }
                | InstData::Return { .. }
        )
    }

    /// Whether the instruction can be removed when its results are unused and moved or merged
    /// freely: no memory effects, no calls, no traps, no control flow.
    pub fn is_pure(&self) -> bool {
        matches!(
            self,
            InstData::Vzero
                | InstData::VectorBinary { .. }
                | InstData::Vconst { .. }
                | InstData::Vsplat { .. }
                | InstData::Vextract { .. }
                | InstData::Iconst { .. }
                | InstData::F32const { .. }
                | InstData::F64const { .. }
                | InstData::Unary { .. }
                | InstData::CheckedBinary { .. }
                | InstData::IntCmp { .. }
                | InstData::FloatCmp { .. }
                | InstData::Select { .. }
        ) || matches!(self, InstData::Binary { op, .. } if !matches!(op,
                BinaryOp::Sdiv | BinaryOp::Udiv | BinaryOp::Srem | BinaryOp::Urem))
            || matches!(self, InstData::Convert { op, .. } if !matches!(op,
                ConvOp::ToSint | ConvOp::ToUint))
    }

    /// Visit the value operands, including branch arguments.
    pub fn for_each_arg(&self, mut f: impl FnMut(Value)) {
        match self {
            InstData::Vzero | InstData::Vconst { .. } => {}
            InstData::Iconst { .. }
            | InstData::F32const { .. }
            | InstData::F64const { .. }
            | InstData::Trap { .. } => {}
            InstData::SymbolAddr { .. } => {}
            InstData::Unary { arg, .. }
            | InstData::Convert { arg, .. }
            | InstData::Vsplat { arg, .. }
            | InstData::Vextract { arg, .. } => f(*arg),
            InstData::Binary { args, .. }
            | InstData::VectorBinary { args, .. }
            | InstData::CheckedBinary { args, .. }
            | InstData::IntCmp { args, .. }
            | InstData::FloatCmp { args, .. } => {
                f(args[0]);
                f(args[1]);
            }
            InstData::Select {
                cond,
                if_true,
                if_false,
            } => {
                f(*cond);
                f(*if_true);
                f(*if_false);
            }
            InstData::Load { addr, .. } | InstData::Prefetch { addr, .. } => f(*addr),
            InstData::Store { addr, value, .. } => {
                f(*addr);
                f(*value);
            }
            InstData::Call { args, .. } | InstData::Return { args } => {
                args.iter().for_each(|&a| f(a))
            }
            InstData::CallIndirect { callee, args, .. } => {
                f(*callee);
                args.iter().for_each(|&a| f(a));
            }
            InstData::TrapIf { cond, .. } => f(*cond),
            InstData::Jump { dest } => dest.args.iter().for_each(|&a| f(a)),
            InstData::Brif { cond, then, else_, .. } => {
                f(*cond);
                then.args.iter().for_each(|&a| f(a));
                else_.args.iter().for_each(|&a| f(a));
            }
            InstData::BrTable {
                index,
                targets,
                default,
            } => {
                f(*index);
                for t in targets.iter() {
                    t.args.iter().for_each(|&a| f(a));
                }
                default.args.iter().for_each(|&a| f(a));
            }
        }
    }

    /// Rewrite every value operand in place.
    pub fn map_args(&mut self, mut f: impl FnMut(Value) -> Value) {
        fn call(c: &mut BlockCall, f: &mut impl FnMut(Value) -> Value) {
            for a in &mut c.args {
                *a = f(*a);
            }
        }
        match self {
            InstData::Vzero | InstData::Vconst { .. } => {}
            InstData::Iconst { .. }
            | InstData::F32const { .. }
            | InstData::F64const { .. }
            | InstData::Trap { .. } => {}
            InstData::SymbolAddr { .. } => {}
            InstData::Unary { arg, .. }
            | InstData::Convert { arg, .. }
            | InstData::Vsplat { arg, .. }
            | InstData::Vextract { arg, .. } => *arg = f(*arg),
            InstData::Binary { args, .. }
            | InstData::VectorBinary { args, .. }
            | InstData::CheckedBinary { args, .. }
            | InstData::IntCmp { args, .. }
            | InstData::FloatCmp { args, .. } => {
                args[0] = f(args[0]);
                args[1] = f(args[1]);
            }
            InstData::Select {
                cond,
                if_true,
                if_false,
            } => {
                *cond = f(*cond);
                *if_true = f(*if_true);
                *if_false = f(*if_false);
            }
            InstData::Load { addr, .. } | InstData::Prefetch { addr, .. } => *addr = f(*addr),
            InstData::Store { addr, value, .. } => {
                *addr = f(*addr);
                *value = f(*value);
            }
            InstData::Call { args, .. } | InstData::Return { args } => {
                for a in args {
                    *a = f(*a);
                }
            }
            InstData::CallIndirect { callee, args, .. } => {
                *callee = f(*callee);
                for a in args {
                    *a = f(*a);
                }
            }
            InstData::TrapIf { cond, .. } => *cond = f(*cond),
            InstData::Jump { dest } => call(dest, &mut f),
            InstData::Brif { cond, then, else_, .. } => {
                *cond = f(*cond);
                call(then, &mut f);
                call(else_, &mut f);
            }
            InstData::BrTable {
                index,
                targets,
                default,
            } => {
                *index = f(*index);
                for t in targets.iter_mut() {
                    call(t, &mut f);
                }
                call(default, &mut f);
            }
        }
    }

    /// The branch targets of a terminator.
    pub fn successors(&self) -> Successors<'_> {
        match self {
            InstData::Jump { dest } => Successors {
                first: Some(dest),
                second: None,
                rest: &[],
                last: None,
            },
            InstData::Brif { then, else_, .. } => Successors {
                first: Some(then),
                second: Some(else_),
                rest: &[],
                last: None,
            },
            InstData::BrTable {
                targets, default, ..
            } => Successors {
                first: None,
                second: None,
                rest: targets,
                last: Some(default),
            },
            _ => Successors {
                first: None,
                second: None,
                rest: &[],
                last: None,
            },
        }
    }

    pub fn successor_mut(&mut self, slot: usize) -> &mut BlockCall {
        match self {
            InstData::Jump { dest } => dest,
            InstData::Brif { then, else_, .. } => {
                if slot == 0 {
                    then
                } else {
                    else_
                }
            }
            InstData::BrTable {
                targets, default, ..
            } => match targets.get_mut(slot) {
                Some(t) => t,
                None => default,
            },
            _ => panic!("not a branch"),
        }
    }

    pub fn for_each_successor_mut(&mut self, mut f: impl FnMut(&mut BlockCall)) {
        match self {
            InstData::Jump { dest } => f(dest),
            InstData::Brif { then, else_, .. } => {
                f(then);
                f(else_);
            }
            InstData::BrTable {
                targets, default, ..
            } => {
                targets.iter_mut().for_each(&mut f);
                f(default);
            }
            _ => {}
        }
    }
}

/// The branch targets of a terminator, in slot order, without allocating.
#[derive(Clone, Copy, Default)]
pub struct Successors<'a> {
    first: Option<&'a BlockCall>,
    second: Option<&'a BlockCall>,
    rest: &'a [BlockCall],
    last: Option<&'a BlockCall>,
}

impl<'a> Successors<'a> {
    pub fn len(&self) -> usize {
        self.first.is_some() as usize
            + self.second.is_some() as usize
            + self.rest.len()
            + self.last.is_some() as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn iter(&self) -> SuccessorIter<'a> {
        SuccessorIter { s: *self }
    }
}

impl std::ops::Index<usize> for Successors<'_> {
    type Output = BlockCall;
    fn index(&self, mut i: usize) -> &BlockCall {
        for single in [self.first, self.second].into_iter().flatten() {
            if i == 0 {
                return single;
            }
            i -= 1;
        }
        if i < self.rest.len() {
            return &self.rest[i];
        }
        self.last.expect("successor slot")
    }
}

pub struct SuccessorIter<'a> {
    s: Successors<'a>,
}

impl<'a> Iterator for SuccessorIter<'a> {
    type Item = &'a BlockCall;
    fn next(&mut self) -> Option<&'a BlockCall> {
        if let Some(c) = self.s.first.take() {
            return Some(c);
        }
        if let Some(c) = self.s.second.take() {
            return Some(c);
        }
        if let Some((c, rest)) = self.s.rest.split_first() {
            self.s.rest = rest;
            return Some(c);
        }
        self.s.last.take()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = self.s.len();
        (n, Some(n))
    }
}

impl ExactSizeIterator for SuccessorIter<'_> {}

impl<'a> IntoIterator for Successors<'a> {
    type Item = &'a BlockCall;
    type IntoIter = SuccessorIter<'a>;
    fn into_iter(self) -> SuccessorIter<'a> {
        self.iter()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueDef {
    /// Result `n` of an instruction.
    Result(Inst, u32),
    /// Parameter `n` of a block.
    Param(Block, u32),
    /// Replaced by another value (see [`Function::replace_uses`]); resolved by [`Function::resolve`].
    Alias(Value),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValueData {
    pub ty: Type,
    pub def: ValueDef,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct BlockData {
    pub params: ValueList,
    pub insts: InstList,
    /// Rarely executed (a slow path or exit): values only such blocks read are computed there.
    pub cold: bool,
    /// For a block that is only marked cold as another copy of the same code is tried first: how often that
    /// was so. When this copy is the one that runs, it does so as often as the other would have.
    pub second: u8,
    /// Heads a loop that runs few iterations each time it is entered (a profile's estimate):
    /// a versioned copy's dispatcher would cost more than the copy saves.
    pub few_trips: bool,
    /// Heads a loop that runs many iterations each time: what is tested once in front of it instead of in
    /// each of them costs next to nothing.
    pub many_trips: bool,
    /// Of such a loop, the iterations each time when that is always the same number; else 0.
    pub trips: u8,
    /// Heads a loop that may be left at the start of any iteration, for good: this block, which the
    /// loop itself goes to as well, returns from the function with what goes on from there.
    pub leaves: Option<Block>,
}

impl BlockData {
    /// Mark it cold because another copy of its code is tried first.
    pub(crate) fn come_second(&mut self) {
        if !self.cold || self.second != 0 {
            self.second = self.second.saturating_add(1);
        }
        self.cold = true;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct SourcePosition {
    /// One-based line number in the function's source file. Zero is unknown.
    pub line: u32,
    /// One-based column number. Zero is unknown.
    pub column: u16,
}

/// Blocks of an earlier function, whose memory the next blocks take over.
#[derive(Debug, Default)]
struct SpareBlocks(Vec<BlockData>);

impl Clone for SpareBlocks {
    fn clone(&self) -> SpareBlocks {
        SpareBlocks::default()
    }
}

impl PartialEq for SpareBlocks {
    fn eq(&self, _: &SpareBlocks) -> bool {
        true
    }
}

impl Eq for SpareBlocks {}

/// Finished functions, for their memory: a compile fills megabytes, which are pages to fault in
/// when they are new, and blocks another thread than the one that made them gives back.
static SPARE: std::sync::Mutex<Vec<Function>> = std::sync::Mutex::new(Vec::new());
/// How many functions are kept, and up to how many instructions.
const MAX_SPARE: usize = 8;
const MAX_SPARE_INSTS: usize = 1 << 13;

/// What is known of one instruction besides its data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Note {
    /// A load or a store.
    Mem(MemFlags),
    /// A call with effects of its own, by their number.
    Call(u32),
}

const _: () = assert!(size_of::<Note>() == 8);

impl Note {
    const NONE: Note = Note::Mem(MemFlags::DEFAULT);
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Function {
    pub name: String,
    pub sig: Signature,
    pub insts: Vec<InstData>,
    // Sparse tail, like the memory flags. Hosted builds can leave this empty.
    positions: Vec<SourcePosition>,
    /// Where each instruction's results start in `result_pool` (they run to the next
    /// instruction's start): one flat array instead of a vector per instruction.
    inst_results: Vec<u32>,
    result_pool: Vec<Value>,
    pub values: Vec<ValueData>,
    pub blocks: Vec<BlockData>,
    /// Blocks in layout order; the first is the entry, whose parameters are the function's.
    pub layout: Vec<Block>,
    pub sigs: Vec<Signature>,
    pub funcs: Vec<ExtFunc>,
    /// Some operand may still name an alias: set by [`Function::replace_uses`], cleared by
    /// [`Function::resolve_aliases`].
    pending_aliases: bool,
    /// What is known of each load, store and call, by instruction (shorter than `insts`: the rest
    /// nothing).
    notes: Vec<Note>,
    /// Effects of calls to each imported function, by [`FuncRef`] (the rest clobber all).
    func_effects: Vec<CallEffects>,
    /// The effects [`Note::Call`] refers to; they override `func_effects`.
    site_effects: Vec<CallEffects>,
    /// Classes whose memory is an array of cells of a size (see [`Function::set_cell`]).
    cells: Vec<(AliasClass, u8)>,
    spare_blocks: SpareBlocks,
    /// Nothing depends on which NaN an operation gives.
    pub any_nan: bool,
    /// Of the I64 values whose upper bits, those a shift by the first of these leaves, are compared alone: none
    /// is above the second there, so that no more than a compare of the whole tells those with it. Such a one
    /// is made by `|` of the second and a value that has only the lower bits.
    pub top: Option<(u8, u64)>,
    /// To be compiled soon rather than well: a backend leaves out what only pays in code that runs a
    /// lot.
    pub quick: bool,
}

impl Function {
    /// [`Function::new`] in the memory of a function that was given back.
    pub fn reusing(name: impl Into<String>, sig: Signature) -> Function {
        let spare = SPARE.lock().unwrap_or_else(std::sync::PoisonError::into_inner).pop();
        Function { name: name.into(), sig, ..spare.unwrap_or_default() }
    }

    /// Give the function's memory back, for [`Function::reusing`].
    pub fn give_back(mut self) {
        if self.insts.capacity() > MAX_SPARE_INSTS {
            return;
        }
        self.clear();
        let mut spare = SPARE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if spare.len() < MAX_SPARE {
            spare.push(self);
        }
    }

    /// The same function in no more memory than it needs, for one that waits. What this one had is given back.
    pub fn at_rest(self) -> Function {
        let exact = self.clone();
        self.give_back();
        exact
    }

    /// Mark `b` as rare as `like` is.
    pub(crate) fn as_rare_as(&mut self, b: Block, like: Block) {
        let BlockData { cold, second, .. } = self.blocks[like.index()];
        let b = &mut self.blocks[b.index()];
        (b.cold, b.second) = (cold, second);
    }

    /// Free what [`Function::give_back`] kept.
    pub fn release_spares() {
        drop(std::mem::take(&mut *SPARE.lock().unwrap_or_else(std::sync::PoisonError::into_inner)));
    }

    fn clear(&mut self) {
        let mut blocks = std::mem::take(&mut self.blocks);
        for b in &mut blocks {
            (b.cold, b.second, b.few_trips, b.many_trips, b.trips, b.leaves) = (false, 0, false, false, 0, None);
            b.params.clear();
            b.insts.clear();
        }
        self.spare_blocks.0.append(&mut blocks);
        self.blocks = blocks;
        self.quick = false;
        self.any_nan = false;
        self.top = None;
        self.insts.clear();
        self.positions.clear();
        self.inst_results.clear();
        self.result_pool.clear();
        self.values.clear();
        self.layout.clear();
        self.sigs.clear();
        self.funcs.clear();
        self.pending_aliases = false;
        self.notes.clear();
        self.func_effects.clear();
        self.site_effects.clear();
        self.cells.clear();
    }

    /// A copy in the memory of a function that was given back.
    pub fn duplicate(&self) -> Function {
        let mut f = Function::reusing(self.name.clone(), self.sig.clone());
        (f.any_nan, f.top, f.quick) = (self.any_nan, self.top, self.quick);
        for b in &self.blocks {
            let mut to = f.spare_blocks.0.pop().unwrap_or_default();
            to.clone_from(b);
            f.blocks.push(to);
        }
        f.insts.clone_from(&self.insts);
        f.positions.clone_from(&self.positions);
        f.inst_results.clone_from(&self.inst_results);
        f.result_pool.clone_from(&self.result_pool);
        f.values.clone_from(&self.values);
        f.layout.clone_from(&self.layout);
        f.sigs.clone_from(&self.sigs);
        f.funcs.clone_from(&self.funcs);
        f.pending_aliases = self.pending_aliases;
        f.notes.clone_from(&self.notes);
        f.func_effects.clone_from(&self.func_effects);
        f.site_effects.clone_from(&self.site_effects);
        f.cells.clone_from(&self.cells);
        f
    }

    /// Drop the instructions, values and blocks nothing in the layout holds, and number the rest
    /// in layout order: what passes keep per number is small again, and they read memory in the
    /// order it is in. Does nothing, and returns false, while most of them are in use.
    ///
    /// Blocks have other numbers afterwards. `keep` are blocks the caller refers to: they are
    /// renumbered too, and exist even when nothing reaches them.
    pub(crate) fn compact<'a>(&mut self, keep: impl IntoIterator<Item = &'a mut Block>) -> bool {
        let live: usize = self.layout.iter().map(|b| self.blocks[b.index()].insts.len()).sum();
        if self.insts.len() < live + live / 3 + 64 {
            return false;
        }
        let reached = crate::cfg::reachable(self);
        self.layout.retain(|b| reached[b.index()]);
        self.resolve_aliases();
        const NONE: u32 = u32::MAX;
        let mut to = Function::reusing(std::mem::take(&mut self.name), std::mem::take(&mut self.sig));
        (to.any_nan, to.top, to.quick) = (self.any_nan, self.top, self.quick);
        to.reserve(live + live / 2);
        let mut block_of = vec![NONE; self.blocks.len()];
        for (n, b) in self.layout.iter().enumerate() {
            block_of[b.index()] = n as u32;
            to.layout.push(Block(n as u32));
        }
        let mut blocks = self.layout.len() as u32;
        for b in keep {
            let n = &mut block_of[b.index()];
            if *n == NONE {
                *n = blocks;
                blocks += 1;
            }
            *b = Block(*n);
        }
        while to.blocks.len() < blocks as usize {
            to.create_block();
        }
        let mut value_of = vec![NONE; self.values.len()];
        let layout = std::mem::take(&mut self.layout);
        for (n, &b) in layout.iter().enumerate() {
            let old = &mut self.blocks[b.index()];
            let new = &mut to.blocks[n];
            (new.cold, new.second) = (old.cold, old.second);
            (new.few_trips, new.many_trips, new.trips) = (old.few_trips, old.many_trips, old.trips);
            new.leaves = old.leaves.map(|l| block_of[l.index()]).filter(|&l| l != NONE).map(Block);
            std::mem::swap(&mut new.params, &mut old.params);
            std::mem::swap(&mut new.insts, &mut old.insts);
            for (k, p) in new.params.iter_mut().enumerate() {
                value_of[p.index()] = to.values.len() as u32;
                to.values.push(ValueData {
                    ty: self.values[p.index()].ty,
                    def: ValueDef::Param(Block(n as u32), k as u32),
                });
                *p = Value(to.values.len() as u32 - 1);
            }
            let mut insts = std::mem::take(&mut new.insts);
            for i in &mut insts {
                let from = *i;
                let inst = Inst(to.insts.len() as u32);
                to.insts.push(std::mem::replace(&mut self.insts[from.index()], InstData::Vzero));
                to.inst_results.push(to.result_pool.len() as u32);
                let end = self.inst_results.get(from.index() + 1).map_or(self.result_pool.len(), |&e| e as usize);
                for (k, v) in self.result_pool[self.inst_results[from.index()] as usize..end].iter().enumerate() {
                    value_of[v.index()] = to.values.len() as u32;
                    to.result_pool.push(Value(to.values.len() as u32));
                    to.values.push(ValueData { ty: self.values[v.index()].ty, def: ValueDef::Result(inst, k as u32) });
                }
                match self.notes.get(from.index()) {
                    Some(&Note::Mem(flags)) => to.set_mem_flags(inst, flags),
                    Some(&Note::Call(k)) => to.set_call_effects(inst, self.site_effects[k as usize]),
                    None => {}
                }
                if let Some(&position) = self.positions.get(from.index()).filter(|p| p.line != 0) {
                    to.positions.resize(inst.index(), SourcePosition::default());
                    to.positions.push(position);
                }
                *i = inst;
            }
            to.blocks[n].insts = insts;
        }
        for data in &mut to.insts {
            data.map_args(|v| {
                debug_assert_ne!(value_of[v.index()], NONE, "a value that no block defines");
                Value(value_of[v.index()])
            });
            data.for_each_successor_mut(|c| c.block = Block(block_of[c.block.index()]));
        }
        to.sigs.append(&mut self.sigs);
        to.funcs.append(&mut self.funcs);
        to.func_effects.append(&mut self.func_effects);
        to.cells.append(&mut self.cells);
        std::mem::replace(self, to).give_back();
        true
    }

    /// Make room for this many more instructions.
    pub fn reserve(&mut self, insts: usize) {
        self.insts.reserve(insts);
        self.inst_results.reserve(insts);
        self.result_pool.reserve(insts);
        self.values.reserve(insts);
        self.notes.reserve(insts);
        self.blocks.reserve(insts / 4);
        self.layout.reserve(insts / 4);
    }

    pub fn new(name: impl Into<String>, sig: Signature) -> Function {
        Function {
            name: name.into(),
            sig,
            ..Function::default()
        }
    }

    pub fn position(&self, inst: Inst) -> SourcePosition {
        self.positions.get(inst.index()).copied().unwrap_or_default()
    }

    pub fn set_position(&mut self, inst: Inst, position: SourcePosition) {
        if inst.index() >= self.positions.len() {
            if position.line == 0 {
                return;
            }
            self.positions.resize(inst.index() + 1, SourcePosition::default());
        }
        self.positions[inst.index()] = position;
    }

    pub fn entry(&self) -> Block {
        self.layout[0]
    }

    pub fn value_type(&self, v: Value) -> Type {
        self.values[v.index()].ty
    }

    pub fn results(&self, inst: Inst) -> &[Value] {
        let i = inst.index();
        let end = self
            .inst_results
            .get(i + 1)
            .map_or(self.result_pool.len(), |&e| e as usize);
        &self.result_pool[self.inst_results[i] as usize..end]
    }

    pub fn inst(&self, inst: Inst) -> &InstData {
        &self.insts[inst.index()]
    }

    pub fn import_signature(&mut self, sig: Signature) -> SigRef {
        if let Some(i) = self.sigs.iter().position(|s| *s == sig) {
            return SigRef(i as u32);
        }
        self.sigs.push(sig);
        SigRef(self.sigs.len() as u32 - 1)
    }

    pub fn import_function(&mut self, sig: Signature, id: u32) -> FuncRef {
        let sig = self.import_signature(sig);
        self.funcs.push(ExtFunc { sig, id });
        FuncRef(self.funcs.len() as u32 - 1)
    }

    /// [`Function::import_function`] with the effects every call to it has.
    pub fn import_function_with_effects(
        &mut self,
        sig: Signature,
        id: u32,
        effects: CallEffects,
    ) -> FuncRef {
        let f = self.import_function(sig, id);
        self.set_func_effects(f, effects);
        f
    }

    pub fn set_func_effects(&mut self, func: FuncRef, effects: CallEffects) {
        let i = func.index();
        if self.func_effects.len() <= i {
            self.func_effects.resize(i + 1, CallEffects::CLOBBERS_ALL);
        }
        self.func_effects[i] = effects;
    }

    pub fn func_effects(&self, func: FuncRef) -> CallEffects {
        self.func_effects
            .get(func.index())
            .copied()
            .unwrap_or_default()
    }

    /// Effects of the call `inst` alone (overriding its function's).
    pub fn set_call_effects(&mut self, inst: Inst, effects: CallEffects) {
        let last = self.site_effects.len();
        // Calls next to each other are often alike.
        if last == 0 || self.site_effects[last - 1] != effects {
            self.site_effects.push(effects);
        }
        self.note(inst, Note::Call(self.site_effects.len() as u32 - 1));
    }

    #[inline(always)]
    fn note(&mut self, inst: Inst, note: Note) {
        let i = inst.index();
        if self.notes.len() <= i {
            if note == Note::NONE {
                return;
            }
            self.notes.resize(i + 1, Note::NONE);
        }
        self.notes[i] = note;
    }

    /// The effects of `inst` when it is a call.
    pub fn call_effects(&self, inst: Inst) -> CallEffects {
        if let Some(&Note::Call(k)) = self.notes.get(inst.index()) {
            return self.site_effects[k as usize];
        }
        match self.inst(inst) {
            InstData::Call { func, .. } => self.func_effects(*func),
            _ => CallEffects::CLOBBERS_ALL,
        }
    }

    /// Memory of `class` is cells of `size` bytes (from the base its accesses are offsets of),
    /// each one value: a store into a cell changes what the rest of it means (a tag over a
    /// payload), so a load from the cell is not kept across it.
    pub fn set_cell(&mut self, class: AliasClass, size: u8) {
        self.cells.retain(|&(c, _)| c != class);
        self.cells.push((class, size));
    }

    /// The cell size of `class` (1 without cells).
    pub fn cell(&self, class: AliasClass) -> i64 {
        self.cells.iter().find(|&&(c, _)| c == class).map_or(1, |&(_, n)| n.max(1) as i64)
    }
    pub fn set_mem_flags(&mut self, inst: Inst, flags: MemFlags) {
        debug_assert!(
            flags.class.0 <= AliasClass::LAST,
            "alias class {} out of range",
            flags.class.0
        );
        self.note(inst, Note::Mem(flags));
    }

    pub fn mem_flags(&self, inst: Inst) -> MemFlags {
        match self.notes.get(inst.index()) {
            Some(&Note::Mem(flags)) => flags,
            _ => MemFlags::DEFAULT,
        }
    }

    /// Set the flags of the load defining `v`; false when `v` is not a load's result.
    pub fn mark_load(&mut self, v: Value, flags: MemFlags) -> bool {
        match self.values[self.resolve(v).index()].def {
            ValueDef::Result(inst, 0) if matches!(self.inst(inst), InstData::Load { .. }) => {
                self.set_mem_flags(inst, flags);
                true
            }
            _ => false,
        }
    }

    /// Carry `from`'s memory flags and call effects over to its copy `to`.
    pub fn copy_inst_meta(&mut self, from: Inst, to: Inst) {
        self.set_position(to, self.position(from));
        let mut note = self.notes.get(from.index()).copied().unwrap_or(Note::NONE);
        if let Note::Mem(flags) = &mut note {
            // A field's bound does not describe a wider load or a reinterpretation.
            if flags.holds == Holds::Length && !matches!(
                (self.inst(from), self.inst(to)),
                (InstData::Load { kind: a, .. }, InstData::Load { kind: b, .. }) if a == b
            ) {
                flags.holds = Holds::Any;
            }
        }
        self.note(to, note);
    }

    /// For a call writing memory of one class only at known bytes ([`CallEffects::at`]): the
    /// rest of what it writes, and those bytes as a store would write them (class, address,
    /// offset, size).
    pub fn call_writes_at(&self, inst: Inst) -> Option<(AliasSet, (AliasClass, Value, i32, u32))> {
        let (InstData::Call { args, .. } | InstData::CallIndirect { args, .. }) = self.inst(inst) else {
            return None;
        };
        let e = self.call_effects(inst);
        let at = e.at?;
        let base = self.resolve(*args.get(at.arg as usize)?);
        Some((e.writes.without(at.class), (at.class, base, at.offset, at.bytes)))
    }

    /// The memory `inst` may write that something was read from before.
    pub fn writes(&self, inst: Inst) -> AliasSet {
        match self.inst(inst) {
            InstData::Store { .. } => AliasSet::of(self.mem_flags(inst).class),
            InstData::Call { .. } | InstData::CallIndirect { .. } => self.call_effects(inst).writes,
            _ => AliasSet::NONE,
        }
    }

    pub fn create_block(&mut self) -> Block {
        self.blocks.push(self.spare_blocks.0.pop().unwrap_or_default());
        Block(self.blocks.len() as u32 - 1)
    }

    pub fn append_block_param(&mut self, block: Block, ty: Type) -> Value {
        let n = self.blocks[block.index()].params.len() as u32;
        let v = self.make_value(ty, ValueDef::Param(block, n));
        self.blocks[block.index()].params.push(v);
        v
    }

    fn make_value(&mut self, ty: Type, def: ValueDef) -> Value {
        self.values.push(ValueData { ty, def });
        Value(self.values.len() as u32 - 1)
    }

    /// The types an instruction produces: up to two directly, or a signature's results.
    pub fn result_types(&self, data: &InstData) -> ([Option<Type>; 2], Option<usize>) {
        let ty = |v: Value| self.value_type(v);
        let one = |t: Type| ([Some(t), None], None);
        match data {
            InstData::Vzero
            | InstData::VectorBinary { .. }
            | InstData::Vconst { .. }
            | InstData::Vsplat { .. } => one(Type::V128),
            InstData::Vextract { lane, .. } => one(lane.ty()),
            InstData::Iconst { ty, .. } => one(*ty),
            InstData::SymbolAddr { .. } => one(Type::I64),
            InstData::F32const { .. } => one(Type::F32),
            InstData::F64const { .. } => one(Type::F64),
            InstData::Unary { op, arg } => one(if *op == UnaryOp::Eqz {
                Type::I32
            } else {
                ty(*arg)
            }),
            InstData::Binary { args, .. } => one(ty(args[0])),
            InstData::CheckedBinary { args, .. } => ([Some(ty(args[0])), Some(Type::I32)], None),
            InstData::IntCmp { .. } | InstData::FloatCmp { .. } => one(Type::I32),
            InstData::Select { if_true, .. } => one(ty(*if_true)),
            InstData::Convert { to, .. } => one(*to),
            InstData::Load { kind, .. } => one(kind.ty()),
            InstData::Call { func, .. } => ([None, None], Some(self.funcs[func.index()].sig.index())),
            InstData::CallIndirect { sig, .. } => ([None, None], Some(sig.index())),
            _ => ([None, None], None),
        }
    }

    /// Create an instruction (not yet placed in a block) and its result values.
    #[inline]
    pub fn make_inst(&mut self, data: InstData) -> Inst {
        let (fixed, sig) = self.result_types(&data);
        let inst = Inst(self.insts.len() as u32);
        self.insts.push(data);
        self.inst_results.push(self.result_pool.len() as u32);
        let mut n = 0;
        for t in fixed.into_iter().flatten() {
            let v = self.make_value(t, ValueDef::Result(inst, n));
            self.result_pool.push(v);
            n += 1;
        }
        if let Some(sig) = sig {
            for i in 0..self.sigs[sig].results.len() {
                let t = self.sigs[sig].results[i];
                let v = self.make_value(t, ValueDef::Result(inst, n));
                self.result_pool.push(v);
                n += 1;
            }
        }
        inst
    }

    /// The I32 `x` when `v` is `FromSint(x)` to F64.
    pub fn exact_i32_source(&self, v: Value) -> Option<Value> {
        self.i32_roundtrip(v, ConvOp::ToSint)
    }

    /// Whether `v` was rounded to a whole number (or is no finite one).
    pub fn is_rounded(&self, v: Value) -> bool {
        self.rounded_within(v, 3)
    }

    fn rounded_within(&self, v: Value, depth: u32) -> bool {
        let ValueDef::Result(inst, 0) = self.values[self.resolve(v).index()].def else { return false };
        let of = |v: Value| depth != 0 && self.rounded_within(v, depth - 1);
        match *self.inst(inst) {
            InstData::Unary { op: UnaryOp::Floor | UnaryOp::Ceil | UnaryOp::Trunc | UnaryOp::Nearest, .. } => true,
            InstData::Binary { op: BinaryOp::Fadd | BinaryOp::Fsub, args: [a, b] } => {
                let one = self.value_type(b) == Type::F64 && self.const_bits(b).is_some_and(|k| f64::from_bits(k).fract() == 0.0);
                one && of(a)
            }
            InstData::Select { if_true, if_false, .. } => of(if_true) && of(if_false),
            _ => false,
        }
    }

    /// The bits of `v` when it is a constant.
    pub fn const_bits(&self, v: Value) -> Option<u64> {
        crate::opt::const_of(self, v)
    }

    /// The instruction whose only result `v` is.
    pub fn def_of(&self, v: Value) -> Option<&InstData> {
        match self.values[self.resolve(v).index()].def {
            ValueDef::Result(inst, 0) => Some(self.inst(inst)),
            _ => None,
        }
    }

    /// The F64 that `v` is, when it was made of the I32 that one [is](ConvOp::ToSintWhole).
    pub fn whole_source(&self, v: Value) -> Option<Value> {
        let int = self.exact_i32_source(v)?;
        match *self.def_of(int)? {
            InstData::Convert { op: ConvOp::ToSintWhole, arg, .. } if self.value_type(arg) == Type::F64 => Some(self.resolve(arg)),
            _ => None,
        }
    }

    /// The I64 that `v` (an F64) was converted from with `FromSint`, if it was.
    pub fn i64_source(&self, v: Value) -> Option<Value> {
        let ValueDef::Result(inst, 0) = self.values[self.resolve(v).index()].def else {
            return None;
        };
        match *self.inst(inst) {
            InstData::Convert { op: ConvOp::FromSint, to: Type::F64, arg } if self.value_type(arg) == Type::I64 => Some(self.resolve(arg)),
            _ => None,
        }
    }

    /// Recover the original bits through an exact I32 to F64 conversion.
    /// Unsigned input above i32::MAX only round-trips via modulo 2^32.
    pub fn i32_roundtrip(&self, v: Value, op: ConvOp) -> Option<Value> {
        if !matches!(op, ConvOp::ToInt32Modulo | ConvOp::ToSint | ConvOp::ToSintSat | ConvOp::ToSintAny | ConvOp::ToSintWhole) {
            return None;
        }
        let ValueDef::Result(inst, 0) = self.values[self.resolve(v).index()].def else {
            return None;
        };
        match *self.inst(inst) {
            InstData::Convert {
                op: from,
                to: Type::F64,
                arg,
            } if self.value_type(arg) == Type::I32
                && (from == ConvOp::FromSint || from == ConvOp::FromUint && op == ConvOp::ToInt32Modulo) =>
            {
                Some(self.resolve(arg))
            }
            _ => None,
        }
    }

    /// Whether `v` is an integer-to-float conversion: never NaN and never -0.0.
    pub fn is_int_to_float(&self, v: Value) -> bool {
        let ValueDef::Result(inst, 0) = self.values[self.resolve(v).index()].def else {
            return false;
        };
        matches!(
            self.inst(inst),
            InstData::Convert {
                op: ConvOp::FromSint | ConvOp::FromUint,
                ..
            }
        )
    }

    /// Follow alias chains to the defining value.
    pub fn resolve(&self, mut v: Value) -> Value {
        while let ValueDef::Alias(to) = self.values[v.index()].def {
            v = to;
        }
        v
    }

    /// Make `from` an alias of `to`; operands are rewritten by [`Function::resolve_aliases`].
    pub fn replace_uses(&mut self, from: Value, to: Value) {
        debug_assert_eq!(self.value_type(from), self.value_type(to));
        debug_assert_ne!(self.resolve(to), from, "alias cycle");
        self.values[from.index()].def = ValueDef::Alias(to);
        self.pending_aliases = true;
    }

    pub fn has_pending_aliases(&self) -> bool {
        self.pending_aliases
    }

    /// Rewrite every operand through its alias chain.
    pub fn resolve_aliases(&mut self) {
        if !self.pending_aliases {
            return;
        }
        self.pending_aliases = false;
        let values = &mut self.values;
        for data in &mut self.insts {
            data.map_args(|v| {
                let ValueDef::Alias(first) = values[v.index()].def else {
                    return v;
                };
                let mut root = first;
                while let ValueDef::Alias(to) = values[root.index()].def {
                    root = to;
                }
                // A backwards walk over block parameters can leave a chain
                // with a use at every link. Flatten it once, without an
                // extra scan or allocation for the usual single-hop case.
                if first != root {
                    let mut link = v;
                    while let ValueDef::Alias(next) = values[link.index()].def {
                        if next == root {
                            break;
                        }
                        values[link.index()].def = ValueDef::Alias(root);
                        link = next;
                    }
                }
                root
            });
        }
    }

    /// The terminator of `block`, if it has one.
    pub fn terminator(&self, block: Block) -> Option<Inst> {
        let last = *self.blocks[block.index()].insts.last()?;
        self.insts[last.index()].is_terminator().then_some(last)
    }

    pub fn successors(&self, block: Block) -> impl Iterator<Item = Block> + '_ {
        // Non-terminators have no successors. The same empty iterator
        // handles an unfinished block without a last instruction.
        self.blocks[block.index()].insts.last()
            .map(|t| self.inst(*t).successors())
            .unwrap_or_default()
            .iter()
            .map(|c| c.block)
    }

    /// Predecessor lists for every block (duplicates kept per edge).
    pub fn predecessors(&self) -> Vec<Vec<Block>> {
        let mut preds = vec![Vec::new(); self.blocks.len()];
        for &b in &self.layout {
            for s in self.successors(b) {
                preds[s.index()].push(b);
            }
        }
        preds
    }
}

impl fmt::Display for Function {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "function {}(", self.name)?;
        for (i, t) in self.sig.params.iter().enumerate() {
            if i > 0 {
                write!(f, ", ")?;
            }
            write!(f, "{t:?}")?;
        }
        write!(f, ") -> {:?} {{", self.sig.results)?;
        for (i, e) in self.funcs.iter().enumerate() {
            write!(f, "\n    fn{i} = import #{}", e.id)?;
        }
        for &b in &self.layout {
            let data = &self.blocks[b.index()];
            write!(f, "\n{b}(")?;
            for (i, &p) in data.params.iter().enumerate() {
                if i > 0 {
                    write!(f, ", ")?;
                }
                write!(f, "{p}: {:?}", self.value_type(p))?;
            }
            writeln!(f, "):{}", if data.cold { " cold" } else { "" })?;
            for &inst in &data.insts {
                let results = self.results(inst);
                write!(f, "    ")?;
                if !results.is_empty() {
                    let names: Vec<String> = results.iter().map(|v| v.to_string()).collect();
                    write!(f, "{} = ", names.join(", "))?;
                }
                write!(f, "{:?}", self.insts[inst.index()])?;
                let flags = self.mem_flags(inst);
                if flags != MemFlags::DEFAULT {
                    write!(f, " [{flags}]")?;
                }
                if matches!(self.insts[inst.index()], InstData::Call { .. } | InstData::CallIndirect { .. }) {
                    let e = self.call_effects(inst);
                    if e != CallEffects::CLOBBERS_ALL {
                        write!(f, " [reads {:x} writes {:x}]", e.reads.0, e.writes.0)?;
                    }
                }
                writeln!(f)?;
            }
        }
        write!(f, "}}")
    }
}
