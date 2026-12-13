//! Metadata tables the object model reads: interface implementations, explicit method
//! implementations (`MethodImpl`), explicit field offsets, class layout and RVA fields. Indexed
//! once per assembly, on first use.

use std::collections::HashMap;

use cildec::tables::{ClassLayoutRow, FieldLayoutRow, FieldRvaRow, InterfaceImplRow, MethodImplRow};
use cildec::Token;

use super::assembly::Assembly;

#[derive(Default)]
pub struct ObjIndex {
    ifaces: HashMap<u32, Vec<Token>>,
    impls: HashMap<u32, Vec<(Token, Token)>>,
    field_offsets: HashMap<u32, u32>,
    class_layout: HashMap<u32, (u16, u32)>,
    field_rva: HashMap<u32, u32>,
}

impl Assembly {
    fn obj_index(&self) -> &ObjIndex {
        self.objects.get_or_init(|| {
            let mut ix = ObjIndex::default();
            let t = self.metadata().tables();
            for (_, row) in t.iter::<InterfaceImplRow>() {
                if let Ok(r) = row {
                    ix.ifaces.entry(r.class.get()).or_default().push(r.interface);
                }
            }
            for (_, row) in t.iter::<MethodImplRow>() {
                if let Ok(r) = row {
                    ix.impls.entry(r.class.get()).or_default().push((r.method_body, r.method_declaration));
                }
            }
            for (_, row) in t.iter::<FieldLayoutRow>() {
                if let Ok(r) = row {
                    ix.field_offsets.insert(r.field.get(), r.offset);
                }
            }
            for (_, row) in t.iter::<ClassLayoutRow>() {
                if let Ok(r) = row {
                    ix.class_layout.insert(r.parent.get(), (r.packing_size, r.class_size));
                }
            }
            for (_, row) in t.iter::<FieldRvaRow>() {
                if let Ok(r) = row {
                    ix.field_rva.insert(r.field.get(), r.rva);
                }
            }
            ix
        })
    }

    /// The `TypeDefOrRef` tokens of the interfaces `TypeDef` `rid` declares it implements.
    pub fn interface_impls(&self, rid: u32) -> &[Token] {
        self.obj_index().ifaces.get(&rid).map_or(&[], Vec::as_slice)
    }

    /// `(body, declaration)` `MethodDefOrRef` tokens of the explicit method implementations of
    /// `TypeDef` `rid`.
    pub fn method_impls(&self, rid: u32) -> &[(Token, Token)] {
        self.obj_index().impls.get(&rid).map_or(&[], Vec::as_slice)
    }

    /// The explicit `FieldOffset` of `Field` `rid`.
    pub fn field_offset(&self, rid: u32) -> Option<u32> {
        self.obj_index().field_offsets.get(&rid).copied()
    }

    /// `(packing size, class size)` of `TypeDef` `rid` when it has a `ClassLayout` row.
    pub fn class_layout(&self, rid: u32) -> Option<(u16, u32)> {
        self.obj_index().class_layout.get(&rid).copied()
    }

    /// The RVA of the initial data of `Field` `rid`, and that data (`len` bytes).
    pub fn field_data(&self, rid: u32, len: usize) -> Option<&'static [u8]> {
        let rva = *self.obj_index().field_rva.get(&rid)?;
        self.image().rva_slice(rva, len).ok()
    }

    /// Whether `TypeDef` `rid` has the `beforefieldinit` flag.
    pub fn before_field_init(&self, rid: u32) -> bool {
        self.type_def(rid).map(|r| r.flags & 0x0010_0000 != 0).unwrap_or(false)
    }

    /// The `TypeAttributes` of `TypeDef` `rid`.
    pub fn type_flags(&self, rid: u32) -> u32 {
        self.type_def(rid).map(|r| r.flags).unwrap_or(0)
    }

    /// Whether `TypeDef` `rid` is declared `[StructLayout(Sequential)]` or `Explicit` (layout kind 1 or 2).
    pub fn layout_kind(&self, rid: u32) -> u8 {
        self.type_def(rid).map(|r| r.layout_kind()).unwrap_or(0)
    }
}
