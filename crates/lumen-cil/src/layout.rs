//! The unmanaged layout of types, as CoreCLR computes it: sizes, alignments and field offsets of
//! value types (`StructLayout` sequential and explicit, `Pack`, `Size`). It is what `sizeof`,
//! `Unsafe.SizeOf`, `stackalloc` and every access through an unmanaged pointer use; managed
//! structs keep their fields in value slots (`valuetypes`) and never need the offsets.

use std::rc::Rc;

use crate::extops::ind;
use crate::metadata::assembly::Result;
use crate::metadata::{AsmId, SigType};
use crate::types::{TypeId, TypeKind, TypeSystem};

/// What a location of memory holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Loc {
    /// A primitive or pointer of the [`ind`] kind.
    Scalar(u32),
    /// A value type of the type.
    Struct(TypeId),
    /// A managed reference: cannot live in unmanaged memory.
    Ref,
}

#[derive(Clone, Copy, Debug)]
pub struct Shape {
    pub size: u32,
    pub align: u32,
    pub loc: Loc,
    pub blittable: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct FieldLoc {
    pub offset: u32,
    pub size: u32,
    pub loc: Loc,
}

/// Layout of one value type; `fields` is indexed by instance-field slot.
#[derive(Debug)]
pub struct Layout {
    pub size: u32,
    pub align: u32,
    pub fields: Vec<FieldLoc>,
    pub blittable: bool,
}

const POINTER: u32 = 8;
const DEFAULT_PACK: u32 = 8;

fn align_up(x: u32, a: u32) -> u32 {
    let a = a.max(1);
    x.div_ceil(a) * a
}

fn scalar(size: u32, kind: u32) -> Shape {
    Shape { size, align: size, loc: Loc::Scalar(kind), blittable: true }
}

fn primitive_by_name(name: &str) -> Option<Shape> {
    Some(match name {
        "System.Boolean" | "System.Byte" => scalar(1, ind::U1),
        "System.SByte" => scalar(1, ind::I1),
        "System.Char" | "System.UInt16" => scalar(2, ind::U2),
        "System.Int16" => scalar(2, ind::I2),
        "System.Int32" => scalar(4, ind::I4),
        "System.UInt32" => scalar(4, ind::U4),
        "System.Int64" | "System.UInt64" => scalar(8, ind::I8),
        "System.Single" => scalar(4, ind::R4),
        "System.Double" => scalar(8, ind::R8),
        "System.IntPtr" | "System.UIntPtr" => scalar(8, ind::I),
        _ => return None,
    })
}

impl TypeSystem {
    /// Size, alignment and kind of memory of a signature type in the context of `asm`.
    pub fn shape_of(&mut self, asm: AsmId, t: &SigType) -> Result<Shape> {
        Ok(match t {
            SigType::Bool | SigType::U1 => scalar(1, ind::U1),
            SigType::I1 => scalar(1, ind::I1),
            SigType::Char | SigType::U2 => scalar(2, ind::U2),
            SigType::I2 => scalar(2, ind::I2),
            SigType::I4 => scalar(4, ind::I4),
            SigType::U4 => scalar(4, ind::U4),
            SigType::I8 | SigType::U8 => scalar(8, ind::I8),
            SigType::R4 => scalar(4, ind::R4),
            SigType::R8 => scalar(8, ind::R8),
            SigType::IntPtr | SigType::UIntPtr | SigType::Ptr(_) | SigType::FnPtr(_) => scalar(POINTER, ind::I),
            SigType::ByRef(_) | SigType::String | SigType::Object | SigType::Class(_) | SigType::Array(..) | SigType::SzArray(_) => {
                Shape { size: POINTER, align: POINTER, loc: Loc::Ref, blittable: false }
            }
            SigType::GenericInst { value_type: false, .. } => Shape { size: POINTER, align: POINTER, loc: Loc::Ref, blittable: false },
            SigType::ValueType(tok) => {
                let d = self.universe.resolve_type(asm, *tok).ok_or("cannot resolve a value type")?;
                let id = self.type_from_def(d)?;
                if let Some(p) = primitive_by_name(&self.ty(id).name) {
                    return Ok(p);
                }
                match self.ty(id).kind {
                    TypeKind::Enum => {
                        let u = self.enum_underlying(asm, *tok).ok_or("enum without a value field")?;
                        return self.shape_of(asm, &u);
                    }
                    TypeKind::Struct => {
                        let l = self.layout_of(id)?;
                        Shape { size: l.size, align: l.align, loc: Loc::Struct(id), blittable: l.blittable }
                    }
                    _ => Shape { size: POINTER, align: POINTER, loc: Loc::Ref, blittable: false },
                }
            }
            SigType::GenericInst { .. } | SigType::Var(_) | SigType::MVar(_) => {
                return Err("the layout of a generic value type needs its instantiation (P1-4)".into())
            }
            SigType::Void | SigType::TypedRef => return Err(format!("{t:?} has no layout")),
        })
    }

    /// The layout of struct `t` (computed once).
    pub fn layout_of(&mut self, t: TypeId) -> Result<Rc<Layout>> {
        if let Some(l) = self.layouts.borrow().get(&t) {
            return Ok(l.clone());
        }
        let ty = self.ty(t);
        let def = ty.def.ok_or("a type without a definition has no layout")?;
        let fields: Vec<_> = ty.fields.iter().copied().filter(|&f| !self.field(f).is_static()).collect();
        let asm = self.universe.get(def.asm).clone();
        let explicit = asm.type_layout_flags(def.rid) == 0x10;
        let (pack, class_size) = asm.class_layout(def.rid).unwrap_or((0, 0));
        let pack = if pack == 0 { DEFAULT_PACK } else { pack as u32 };

        let mut out = Vec::with_capacity(fields.len());
        let (mut cursor, mut align, mut end, mut blittable) = (0u32, 1u32, 0u32, true);
        for &f in &fields {
            let (fasm, fty, frid) = {
                let fd = self.field(f);
                (fd.asm, fd.ty.clone(), fd.rid)
            };
            let shape = self.shape_of(fasm, &fty)?;
            let falign = shape.align.min(pack).max(1);
            let offset = if explicit { asm.field_offset(frid).unwrap_or(0) } else { align_up(cursor, falign) };
            cursor = offset + shape.size;
            end = end.max(cursor);
            align = align.max(falign);
            blittable &= shape.blittable;
            out.push(FieldLoc { offset, size: shape.size, loc: shape.loc });
        }
        let mut size = align_up(end, align);
        if class_size > size {
            size = class_size;
        }
        if size == 0 {
            size = 1;
        }
        let l = Rc::new(Layout { size, align, fields: out, blittable });
        self.layouts.borrow_mut().insert(t, l.clone());
        Ok(l)
    }

    /// `sizeof` of a signature type.
    pub fn size_of(&mut self, asm: AsmId, t: &SigType) -> Result<u32> {
        Ok(self.shape_of(asm, t)?.size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alignment() {
        assert_eq!(align_up(0, 8), 0);
        assert_eq!(align_up(1, 8), 8);
        assert_eq!(align_up(9, 4), 12);
    }
}
