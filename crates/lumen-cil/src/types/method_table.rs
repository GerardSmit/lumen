//! The CoreCLR `MethodTable` record, laid out as `System.Private.CoreLib` reads it from managed
//! code (`RuntimeHelpers.CoreCLR.cs`, struct `MethodTable`, 64-bit, non-debug offsets).
//!
//! CoreCLR's managed library does not go through opaque handles: `object.GetType()`, casting,
//! `Array`, `RuntimeHelpers` and `Unsafe` read `[MethodTable*][fields...]` and
//! `[MethodTable*][uint Length][uint Padding][data]` directly. So every CIL type owns one of these
//! records at a stable address, and every object's first word is a pointer to it ([`Obj::mt`]
//! in `heap.rs`). Lumen's own data hangs off the record (`type_id`, after the CoreCLR part), so
//! the runtime gets from an object to its [`TypeDesc`](super::TypeDesc) with one load.
//!
//! Only the fields CoreLib reads are meaningful; the rest are zero. `AuxiliaryData` points at a
//! zeroed block of the size CoreLib's `MethodTableAuxiliaryData` view needs (P1-1 fills what
//! `RuntimeType` caching uses).

/// `MethodTable.Flags` (low 16 bits double as `ComponentSize` for arrays and strings).
pub mod flags {
    pub const CATEGORY_MASK: u32 = 0x000F_0000;
    pub const CATEGORY_VALUE_TYPE: u32 = 0x0004_0000;
    pub const CATEGORY_NULLABLE: u32 = 0x0005_0000;
    pub const CATEGORY_PRIMITIVE: u32 = 0x0006_0000;
    pub const CATEGORY_TRUE_PRIMITIVE: u32 = 0x0007_0000;
    pub const CATEGORY_ARRAY: u32 = 0x0008_0000;
    pub const CATEGORY_INTERFACE: u32 = 0x000C_0000;
    pub const GENERIC_INST: u32 = 0x0000_0010;
    pub const SHARED_INST: u32 = 0x0000_0020;
    pub const TYPICAL_INST: u32 = 0x0000_0030;
    pub const HAS_DEFAULT_CTOR: u32 = 0x0000_0200;
    pub const BY_REF_LIKE: u32 = 0x0000_1000;
    pub const HAS_FINALIZER: u32 = 0x0010_0000;
    pub const CONTAINS_GC_POINTERS: u32 = 0x0100_0000;
    pub const CONTAINS_GENERIC_VARIABLES: u32 = 0x2000_0000;
    pub const HAS_COMPONENT_SIZE: u32 = 0x8000_0000;
}

/// The zeroed `MethodTableAuxiliaryData` block (cold per-type data).
#[repr(C)]
pub struct AuxiliaryData(pub [u64; 4]);

#[repr(C)]
pub struct MethodTable {
    /// `0x00`: flags; the low `u16` is `ComponentSize` when `HAS_COMPONENT_SIZE` is set.
    pub flags: u32,
    /// `0x04`: instance size including the method table word and the sync block word.
    pub base_size: u32,
    /// `0x08`: `m_dwFlags2`.
    pub flags2: u32,
    /// `0x0C`
    pub num_virtuals: u16,
    /// `0x0E`
    pub interface_count: u16,
    /// `0x10`
    pub parent: *const MethodTable,
    /// `0x18`: `m_pModule`.
    pub module: *const u8,
    /// `0x20`
    pub auxiliary_data: *const AuxiliaryData,
    /// `0x28`: `m_pEEClass` / canonical method table.
    pub canon: *const u8,
    /// `0x30`: element type (arrays, byrefs, pointers) or `PerInstInfo` (generic instances).
    pub element_type: *const u8,
    /// `0x38`: interface map, or the nullable unbox data.
    pub interface_map: *const *const MethodTable,
    /// `0x40`: Lumen's side data (not part of CoreCLR's record): the owning `TypeId`.
    pub type_id: u32,
    pub _reserved: u32,
}

const _: () = {
    assert!(std::mem::offset_of!(MethodTable, base_size) == 0x04);
    assert!(std::mem::offset_of!(MethodTable, interface_count) == 0x0E);
    assert!(std::mem::offset_of!(MethodTable, parent) == 0x10);
    assert!(std::mem::offset_of!(MethodTable, auxiliary_data) == 0x20);
    assert!(std::mem::offset_of!(MethodTable, element_type) == 0x30);
    assert!(std::mem::offset_of!(MethodTable, interface_map) == 0x38);
    assert!(std::mem::offset_of!(MethodTable, type_id) == 0x40);
};

/// Size of an object header: the method table word (the sync block word precedes the reference
/// in CoreCLR and is accounted for in `base_size`, not stored).
pub const OBJECT_HEADER: u32 = 8;
/// `base_size` of an object with no fields (method table + sync block + padding).
pub const MIN_OBJECT_SIZE: u32 = 24;

impl MethodTable {
    pub fn new(type_id: u32, flags: u32, base_size: u32) -> Box<MethodTable> {
        let aux: &'static AuxiliaryData = Box::leak(Box::new(AuxiliaryData([0; 4])));
        Box::new(MethodTable {
            flags,
            base_size,
            flags2: 0,
            num_virtuals: 0,
            interface_count: 0,
            parent: std::ptr::null(),
            module: std::ptr::null(),
            auxiliary_data: aux,
            canon: std::ptr::null(),
            element_type: std::ptr::null(),
            interface_map: std::ptr::null(),
            type_id,
            _reserved: 0,
        })
    }
}
