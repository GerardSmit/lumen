//! Memory accesses known to bytecode scalar replacement and native lowering.
//! The interpreter can promote plain storage without a code generator.

/// A checked address in a tagged slot. The optional header describes an
/// inline allocation with a non-null type pointer and flags that must be clear.
#[derive(Clone, Copy, Debug)]
pub struct MemoryBase {
    pub reg: u8,
    pub tag: u8,
    /// The tag of 64-bit integers that are addresses just as well.
    pub integer: Option<u8>,
    pub offset: i32,
    pub header: Option<(i32, i32, u32)>,
}

/// How a trivial value is stored in memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemWidth {
    /// A 32-bit integer payload, narrowed in memory.
    I8,
    U8,
    I16,
    U16,
    /// Four bytes, an integer or a float.
    Word,
    /// Eight bytes.
    Wide,
    /// A pointer in the low part of eight bytes.
    Pointer,
    /// An unsigned four-byte count with a 64-bit payload (loads only).
    Length,
}

/// The layout of one-dimensional arrays, as offsets from the handle's target.
#[derive(Clone, Copy, Debug)]
pub struct ArrayLayout {
    /// The unsigned 32-bit length.
    pub len: i32,
    /// The elements, or a pointer to them when the flag is set.
    pub data: i32,
    pub outside: (i32, u32),
    /// The type pointer, and in what it points at the 16-bit element size.
    pub size: (i32, i32),
}

/// What an element instruction does with the element it addresses.
#[derive(Clone, Copy, Debug)]
pub enum ElementOp {
    /// Its address; the element size comes from the array's type.
    Address { dst: u8, tag: u8 },
    Load { dst: u8, tag: u8, width: MemWidth },
    /// A counted handle, see [`MemoryOp::LoadHandle`].
    LoadHandle { dst: u8, tag: u8, bias: i32 },
    Store { src: u8, tag: u8, width: MemWidth },
}

/// Memory operations without a write barrier. When a guard fails, the instruction's own leaf or
/// helper runs instead, before any register or memory changed.
#[derive(Clone, Copy, Debug)]
pub enum MemoryOp {
    /// `body`: where the header's flags are set, the object has only its header in place and
    /// behind that, aligned to 8, a pointer to the rest. The size of the header is the u16 at
    /// `body.0` of the type, counted from `body.1`.
    Address { base: MemoryBase, dst: u8, tag: u8, body: Option<(i32, i32)> },
    Load { base: MemoryBase, dst: u8, tag: u8, width: MemWidth },
    /// A counted handle stored as its target's address plus `bias`, or zero for nil.
    LoadHandle { base: MemoryBase, dst: u8, tag: u8, bias: i32 },
    Store { base: MemoryBase, src: u8, tag: u8, width: MemWidth },
    Copy { dst: MemoryBase, src: Option<MemoryBase>, bytes: u8 },
    /// Whether the 32-bit word at `through.1` of what the pointer at `through.0` points at is
    /// `word`, as 1 or 0.
    Is { base: MemoryBase, through: (i32, i32), word: u32, dst: u8, tag: u8 },
    /// Element `R(index)`, an integer of tag `index.1`, of the array at `array`.
    Element { array: MemoryBase, index: (u8, u8), layout: ArrayLayout, op: ElementOp },
}
