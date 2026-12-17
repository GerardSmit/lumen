//! Field layout and the CoreCLR-shaped method table of every type.
//!
//! Offsets follow CoreCLR's managed view: an instance field of a class is addressed from
//! `reference + 8`, so `FieldDesc::offset` counts from the first field; a struct's fields are
//! addressed from the start of the value, and a boxed struct keeps the value at `reference + 8`.
//! Auto-layout classes (every C# class) place object references first and the rest by
//! alignment, largest first, as CoreCLR does; sequential structs keep declaration order;
//! explicit layouts use the `FieldOffset` table. The result is written into the type's
//! [`MethodTable`](super::MethodTable): `BaseSize`, `ComponentSize`, flags, the parent and the
//! reference map the collector walks.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use cildec::{TableId, Token};

use super::method_table::{flags, Shape, MIN_OBJECT_SIZE};
use super::{FieldId, MethodId, Prim, TypeDesc, TypeId, TypeKind, TypeSystem};
use crate::metadata::assembly::Result;
use crate::metadata::{AsmId, SigType};

/// The assembly that defines `System.Object`.
pub const CORELIB: &str = "System.Private.CoreLib";

/// How a field or array element is stored in memory, which is also how it is loaded and stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Store {
    I1,
    U1,
    I2,
    U2,
    /// `int32` and `uint32`: the stack value is an `int32` either way.
    I4,
    I8,
    R4,
    R8,
    /// `native int` / `native uint`.
    NInt,
    /// An unmanaged or managed pointer (`T*`, `ref T` fields of ref structs).
    Ptr,
    /// An object reference: the managed address of a counted object, or 0.
    Ref,
    /// An inline value type (loaded and stored by the value-type support).
    Struct,
}

impl Store {
    pub const ALL: [Store; 12] =
        [Store::I1, Store::U1, Store::I2, Store::U2, Store::I4, Store::I8, Store::R4, Store::R8, Store::NInt, Store::Ptr, Store::Ref, Store::Struct];

    pub fn from_u8(n: u8) -> Store {
        Self::ALL.get(n as usize).copied().unwrap_or(Store::Struct)
    }

    pub fn size(self) -> usize {
        match self {
            Store::I1 | Store::U1 => 1,
            Store::I2 | Store::U2 => 2,
            Store::I4 | Store::R4 => 4,
            Store::I8 | Store::R8 | Store::NInt | Store::Ptr | Store::Ref => 8,
            Store::Struct => 0,
        }
    }

    pub fn of_prim(p: Prim) -> Store {
        match p {
            Prim::Bool | Prim::U1 => Store::U1,
            Prim::I1 => Store::I1,
            Prim::Char | Prim::U2 => Store::U2,
            Prim::I2 => Store::I2,
            Prim::I4 | Prim::U4 => Store::I4,
            Prim::I8 | Prim::U8 => Store::I8,
            Prim::R4 => Store::R4,
            Prim::R8 => Store::R8,
            Prim::IntPtr | Prim::UIntPtr => Store::NInt,
        }
    }
}

/// Size, alignment, storage and reference offsets (from the start of the field) of one field type.
pub struct FieldLay {
    pub store: Store,
    pub size: u32,
    pub align: u32,
    pub refs: Vec<u32>,
}

impl FieldLay {
    fn scalar(store: Store) -> FieldLay {
        let n = store.size() as u32;
        FieldLay { store, size: n, align: n, refs: Vec::new() }
    }

    fn reference() -> FieldLay {
        FieldLay { store: Store::Ref, size: 8, align: 8, refs: vec![0] }
    }
}

/// Layout, dispatch and casting state of a type.
#[derive(Default)]
pub struct ObjInfo {
    /// 0: not laid out, 1: in progress, 2: done.
    pub layout: Cell<u8>,
    /// Bytes of fields (a class: after the method table word, rounded to 8; a struct: its size).
    pub size: Cell<u32>,
    pub align: Cell<u32>,
    pub has_refs: Cell<bool>,
    /// The override of Object.Finalize, known before the first allocation.
    pub finalizer: Cell<Option<MethodId>>,
    /// The primitive a CoreLib type is (`System.Int32` is `I4`).
    pub prim: Cell<Option<Prim>>,
    /// The type has `beforefieldinit`: its `.cctor` runs at the first static field access.
    pub before_field_init: bool,
    /// 0: vtable and interface map not built, 1: in progress, 2: done.
    pub dispatch: Cell<u8>,
    /// Every interface the type implements, inherited and transitive.
    pub all_interfaces: RefCell<Vec<TypeId>>,
}

/// Per-runtime caches of the object model.
#[derive(Default)]
pub struct ObjState {
    corelib: Option<AsmId>,
    known: HashMap<&'static str, TypeId>,
    arrays: HashMap<(TypeId, u32), TypeId>,
    pub(super) casts: RefCell<HashMap<(TypeId, TypeId), bool>>,
    pub(super) virtuals: lumen_vm::exec::VirtualCache<TypeId, (MethodId, bool)>,
    pub(crate) frames: HashMap<(u32, Vec<u32>), TypeId>,
}

pub fn prim_of_name(name: &str) -> Option<Prim> {
    Some(match name {
        "System.Boolean" => Prim::Bool,
        "System.Char" => Prim::Char,
        "System.SByte" => Prim::I1,
        "System.Byte" => Prim::U1,
        "System.Int16" => Prim::I2,
        "System.UInt16" => Prim::U2,
        "System.Int32" => Prim::I4,
        "System.UInt32" => Prim::U4,
        "System.Int64" => Prim::I8,
        "System.UInt64" => Prim::U8,
        "System.Single" => Prim::R4,
        "System.Double" => Prim::R8,
        "System.IntPtr" => Prim::IntPtr,
        "System.UIntPtr" => Prim::UIntPtr,
        _ => return None,
    })
}

fn prim_type_name(p: Prim) -> &'static str {
    match p {
        Prim::Bool => "System.Boolean",
        Prim::Char => "System.Char",
        Prim::I1 => "System.SByte",
        Prim::U1 => "System.Byte",
        Prim::I2 => "System.Int16",
        Prim::U2 => "System.UInt16",
        Prim::I4 => "System.Int32",
        Prim::U4 => "System.UInt32",
        Prim::I8 => "System.Int64",
        Prim::U8 => "System.UInt64",
        Prim::R4 => "System.Single",
        Prim::R8 => "System.Double",
        Prim::IntPtr => "System.IntPtr",
        Prim::UIntPtr => "System.UIntPtr",
    }
}

fn align_up(x: u32, a: u32) -> u32 {
    let a = a.max(1);
    x.div_ceil(a) * a
}

impl TypeSystem {
    // ---- well-known types ---------------------------------------------------------------------

    pub fn corelib_asm(&mut self) -> Result<AsmId> {
        if let Some(a) = self.obj.corelib {
            return Ok(a);
        }
        let a = self.universe.assembly_named(CORELIB).ok_or_else(|| format!("{CORELIB} was not found"))?;
        self.obj.corelib = Some(a);
        Ok(a)
    }

    /// Handle structs are a single, traced reference in CoreLib. Check
    /// that contract for both IL loads and host-produced struct returns.
    pub(crate) fn reference_handle_type(&mut self, name: &'static str) -> Result<TypeId> {
        let handle = self.known_type(name)?;
        self.ensure_layout(handle)?;
        let ty = self.ty(handle);
        if ty.obj.size.get() != Store::Ref.size() as u32 || ty.mt.ref_offsets() != [0] {
            return Err(format!("unsupported {name} layout"));
        }
        Ok(handle)
    }

    /// A type of the core library by full name (`System.Object`).
    pub fn known_type(&mut self, full: &'static str) -> Result<TypeId> {
        if let Some(&t) = self.obj.known.get(full) {
            return Ok(t);
        }
        let asm = self.corelib_asm()?;
        let (ns, name) = full.rsplit_once('.').unwrap_or(("", full));
        let d = self.universe.find_in(asm, ns, name).ok_or_else(|| format!("{full} is missing from {CORELIB}"))?;
        let t = self.type_from_def(d)?;
        self.obj.known.insert(full, t);
        Ok(t)
    }

    pub fn prim_type(&mut self, p: Prim) -> Result<TypeId> {
        self.known_type(prim_type_name(p))
    }

    /// Whether `t` is a `ref struct`: it may hold a managed pointer.
    pub fn is_byref_like(&self, t: TypeId) -> bool {
        self.ty(t).def.is_some_and(|d| self.universe.get(d.asm).is_byref_like(d.rid))
    }

    pub fn is_value_type(&self, t: TypeId) -> bool {
        matches!(self.ty(t).kind, TypeKind::Struct | TypeKind::Enum | TypeKind::Primitive(_))
    }

    /// System.Type.IsPrimitive excludes enums. The loader records the
    /// CoreLib identity independently of how the struct is laid out.
    pub(crate) fn is_primitive(&self, t: TypeId) -> bool {
        self.ty(t).obj.prim.get().is_some()
    }

    /// The primitive a type is: a CoreLib primitive struct, or the underlying type of an enum.
    pub fn prim_of_type(&mut self, t: TypeId) -> Option<Prim> {
        if let Some(p) = self.ty(t).obj.prim.get() {
            return Some(p);
        }
        if self.ty(t).kind == TypeKind::Enum {
            let f = self.ty(t).fields.iter().copied().find(|&f| !self.field(f).is_static())?;
            return self.prim_of(&self.field(f).ty.clone());
        }
        None
    }

    // ---- type tokens and signatures -----------------------------------------------------------

    pub fn type_of_token(&mut self, asm: AsmId, tok: Token) -> Result<TypeId> {
        match tok.table() {
            Some(TableId::TypeDef | TableId::TypeRef) => {
                let d = self.universe.resolve_type(asm, tok).ok_or_else(|| {
                    format!("cannot resolve type {} (referenced from {})", self.token_type_name(asm, tok).unwrap_or_default(), self.universe.get(asm).name)
                })?;
                self.type_from_def(d)
            }
            Some(TableId::TypeSpec) => {
                let sig = self.universe.get(asm).type_spec_sig(tok.rid())?;
                self.type_of_sig(asm, &sig)
            }
            _ => Err(format!("bad type token {:#x}", tok.value())),
        }
    }

    pub fn type_of_sig(&mut self, asm: AsmId, t: &SigType) -> Result<TypeId> {
        self.type_of_sig_in(asm, t, &crate::generics::GenericArgs::default())
    }

    /// The array type of `elem`: single-dimensional for `rank == 0`, else multi-dimensional.
    pub fn array_type(&mut self, elem: TypeId, rank: u32) -> Result<TypeId> {
        if let Some(&t) = self.obj.arrays.get(&(elem, rank)) {
            return Ok(t);
        }
        // The metadata encoding uses rank zero only internally for SZARRAY.
        // Validate before allocating the type name or computing header sizes.
        if rank > 32 {
            return Err("System.TypeLoadException: array rank exceeds 32".into());
        }
        // Open arrays participate in reflection and signature identity.
        // They never acquire a physical element layout or backing storage.
        let open = self.ty(elem).mt.flags & flags::CONTAINS_GENERIC_VARIABLES;
        if open == 0 {
            self.ensure_layout(elem)?;
        }
        let array_base = self.known_type("System.Array")?;
        self.ensure_layout(array_base)?;
        let (_, size, refs) = if open == 0 {
            self.elem_storage(elem)?
        } else {
            (Store::Struct, 0, Vec::new())
        };
        let id = TypeId(self.types.len() as u32);
        let suffix = match rank {
            0 => String::new(),
            1 => "*".to_string(),
            _ => ",".repeat(rank as usize - 1),
        };
        let name = format!("{}[{suffix}]", self.ty(elem).name);
        let kind = if rank == 0 { TypeKind::SzArray } else { TypeKind::Array { rank } };
        let mut td = TypeDesc::blank(id, kind, name.into(), flags::CATEGORY_ARRAY | flags::HAS_COMPONENT_SIZE | open | size as u32);
        td.element = Some(elem);
        td.base.set(Some(array_base));
        td.obj.layout.set(2);
        td.obj.size.set(0);
        td.obj.align.set(8);
        self.types.push(td);
        self.obj.arrays.insert((elem, rank), id);
        let elem_mt: *const u8 = (&*self.ty(elem).mt as *const super::MethodTable).cast();
        let parent: *const super::MethodTable = &*self.ty(array_base).mt;
        let mt = &mut *self.types[id.0 as usize].mt;
        mt.base_size = if rank == 0 { 24 } else { 24 + 8 * rank };
        mt.shape = if rank == 0 { Shape::SzArray } else { Shape::MdArray };
        mt.rank = rank as u8;
        mt.data_off = (16 + 8 * rank) as u16;
        mt.element_type = elem_mt;
        mt.parent = parent;
        if !refs.is_empty() {
            mt.flags |= flags::CONTAINS_GC_POINTERS;
        }
        mt.set_refs(refs);
        Ok(id)
    }

    /// Storage of an element of type `elem`: how it is stored, its size and its reference offsets.
    fn elem_storage(&mut self, elem: TypeId) -> Result<(Store, usize, Vec<u32>)> {
        match self.ty(elem).kind {
            TypeKind::Class | TypeKind::Interface | TypeKind::Delegate | TypeKind::SzArray | TypeKind::Array { .. } => Ok((Store::Ref, 8, vec![0])),
            kind if kind.is_address() => Ok((Store::Ptr, 8, Vec::new())),
            TypeKind::GenericParam { .. } => Err("an open generic parameter has no storage layout".into()),
            _ => {
                if let Some(p) = self.prim_of_type(elem) {
                    let s = Store::of_prim(p);
                    return Ok((s, s.size(), Vec::new()));
                }
                self.ensure_layout(elem)?;
                let o = &self.ty(elem).obj;
                let refs = self.ty(elem).mt.ref_offsets().to_vec();
                Ok((Store::Struct, o.size.get() as usize, refs))
            }
        }
    }

    /// A synthetic class of `size` zeroed body bytes whose references are at `refs`: the storage
    /// of a frame's struct locals and temporaries.
    pub fn frame_type(&mut self, size: u32, refs: &[u32]) -> TypeId {
        let size = align_up(size.max(8), 8);
        if let Some(&t) = self.obj.frames.get(&(size, refs.to_vec())) {
            return t;
        }
        let id = TypeId(self.types.len() as u32);
        let td = TypeDesc::blank(id, TypeKind::Class, format!("<frame {size}>").into(), 0);
        td.obj.layout.set(2);
        td.obj.size.set(size);
        td.obj.align.set(8);
        td.obj.has_refs.set(!refs.is_empty());
        self.types.push(td);
        self.obj.frames.insert((size, refs.to_vec()), id);
        let mt = &mut *self.types[id.0 as usize].mt;
        mt.base_size = 16 + size;
        mt.shape = Shape::Object;
        mt.data_off = 8;
        if !refs.is_empty() {
            mt.flags |= flags::CONTAINS_GC_POINTERS;
        }
        mt.set_refs(refs.to_vec());
        id
    }

    /// How a value of type `t` is stored in a field or element.
    pub fn store_of_type(&mut self, t: TypeId) -> Result<Store> {
        Ok(self.elem_storage(t)?.0)
    }

    /// Scalar replacement and native value-parameter passing share the
    /// same proof. Preserve every byte of the original value and refuse
    /// gaps, overlaps, handles, native pointers and target-dependent fields.
    pub(crate) fn numeric_fields(&mut self, t: TypeId) -> Result<Vec<Store>> {
        let mut out = Vec::new();
        self.numeric_fields_into(t, 0, &mut out)?;
        Ok(out)
    }

    /// Only private frame temporaries may use a class payload directly.
    /// A class parameter, nested reference or return value always needs a
    /// handle, even if its payload happens to consist solely of numbers.
    pub(crate) fn numeric_frame_fields(&mut self, t: TypeId) -> Result<Vec<Store>> {
        if self.ty(t).kind != TypeKind::Class {
            return self.numeric_fields(t);
        }
        let mut out = Vec::new();
        self.numeric_payload(t, 0, &mut out)?;
        Ok(out)
    }

    fn numeric_fields_into(&mut self, t: TypeId, depth: u8, out: &mut Vec<Store>) -> Result<()> {
        if depth > 16 {
            return Err("nested value layout is too deep".into());
        }
        if let Some(prim) = self.prim_of_type(t) {
            let store = Store::of_prim(prim);
            if !matches!(store, Store::I4 | Store::I8 | Store::R4 | Store::R8) {
                return Err("expected a full-width scalar field".into());
            }
            out.push(store);
            return Ok(());
        }
        if self.ty(t).kind != TypeKind::Struct {
            return Err(format!("{} needs managed storage", self.ty(t).name));
        }
        self.numeric_payload(t, depth, out)
    }

    fn numeric_payload(&mut self, t: TypeId, depth: u8, out: &mut Vec<Store>) -> Result<()> {
        self.ensure_layout(t)?;
        let td = self.ty(t);
        if !td.mt.ref_offsets().is_empty() {
            return Err(format!("{} contains managed references", td.name));
        }
        let size = td.obj.size.get();
        let mut fields = td.fields.iter().filter_map(|&f| {
            let field = self.field(f);
            (!field.is_static()).then_some((field.offset, f))
        }).collect::<Vec<_>>();
        fields.sort_unstable_by_key(|&(offset, _)| offset);
        let mut end = 0;
        for (offset, id) in fields {
            if offset != end {
                return Err(format!("{} contains padding or overlapping fields", self.ty(t).name));
            }
            let start = out.len();
            let field = self.field(id);
            match field.store {
                Store::Struct => {
                    let (asm, sig) = (field.asm, field.ty.clone());
                    let nested = self.type_of_sig(asm, &sig)?;
                    self.numeric_fields_into(nested, depth + 1, out)?;
                }
                ty @ (Store::I4 | Store::I8 | Store::R4 | Store::R8) => out.push(ty),
                _ => return Err(format!("{} requires a non-numeric or narrow field", self.ty(t).name)),
            }
            if out.len() > 64 {
                return Err("numeric value exceeds 64 fields".into());
            }
            end += out[start..].iter().map(|s| s.size() as u32).sum::<u32>();
        }
        if end == 0 || end != size {
            return Err(format!("{} is not a densely packed numeric value", self.ty(t).name));
        }
        Ok(())
    }

    /// The bytes owned by a static field with a metadata RVA. The PE
    /// section can hold several initializers, so a valid section slice
    /// alone does not establish how many bytes the field supplies.
    pub(crate) fn rva_data(&mut self, field: FieldId) -> Result<Option<&'static [u8]>> {
        let f = self.field(field);
        if !f.is_static() || f.flags & 0x0100 == 0 {
            return Ok(None);
        }
        let (asm, rid, ty) = (f.asm, f.rid, f.ty.clone());
        let layout = self.field_layout(asm, &ty)?;
        if !layout.refs.is_empty() {
            return Err("RVA field contains managed references".into());
        }
        let bytes = self.universe.get(asm).field_data(rid, layout.size as usize)
            .ok_or("RVA outside the field's image")?;
        Ok(Some(bytes))
    }

    /// RVA-backed data is shared with the PE image. Unlike InitializeArray
    /// a span has no writable copy in which to fix up alignment or byte order.
    pub(crate) fn span_data(&mut self, field: FieldId, element: TypeId) -> Option<(&'static [u8], i32)> {
        let data = self.rva_data(field).ok()??;
        let width = Store::of_prim(self.prim_of_type(element)?).size();
        if (data.as_ptr() as usize) & (width - 1) != 0 {
            return None;
        }
        Some((data, i32::try_from(data.len() / width).ok()?))
    }

    /// The layout facts of a field of signature type `sig` declared in `asm`.
    pub fn field_layout(&mut self, asm: AsmId, sig: &SigType) -> Result<FieldLay> {
        if let Some(p) = self.prim_of(sig) {
            return Ok(FieldLay::scalar(Store::of_prim(p)));
        }
        Ok(match sig {
            SigType::String | SigType::Object | SigType::Class(_) | SigType::Array(..) | SigType::SzArray(_) => FieldLay::reference(),
            SigType::GenericInst { value_type: false, .. } => FieldLay::reference(),
            SigType::Type(t) => return self.type_layout(*t),
            SigType::GenericInst { .. } => {
                let t = self.type_of_sig(asm, sig)?;
                return self.type_layout(t);
            }
            SigType::Ptr(_) | SigType::FnPtr(_) | SigType::ByRef(_) => FieldLay { store: Store::Ptr, size: 8, align: 8, refs: Vec::new() },
            SigType::ValueType(tok) => {
                let t = self.type_of_token(asm, *tok)?;
                if let Some(p) = self.prim_of_type(t) {
                    return Ok(FieldLay::scalar(Store::of_prim(p)));
                }
                self.ensure_layout(t)?;
                let o = &self.ty(t).obj;
                FieldLay { store: Store::Struct, size: o.size.get(), align: o.align.get().max(1), refs: self.ty(t).mt.ref_offsets().to_vec() }
            }
            SigType::Var(_) | SigType::MVar(_) => return Err("an unbound generic parameter has no layout".into()),
            SigType::Void | SigType::TypedRef => return Err(format!("{sig:?} is not a field type")),
            _ => return Err(format!("unsupported field type {sig:?}")),
        })
    }

    /// The layout facts of a field of runtime type `t`.
    fn type_layout(&mut self, t: TypeId) -> Result<FieldLay> {
        if !self.is_value_type(t) {
            return Ok(match self.ty(t).kind {
                kind if kind.is_address() => FieldLay { store: Store::Ptr, size: 8, align: 8, refs: Vec::new() },
                _ => FieldLay::reference(),
            });
        }
        if let Some(p) = self.prim_of_type(t) {
            return Ok(FieldLay::scalar(Store::of_prim(p)));
        }
        self.ensure_layout(t)?;
        let o = &self.ty(t).obj;
        Ok(FieldLay { store: Store::Struct, size: o.size.get(), align: o.align.get().max(1), refs: self.ty(t).mt.ref_offsets().to_vec() })
    }

    // ---- layout of one type -------------------------------------------------------------------

    pub fn ensure_layout(&mut self, t: TypeId) -> Result<()> {
        match self.ty(t).obj.layout.get() {
            2 => return Ok(()),
            1 => return Err(format!("recursive layout of {}", self.ty(t).name)),
            _ => {}
        }
        self.ty(t).obj.layout.set(1);
        let r = self.layout_type(t);
        self.ty(t).obj.layout.set(if r.is_ok() { 2 } else { 0 });
        r
    }

    fn layout_type(&mut self, t: TypeId) -> Result<()> {
        fn placed_one<T>(items: &[T]) -> bool {
            items.len() == 1
        }
        let kind = self.ty(t).kind;
        let Some(def) = self.ty(t).def else { return Ok(()) };
        if kind.is_address() || matches!(kind, TypeKind::GenericParam { .. }) {
            return Ok(());
        }
        let asm = self.universe.get(def.asm).clone();
        let is_value = matches!(kind, TypeKind::Struct | TypeKind::Enum);
        let base = self.base_of(t);
        let mut start = 0u32;
        let mut refs: Vec<u32> = Vec::new();
        let mut base_refs = false;
        if let Some(b) = base {
            self.ensure_layout(b)?;
            if !is_value {
                start = self.ty(b).obj.size.get();
                refs = self.ty(b).mt.ref_offsets().to_vec();
                base_refs = self.ty(b).obj.has_refs.get();
            }
        }

        let fids: Vec<FieldId> = self.ty(t).fields.iter().copied().filter(|&f| !self.field(f).is_static() && !self.field(f).is_literal()).collect();
        let mut items: Vec<(FieldId, FieldLay)> = Vec::with_capacity(fids.len());
        for f in fids {
            let (fasm, sig) = (self.field(f).asm, self.field(f).ty.clone());
            items.push((f, self.field_layout(fasm, &sig)?));
        }

        let layout_kind = asm.layout_kind(def.rid);
        let own_refs = items.iter().any(|(_, l)| !l.refs.is_empty());
        let mut order: Vec<usize> = (0..items.len()).collect();
        let sequential = layout_kind == 1 && !own_refs && !base_refs;
        if layout_kind != 2 && !sequential {
            order.sort_by_key(|&i| {
                let l = &items[i].1;
                (l.store != Store::Ref, std::cmp::Reverse(l.align))
            });
        }

        // `StructLayout.Pack` caps the alignment of the fields of a sequential or explicit struct.
        let pack = match asm.class_layout(def.rid) {
            Some((p, _)) if is_value && p > 0 && (layout_kind == 2 || sequential) => p as u32,
            _ => u32::MAX,
        };
        let mut cursor = start;
        let mut max_align = 1u32;
        let mut placed: Vec<(FieldId, u32, Store)> = Vec::with_capacity(items.len());
        for &i in &order {
            let (fid, l) = &items[i];
            let align = l.align.min(pack);
            let off = if layout_kind == 2 {
                start + asm.field_offset(self.field(*fid).rid).unwrap_or(cursor - start)
            } else {
                align_up(cursor, align)
            };
            cursor = cursor.max(off + l.size);
            max_align = max_align.max(align);
            for r in &l.refs {
                refs.push(off + r);
            }
            placed.push((*fid, off, l.store));
        }
        if layout_kind == 2 && own_refs {
            // Explicit fields may share bytes, but a counted reference must
            // occupy an aligned slot in every overlapping view. This includes
            // references held inside a nested value type. Count each slot once.
            refs.sort_unstable();
            refs.dedup();
            for &r in refs.iter().filter(|&&r| r >= start) {
                if !r.is_multiple_of(8) || placed.iter().zip(&order).any(|(&(_, off, _), &i)| {
                    let l = &items[i].1;
                    r < off + l.size && off < r + 8
                        && (off > r || !l.refs.contains(&(r - off)))
                }) {
                    return Err(format!("System.TypeLoadException: invalid object field at offset {} in {}", r - start, self.ty(t).name));
                }
            }
        }
        for (f, off, store) in placed {
            let fd = &mut self.fields[f.0 as usize];
            fd.offset = off;
            fd.store = store;
        }

        if let Some(n) = asm.inline_array_len(def.rid).filter(|_| is_value && placed_one(&items)) {
            let elem = cursor;
            let first = refs.clone();
            for k in 1..n {
                refs.extend(first.iter().map(|r| r + k * elem));
            }
            cursor = elem * n;
        }

        let has_refs = !refs.is_empty();
        let size = if is_value {
            let natural = align_up(cursor, max_align);
            let declared = asm.class_layout(def.rid).map_or(0, |(_, s)| s);
            natural.max(declared).max(1)
        } else {
            align_up(cursor, 8)
        };
        if std::env::var_os("LUMEN_CIL_DEBUG_LAYOUT").is_some() {
            eprintln!("[layout {} size {size} refs {refs:?} kind {layout_kind}]", self.ty(t).name);
        }
        let is_string = &*self.ty(t).name == "System.String" && asm.name == CORELIB;
        let is_prim = self.is_primitive(t);
        let parent: *const super::MethodTable = base.map_or(std::ptr::null(), |b| &*self.ty(b).mt);

        let ob = &self.ty(t).obj;
        ob.size.set(size);
        ob.align.set(if is_value { max_align } else { 8 });
        ob.has_refs.set(has_refs);
        if kind == TypeKind::Class && base.is_some() {
            const NEW_SLOT: u16 = 0x0100;
            let own = self.ty(t).methods.iter().copied().find(|&m| {
                let method = self.method(m);
                method.name == "Finalize" && method.is_virtual() && !method.is_static()
                    && method.flags & NEW_SLOT == 0 && method.sig().params.is_empty() && method.sig().ret == SigType::Void
            });
            ob.finalizer.set(own.or_else(|| base.and_then(|b| self.ty(b).obj.finalizer.get())));
        }
        let finalizable = ob.finalizer.get().is_some();

        let mt = &mut *self.types[t.0 as usize].mt;
        if finalizable {
            mt.flags |= flags::HAS_FINALIZER;
        }
        mt.base_size = (16 + align_up(size, 8)).max(MIN_OBJECT_SIZE);
        mt.shape = if is_value { Shape::Boxed } else { Shape::Object };
        mt.data_off = 8;
        mt.parent = parent;
        if has_refs {
            mt.flags |= flags::CONTAINS_GC_POINTERS;
        }
        if is_prim {
            mt.flags = (mt.flags & !flags::CATEGORY_MASK) | flags::CATEGORY_TRUE_PRIMITIVE;
        }
        if is_string {
            mt.flags = (mt.flags & !flags::CATEGORY_MASK) | flags::HAS_COMPONENT_SIZE | 2;
            mt.base_size = 22;
            mt.shape = Shape::String;
            mt.data_off = 12;
        }
        mt.set_refs(refs);
        Ok(())
    }
}
