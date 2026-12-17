//! The native layout of structs and formatted classes, and the conversion of their fields between
//! the managed and the native representation (CoreCLR's layout-class marshaller).
//!
//! Fields follow declaration order (`LayoutKind.Sequential`) or `FieldOffset` (`Explicit`), aligned
//! to their natural alignment capped by `StructLayout.Pack` (8 when unset); the size is rounded to
//! the largest field alignment and grows to `StructLayout.Size`. A layout whose every field has the
//! same bytes at the same offset as the managed value, and the same size, is blittable: it is
//! passed by address or copied as bytes.

use std::rc::Rc;

use cildec::{TableId, Token};
#[cfg(feature = "interop")]
use lumen_codegen::ffi::{Aggregate, FieldClass};

use super::marshal_as::{ut, MarshalAs};
use super::strings::{self, Enc};
use crate::corelib::mem;
use crate::generics::GenericArgs;
use crate::objects::{load, obj_of, store};
use crate::runtime::Runtime;
use crate::types::{FieldId, Prim, Store, TypeId, TypeKind};
use crate::value::Value;

type R<T> = Result<T, Value>;

/// How text is encoded where a declaration does not say (`CharSet`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum CharSet {
    /// `CharSet.Ansi` (the default): UTF-8, the ANSI code page of .NET on Unix.
    Ansi,
    /// `CharSet.Unicode`: UTF-16.
    Unicode,
}

impl CharSet {
    /// `CharSet.Auto`: UTF-16 on Windows, UTF-8 elsewhere.
    pub(crate) fn auto() -> CharSet {
        if cfg!(windows) {
            CharSet::Unicode
        } else {
            CharSet::Ansi
        }
    }

    #[cfg(feature = "interop")]
    /// The `CharSet` bits of `PInvokeAttributes`.
    pub(crate) fn of_pinvoke(flags: u16) -> CharSet {
        match flags & 0x6 {
            0x4 => CharSet::Unicode,
            0x6 => CharSet::auto(),
            _ => CharSet::Ansi,
        }
    }

    /// The `StringFormatMask` bits of `TypeAttributes`.
    pub(crate) fn of_type(flags: u32) -> CharSet {
        match flags & 0x30000 {
            0x10000 => CharSet::Unicode,
            0x20000 => CharSet::auto(),
            _ => CharSet::Ansi,
        }
    }

    pub(crate) fn enc(self) -> Enc {
        match self {
            CharSet::Ansi => Enc::Utf8,
            CharSet::Unicode => Enc::Utf16,
        }
    }
}

/// The string encoding a `MarshalAs` asks for, else the one of `charset`.
pub(crate) fn string_enc(ma: Option<&MarshalAs>, charset: CharSet) -> Result<Enc, String> {
    Ok(match ma.map(|m| m.native) {
        Some(ut::LPWSTR) => Enc::Utf16,
        Some(ut::LPSTR | ut::LPUTF8STR) => Enc::Utf8,
        Some(ut::LPTSTR) => CharSet::auto().enc(),
        None => charset.enc(),
        // E.g. a BSTR has a length prefix and a different deallocator.
        // Never reinterpret another representation as task-owned text.
        Some(kind) => return Err(format!("unsupported native string representation {kind}")),
    })
}

/// The native width of a `bool`: 4 (`BOOL`) unless `MarshalAs` says `U1`/`I1` (1) or
/// `VariantBool` (2).
pub(crate) fn bool_width(ma: Option<&MarshalAs>) -> u8 {
    match ma.map(|m| m.native) {
        Some(ut::U1 | ut::I1) => 1,
        Some(ut::VARIANTBOOL) => 2,
        _ => 4,
    }
}

/// Whether a `char` is one byte (ANSI) natively.
pub(crate) fn char_is_ansi(ma: Option<&MarshalAs>, charset: CharSet) -> bool {
    match ma.map(|m| m.native) {
        Some(ut::U1 | ut::I1) => true,
        Some(ut::U2 | ut::I2) => false,
        _ => charset == CharSet::Ansi,
    }
}

/// A field conversion.
#[derive(Clone)]
pub(crate) enum Conv {
    /// The same bytes on both sides.
    Copy(u32),
    /// A managed `bool` (one byte) as a native boolean of this width (2: `VARIANT_BOOL`).
    Bool(u8),
    /// A managed `char` as one ANSI byte.
    AnsiChar,
    /// A struct that needs field conversions.
    Struct(Rc<NativeLayout>),
    /// A managed array reference as `count` elements inline (`ByValArray`).
    ByValArray { elem: TypeId, elem_size: u32, count: u32 },
    /// A managed string reference as `chars` characters inline, NUL-terminated (`ByValTStr`).
    ByValTStr { chars: u32, enc: Enc },
    /// A managed string reference as a pointer to a NUL-terminated copy.
    Str(Enc),
    /// A managed delegate reference as a function pointer.
    Delegate(TypeId),
}

pub(crate) struct NField {
    pub managed: u32,
    pub native: u32,
    pub conv: Conv,
}

pub(crate) struct NativeLayout {
    #[cfg(feature = "interop")]
    pub ty: TypeId,
    #[cfg(feature = "interop")]
    pub name: Rc<str>,
    pub size: u32,
    pub align: u32,
    #[cfg(feature = "interop")]
    /// Bytes of the managed value (a class: its fields).
    pub managed_size: u32,
    pub blittable: bool,
    pub fields: Vec<NField>,
    #[cfg(feature = "interop")]
    /// The scalar leaves the C ABI classifies.
    pub agg: Aggregate,
}

struct FieldInfo {
    size: u32,
    align: u32,
    conv: Conv,
    /// The native bytes equal the managed ones.
    same: bool,
    #[cfg(feature = "interop")]
    leaves: Vec<(u32, u32, FieldClass)>,
}

fn align_up(x: u32, a: u32) -> u32 {
    x.div_ceil(a.max(1)) * a.max(1)
}

fn prim_size(p: Prim) -> u32 {
    Store::of_prim(p).size() as u32
}

#[cfg(feature = "interop")]
fn prim_class(p: Prim) -> FieldClass {
    match p {
        Prim::R4 => FieldClass::F32,
        Prim::R8 => FieldClass::F64,
        _ => FieldClass::Int,
    }
}

/// The native layout of struct or formatted class `t` (cached).
pub(crate) fn layout_of(rt: &mut Runtime, t: TypeId) -> Result<Rc<NativeLayout>, String> {
    if let Some(l) = rt.pinv.layouts.get(&t) {
        return Ok(l.clone());
    }
    if rt.pinv.laying_out.contains(&t) {
        return Err(format!("{} contains itself", rt.ts.ty(t).name));
    }
    rt.pinv.laying_out.push(t);
    let r = build(rt, t);
    rt.pinv.laying_out.retain(|&x| x != t);
    let l = Rc::new(r?);
    rt.pinv.layouts.insert(t, l.clone());
    Ok(l)
}

/// Whether class `t` has a sequential or explicit layout (a formatted class).
pub(crate) fn is_formatted_class(rt: &mut Runtime, t: TypeId) -> bool {
    let Some(def) = rt.ts.ty(t).def else { return false };
    if rt.ts.ty(t).kind != TypeKind::Class || rt.ts.universe.get(def.asm).layout_kind(def.rid) == 0 {
        return false;
    }
    let base = rt.ts.base_of(t);
    base.is_some_and(|b| &*rt.ts.ty(b).name == "System.Object")
}

fn build(rt: &mut Runtime, t: TypeId) -> Result<NativeLayout, String> {
    rt.ts.ensure_layout(t)?;
    let name: Rc<str> = rt.ts.ty(t).name.clone();
    let def = rt.ts.ty(t).def.ok_or_else(|| format!("{name} has no definition"))?;
    let asm = rt.ts.universe.get(def.asm).clone();
    let is_value = rt.ts.is_value_type(t);
    let kind = asm.layout_kind(def.rid);
    if kind == 0 {
        return Err(format!("the type '{name}' has automatic layout and cannot be marshaled"));
    }
    if !is_value && !is_formatted_class(rt, t) {
        return Err(format!("the type '{name}' cannot be marshaled as an unmanaged structure"));
    }
    let charset = CharSet::of_type(asm.type_flags(def.rid));
    let (pack, declared) = asm.class_layout(def.rid).map_or((0, 0), |(p, s)| (p as u32, s));
    let pack = if pack == 0 { 8 } else { pack };
    let generic = GenericArgs { class: rt.ts.ty(t).generic_args.clone(), method: Vec::new() };
    let fids: Vec<FieldId> = rt.ts.ty(t).fields.iter().copied().filter(|&f| !rt.ts.field(f).is_static() && !rt.ts.field(f).is_literal()).collect();

    let mut fields = Vec::with_capacity(fids.len());
    #[cfg(feature = "interop")]
    let mut leaves = Vec::new();
    let (mut cursor, mut max_align, mut blittable) = (0u32, 1u32, true);
    for f in fids {
        let (fasm, fsig, frid, moff) = {
            let fd = rt.ts.field(f);
            (fd.asm, fd.ty.clone(), fd.rid, fd.offset)
        };
        let ft = rt.ts.type_of_sig_in(fasm, &fsig, &generic)?;
        let ma = rt.ts.universe.get(fasm).marshal_descriptor(Token::new(TableId::Field, frid)).and_then(MarshalAs::parse);
        let fname = rt.ts.field(f).name.clone();
        let fi = field_info(rt, ft, ma.as_ref(), charset).map_err(|e| format!("field '{fname}' of '{name}': {e}"))?;
        let align = fi.align.min(pack).max(1);
        let off = if kind == 2 { asm.field_offset(frid).unwrap_or(cursor) } else { align_up(cursor, align) };
        cursor = cursor.max(off + fi.size);
        max_align = max_align.max(align);
        blittable &= fi.same && off == moff;
        #[cfg(feature = "interop")]
        leaves.extend(fi.leaves.iter().map(|&(o, s, c)| (o + off, s, c)));
        fields.push(NField { managed: moff, native: off, conv: fi.conv });
    }
    if let Some(n) = asm.inline_array_len(def.rid).filter(|_| fields.len() == 1 && is_value) {
        let (elem, first) = (cursor, fields.remove(0));
        #[cfg(feature = "interop")]
        let one = std::mem::take(&mut leaves);
        for k in 0..n {
            fields.push(NField { managed: first.managed + k * elem, native: first.native + k * elem, conv: first.conv.clone() });
            #[cfg(feature = "interop")]
            leaves.extend(one.iter().map(|&(o, s, c)| (o + k * elem, s, c)));
        }
        cursor = elem * n;
    }
    let size = align_up(cursor, max_align).max(declared).max(1);
    let managed_size = rt.ts.ty(t).obj.size.get();
    blittable &= size == managed_size;
    Ok(NativeLayout {
        #[cfg(feature = "interop")]
        ty: t,
        #[cfg(feature = "interop")]
        name,
        size,
        align: max_align,
        #[cfg(feature = "interop")]
        managed_size,
        blittable,
        fields,
        #[cfg(feature = "interop")]
        agg: Aggregate { size, fields: leaves },
    })
}

fn field_info(rt: &mut Runtime, ft: TypeId, ma: Option<&MarshalAs>, charset: CharSet) -> Result<FieldInfo, String> {
    let word = |conv| FieldInfo {
        size: 8,
        align: 8,
        conv,
        same: false,
        #[cfg(feature = "interop")]
        leaves: vec![(0, 8, FieldClass::Int)],
    };
    if let Some(p) = rt.ts.prim_of_type(ft) {
        let (size, conv) = match p {
            Prim::Bool => {
                let w = bool_width(ma);
                (w as u32, if w == 1 { Conv::Copy(1) } else { Conv::Bool(w) })
            }
            Prim::Char if char_is_ansi(ma, charset) => (1, Conv::AnsiChar),
            _ => (prim_size(p), Conv::Copy(prim_size(p))),
        };
        let same = matches!(conv, Conv::Copy(n) if n == prim_size(p));
        return Ok(FieldInfo {
            size,
            align: size,
            conv,
            same,
            #[cfg(feature = "interop")]
            leaves: vec![(0, size, prim_class(p))],
        });
    }
    let td = rt.ts.ty(ft);
    let (kind, tname, element) = (td.kind, td.name.clone(), td.element);
    match kind {
        kind if kind.is_pointer() => Ok(FieldInfo { same: true, ..word(Conv::Copy(8)) }),
        TypeKind::Struct => {
            let l = layout_of(rt, ft)?;
            let conv = if l.blittable { Conv::Copy(l.size) } else { Conv::Struct(l.clone()) };
            Ok(FieldInfo {
                size: l.size,
                align: l.align,
                conv,
                same: l.blittable,
                #[cfg(feature = "interop")]
                leaves: l.agg.fields.clone(),
            })
        }
        TypeKind::Class if &*tname == "System.String" => match ma {
            Some(m) if m.native == ut::BYVALTSTR => {
                let chars = m.size_const.ok_or("ByValTStr needs SizeConst")?;
                let enc = charset.enc();
                let unit = enc.unit();
                let size = chars * unit;
                Ok(FieldInfo {
                    size,
                    align: unit,
                    conv: Conv::ByValTStr { chars, enc },
                    same: false,
                    #[cfg(feature = "interop")]
                    leaves: (0..size.div_ceil(8)).map(|k| (k * 8, (size - k * 8).min(8), FieldClass::Int)).collect(),
                })
            }
            _ => Ok(word(Conv::Str(string_enc(ma, charset)?))),
        },
        TypeKind::SzArray => {
            let m = ma.filter(|m| m.native == ut::BYVALARRAY).ok_or("arrays in structs need MarshalAs(UnmanagedType.ByValArray)")?;
            let count = m.size_const.ok_or("ByValArray needs SizeConst")?;
            let elem = element.ok_or("array without an element type")?;
            let primitive = rt.ts.prim_of_type(elem);
            let (elem_size, align) = match primitive {
                Some(Prim::Bool | Prim::Char) => return Err("ByValArray of bool or char is not supported".into()),
                Some(p) => (prim_size(p), prim_size(p)),
                None if rt.ts.ty(elem).kind == TypeKind::Struct => {
                    let l = layout_of(rt, elem)?;
                    if !l.blittable {
                        return Err("ByValArray of a non-blittable struct is not supported".into());
                    }
                    (l.size, l.align)
                }
                None => return Err("ByValArray of references is not supported".into()),
            };
            let size = elem_size * count;
            Ok(FieldInfo {
                size,
                align,
                conv: Conv::ByValArray { elem, elem_size, count },
                same: false,
                #[cfg(feature = "interop")]
                leaves: {
                    let class = primitive.map_or(FieldClass::Int, prim_class);
                    (0..count).map(|k| (k * elem_size, elem_size, class)).collect()
                },
            })
        }
        TypeKind::Delegate => Ok(word(Conv::Delegate(ft))),
        _ => Err(format!("fields of type '{tname}' cannot be marshaled")),
    }
}

impl NativeLayout {
    /// Check before releasing old fields, allocating strings or changing the
    /// destination. A null delegate is just a zero word in either direction.
    ///
    /// # Safety
    /// `src` must point to a readable instance of this layout on the indicated side.
    #[cfg(not(feature = "interop"))]
    pub(crate) unsafe fn has_callback(&self, src: usize, managed: bool) -> bool {
        if self.blittable {
            return false;
        }
        self.fields.iter().any(|f| {
            let at = src + (if managed { f.managed } else { f.native }) as usize;
            // SAFETY: field offsets refer to the supplied instance. A nested
            // structure occupies its own inline range in that instance.
            unsafe {
                match &f.conv {
                    Conv::Struct(inner) => inner.has_callback(at, managed),
                    Conv::Delegate(_) if managed => !load(at as *const u8, Store::Ref).is_null(),
                    Conv::Delegate(_) => mem::read::<u64>(at) != 0,
                    _ => false,
                }
            }
        })
    }

    #[cfg(feature = "interop")]
    /// A native caller owns output strings through the task allocator.
    /// Delegate thunks still require a separately rooted managed owner.
    pub(super) fn callback_output(&self) -> bool {
        self.fields.iter().all(|field| match &field.conv {
            Conv::Struct(inner) => inner.callback_output(),
            Conv::Delegate(_) => false,
            _ => true,
        })
    }

    /// Transfer the strings of a complete native value to the caller.
    /// On failure the guard releases partial allocations. Clear the output
    /// so a later DestroyStructure cannot free the same pointers again.
    pub(crate) fn transfer_native(&self, rt: &mut Runtime, m: usize, n: usize) -> R<()> {
        let mut allocs = mem::TaskBlocks::default();
        if let Err(e) = self.to_native(rt, m, n, &mut allocs) {
            // SAFETY: the native layout is writable on both paths.
            unsafe { mem::fill(n, 0, self.size as usize) };
            return Err(e);
        }
        allocs.transfer();
        Ok(())
    }

    /// Write the native form at `n`. Keep all nested strings in the same
    /// owner, even when a nested layout requires its own field conversions.
    pub(crate) fn to_native(&self, rt: &mut Runtime, m: usize, n: usize, allocs: &mut mem::TaskBlocks) -> R<()> {
        // SAFETY: the caller passes a managed value of this type at `m` and `size` bytes at `n`.
        unsafe {
            if self.blittable {
                mem::copy(n, m, self.size as usize);
                return Ok(());
            }
            mem::fill(n, 0, self.size as usize);
            for f in &self.fields {
                let (src, dst) = (m + f.managed as usize, n + f.native as usize);
                match &f.conv {
                    Conv::Copy(len) => mem::copy(dst, src, *len as usize),
                    Conv::Bool(w) => write_bool(dst, *w, mem::read::<u8>(src) != 0),
                    Conv::AnsiChar => mem::write::<u8>(dst, strings::ansi_byte(mem::read::<u16>(src))),
                    Conv::Struct(l) => l.to_native(rt, src, dst, allocs)?,
                    Conv::ByValArray { elem_size, count, .. } => {
                        let v = load(src as *const u8, Store::Ref);
                        if let Some(o) = obj_of(&v) {
                            let len = o.len().min(*count as usize) * *elem_size as usize;
                            mem::copy(dst, o.body() as usize, len);
                        }
                    }
                    Conv::ByValTStr { chars, enc } => {
                        let v = load(src as *const u8, Store::Ref);
                        if let Some(units) = strings::chars(&v) {
                            strings::write_inline(dst, &units, *chars as usize, *enc);
                        }
                    }
                    Conv::Str(enc) => {
                        let v = load(src as *const u8, Store::Ref);
                        if let Some(units) = strings::chars(&v) {
                            let p = strings::alloc_c_string(rt, allocs, &units, *enc)?;
                            mem::write::<usize>(dst, p);
                        }
                    }
                    Conv::Delegate(_) => {
                        let v = load(src as *const u8, Store::Ref);
                        let p = if v.is_null() { 0 } else { super::delegate_pointer(rt, &v)? };
                        mem::write::<u64>(dst, p);
                    }
                }
            }
        }
        Ok(())
    }

    /// Write the managed form of the native value at `n` to the managed value at `m`, replacing
    /// (and releasing) the references it held.
    pub(crate) fn to_managed(&self, rt: &mut Runtime, n: usize, m: usize) -> R<()> {
        // SAFETY: as for `to_native`, the other way.
        unsafe {
            if self.blittable {
                mem::copy(m, n, self.size as usize);
                return Ok(());
            }
            for f in &self.fields {
                let (src, dst) = (n + f.native as usize, m + f.managed as usize);
                match &f.conv {
                    Conv::Copy(len) => mem::copy(dst, src, *len as usize),
                    Conv::Bool(w) => mem::write::<u8>(dst, read_bool(src, *w) as u8),
                    Conv::AnsiChar => mem::write::<u16>(dst, mem::read::<u8>(src) as u16),
                    Conv::Struct(l) => l.to_managed(rt, src, dst)?,
                    Conv::ByValArray { elem, elem_size, count } => {
                        let arr = rt.new_array_of(*elem, *count as i64)?;
                        if let Some(o) = obj_of(&arr) {
                            mem::copy(o.body() as usize, src, (*elem_size * *count) as usize);
                        }
                        store(dst as *mut u8, Store::Ref, &arr);
                    }
                    Conv::ByValTStr { chars, enc } => {
                        let units = strings::read_inline(src, *chars as usize, *enc);
                        let s = rt.new_string_u16(&units)?;
                        store(dst as *mut u8, Store::Ref, &s);
                    }
                    Conv::Str(enc) => {
                        let s = strings::from_c_string(rt, mem::read::<usize>(src), *enc)?;
                        store(dst as *mut u8, Store::Ref, &s);
                    }
                    Conv::Delegate(ty) => {
                        let p = mem::read::<u64>(src);
                        let d = if p == 0 { Value::Null } else { super::delegate_for_pointer(rt, p, *ty)? };
                        store(dst as *mut u8, Store::Ref, &d);
                    }
                }
            }
        }
        Ok(())
    }

    /// Free the strings `to_native` allocated for the native value at `n` (`DestroyStructure`).
    pub(crate) fn destroy(&self, n: usize) {
        for f in &self.fields {
            let at = n + f.native as usize;
            match &f.conv {
                // SAFETY: the field holds a pointer `to_native` allocated, or 0.
                Conv::Str(_) => unsafe {
                    mem::task::free(mem::read::<usize>(at));
                    mem::write::<usize>(at, 0);
                },
                Conv::Struct(l) => l.destroy(at),
                _ => {}
            }
        }
    }
}

/// Write a native boolean of width `w` (`VARIANT_BOOL` true is -1).
///
/// # Safety
/// `at` has `w` writable bytes.
pub(crate) unsafe fn write_bool(at: usize, w: u8, b: bool) {
    match w {
        1 => mem::write::<u8>(at, b as u8),
        2 => mem::write::<u16>(at, if b { 0xffff } else { 0 }),
        _ => mem::write::<u32>(at, b as u32),
    }
}

/// Read a native boolean of width `w`.
///
/// # Safety
/// `at` has `w` readable bytes.
pub(crate) unsafe fn read_bool(at: usize, w: u8) -> bool {
    match w {
        1 => mem::read::<u8>(at) != 0,
        2 => mem::read::<u16>(at) != 0,
        _ => mem::read::<u32>(at) != 0,
    }
}
