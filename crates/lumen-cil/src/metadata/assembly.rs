//! One loaded assembly: the PE image and its metadata, with the lookups the type system and the
//! translator need (names, member ranges, signatures, bodies, user strings).
//!
//! The image bytes are leaked: an assembly lives as long as the runtime that loaded it, `cildec`
//! borrows the bytes, and a leaked buffer keeps every borrow `'static` (no self-referential
//! struct). A host that loads and unloads assemblies repeatedly (hot reload, P2) replaces this
//! with an arena owned by the universe.

use std::cell::OnceCell;
use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;

use cildec::tables::{
    ExportedTypeRow, FieldRow, MemberRefRow, MethodDefRow, MethodSpecRow, NestedClassRow, TypeDefRow, TypeRefRow,
};
use cildec::{signature as sg, MethodBody, Metadata, PeImage, TableId, Token};

use super::sig::{MethodSignature, SigType};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AsmId(pub u32);

pub type Result<T> = std::result::Result<T, String>;

fn err<E: std::fmt::Debug>(what: &str) -> impl FnOnce(E) -> String + '_ {
    move |e| format!("{what}: {e:?}")
}

pub fn parse_method_sig(bytes: &[u8]) -> Result<MethodSignature> {
    let m = sg::MethodSig::parse(bytes).map_err(err("method signature"))?;
    Ok(MethodSignature::from_cildec(&m))
}

/// A generic parameter declaration (`GenericParam` row with its constraints).
#[derive(Clone, Debug)]
pub struct GenericParamInfo {
    pub number: u32,
    pub flags: u16,
    pub name: &'static str,
    pub constraints: Vec<Token>,
}

impl GenericParamInfo {
    pub const VARIANCE_MASK: u16 = 0x0003;
    pub const COVARIANT: u16 = 0x0001;
    pub const CONTRAVARIANT: u16 = 0x0002;
    pub const REFERENCE_TYPE: u16 = 0x0004;
    pub const VALUE_TYPE: u16 = 0x0008;
    pub const DEFAULT_CTOR: u16 = 0x0010;
}

pub struct Assembly {
    pub id: AsmId,
    pub name: String,
    pub path: Option<PathBuf>,
    image: PeImage<'static>,
    md: Metadata<'static>,
    by_name: OnceCell<HashMap<(&'static str, &'static str), u32>>,
    nested: OnceCell<(HashMap<u32, u32>, HashMap<(u32, &'static str), u32>)>,
    forwarders: OnceCell<HashMap<(&'static str, &'static str), Token>>,
    pub(super) objects: OnceCell<super::objects::ObjIndex>,
}

/// A `TypeRef` row, decoded.
#[derive(Clone, Copy, Debug)]
pub struct TypeRefInfo {
    pub scope: Token,
    pub namespace: &'static str,
    pub name: &'static str,
}

/// A `MemberRef` row, decoded.
#[derive(Clone, Copy, Debug)]
pub struct MemberRefInfo {
    pub parent: Token,
    pub name: &'static str,
    pub sig: &'static [u8],
}

impl Assembly {
    pub fn load(id: AsmId, bytes: Vec<u8>, path: Option<PathBuf>) -> Result<Assembly> {
        let bytes: &'static [u8] = Box::leak(bytes.into_boxed_slice());
        let image = PeImage::parse(bytes).map_err(err("not a managed assembly"))?;
        let md = image.metadata().map_err(err("bad metadata"))?;
        let name = match md.tables().row::<cildec::tables::AssemblyRow>(1) {
            Ok(r) => md.strings().str(r.name).unwrap_or("?").to_string(),
            Err(_) => path.as_ref().and_then(|p| p.file_stem()).map(|s| s.to_string_lossy().into_owned()).unwrap_or_default(),
        };
        Ok(Assembly {
            id,
            name,
            path,
            image,
            md,
            by_name: OnceCell::new(),
            nested: OnceCell::new(),
            forwarders: OnceCell::new(),
            objects: OnceCell::new(),
        })
    }

    pub fn metadata(&self) -> &Metadata<'static> {
        &self.md
    }

    pub fn image(&self) -> &PeImage<'static> {
        &self.image
    }

    pub fn str(&self, i: cildec::StringIndex) -> &'static str {
        self.md.strings().str(i).unwrap_or("?")
    }

    fn rows<R: cildec::TableRow>(&self, t: TableId) -> u32 {
        let _ = std::marker::PhantomData::<R>;
        self.md.tables().logical_row_count(t)
    }

    pub fn entry_point(&self) -> Option<Token> {
        self.image.entry_point_token().filter(|t| !t.is_null())
    }

    // ---- types ------------------------------------------------------------------------------

    pub fn type_def_count(&self) -> u32 {
        self.rows::<TypeDefRow>(TableId::TypeDef)
    }

    pub fn type_def(&self, rid: u32) -> Result<TypeDefRow> {
        self.md.tables().type_def(rid).map_err(err("TypeDef"))
    }

    pub fn type_name(&self, rid: u32) -> Result<(&'static str, &'static str)> {
        let r = self.type_def(rid)?;
        Ok((self.str(r.type_namespace), self.str(r.type_name)))
    }

    /// `Namespace.Outer+Inner` as the runtime names it.
    pub fn full_type_name(&self, rid: u32) -> String {
        let Ok((ns, n)) = self.type_name(rid) else { return "?".into() };
        let base = if ns.is_empty() { n.to_string() } else { format!("{ns}.{n}") };
        match self.enclosing(rid) {
            Some(o) => format!("{}+{n}", self.full_type_name(o)),
            None => base,
        }
    }

    /// The first top-level type named `namespace.name`.
    pub fn find_type(&self, namespace: &str, name: &str) -> Option<u32> {
        let map = self.by_name.get_or_init(|| {
            let mut m = HashMap::new();
            for rid in 1..=self.type_def_count() {
                if self.enclosing(rid).is_none() {
                    if let Ok((ns, n)) = self.type_name(rid) {
                        m.entry((ns, n)).or_insert(rid);
                    }
                }
            }
            m
        });
        map.get(&(namespace, name)).copied()
    }

    fn nested_maps(&self) -> &(HashMap<u32, u32>, HashMap<(u32, &'static str), u32>) {
        self.nested.get_or_init(|| {
            let mut enclosing = HashMap::new();
            let mut children = HashMap::new();
            for (_, row) in self.md.tables().iter::<NestedClassRow>() {
                let Ok(row) = row else { continue };
                let (n, e) = (row.nested_class.get(), row.enclosing_class.get());
                enclosing.insert(n, e);
                if let Ok((_, name)) = self.type_name(n) {
                    children.insert((e, name), n);
                }
            }
            (enclosing, children)
        })
    }

    pub fn enclosing(&self, rid: u32) -> Option<u32> {
        self.nested_maps().0.get(&rid).copied()
    }

    pub fn nested_type(&self, outer: u32, name: &str) -> Option<u32> {
        self.nested_maps().1.get(&(outer, name)).copied()
    }

    /// The `TypeDef` or `TypeRef` a `TypeDefOrRef` token's `extends` / `interface` names; `TypeSpec`
    /// is returned unchanged for the caller to decode.
    pub fn type_ref(&self, rid: u32) -> Result<TypeRefInfo> {
        let r: TypeRefRow = self.md.tables().type_ref(rid).map_err(err("TypeRef"))?;
        Ok(TypeRefInfo { scope: r.resolution_scope, namespace: self.str(r.type_namespace), name: self.str(r.type_name) })
    }

    pub fn type_spec_sig(&self, rid: u32) -> Result<SigType> {
        let r = self.md.tables().type_spec(rid).map_err(err("TypeSpec"))?;
        let blob = self.md.blobs().get(r.signature).map_err(err("TypeSpec blob"))?;
        let t = sg::TypeSpecSig::parse(blob).map_err(err("TypeSpec signature"))?;
        Ok(SigType::from_cildec(&t.type_))
    }

    // ---- members ----------------------------------------------------------------------------

    pub fn method_count(&self) -> u32 {
        self.rows::<MethodDefRow>(TableId::MethodDef)
    }

    pub fn field_count(&self) -> u32 {
        self.rows::<FieldRow>(TableId::Field)
    }

    /// The `MethodDef` rids a type declares.
    pub fn type_methods(&self, rid: u32) -> Range<u32> {
        let start = self.type_def(rid).map(|r| r.method_list.get()).unwrap_or(1);
        let end = if rid < self.type_def_count() {
            self.type_def(rid + 1).map(|r| r.method_list.get()).unwrap_or(start)
        } else {
            self.method_count() + 1
        };
        start..end.max(start)
    }

    pub fn type_fields(&self, rid: u32) -> Range<u32> {
        let start = self.type_def(rid).map(|r| r.field_list.get()).unwrap_or(1);
        let end = if rid < self.type_def_count() {
            self.type_def(rid + 1).map(|r| r.field_list.get()).unwrap_or(start)
        } else {
            self.field_count() + 1
        };
        start..end.max(start)
    }

    pub fn method_def(&self, rid: u32) -> Result<MethodDefRow> {
        self.md.tables().method_def(rid).map_err(err("MethodDef"))
    }

    /// The `(module, entry point)` of a P/Invoke method (`[DllImport]`, and CoreLib's
    /// `[LibraryImport]` QCalls, whose module is `QCall`).
    pub fn pinvoke(&self, rid: u32) -> Option<(&'static str, &'static str)> {
        let map = self.md.tables().impl_map_of(Token::new(TableId::MethodDef, rid)).ok()??;
        let module = self.md.tables().module_ref(map.import_scope.get()).ok()?;
        Some((self.str(module.name), self.str(map.import_name)))
    }

    /// The `PInvokeAttributes` of a P/Invoke method (`CharSet`, `SetLastError`, `ExactSpelling`,
    /// calling convention).
    pub fn pinvoke_flags(&self, rid: u32) -> Option<u16> {
        let map = self.md.tables().impl_map_of(Token::new(TableId::MethodDef, rid)).ok()??;
        Some(map.mapping_flags)
    }

    /// `(sequence, ParamAttributes, Param rid)` of every `Param` row of `MethodDef` `rid`
    /// (sequence 0 is the return value).
    pub fn param_rows(&self, rid: u32) -> Vec<(u16, u16, u32)> {
        let Ok(row) = self.method_def(rid) else { return Vec::new() };
        let start = row.param_list.get();
        let end = if rid < self.method_count() {
            self.method_def(rid + 1).map(|r| r.param_list.get()).unwrap_or(start)
        } else {
            self.rows::<cildec::tables::ParamRow>(TableId::Param) + 1
        };
        (start..end.max(start)).filter_map(|p| self.md.tables().param(p).ok().map(|r| (r.sequence, r.flags, p))).collect()
    }

    /// The `MarshalAs` descriptor (`FieldMarshal` blob) of a `Param` or `Field`.
    pub fn marshal_descriptor(&self, owner: Token) -> Option<&'static [u8]> {
        let blob = self.md.tables().field_marshal_of(owner).ok()??;
        self.md.blobs().get(cildec::BlobIndex(blob)).ok()
    }

    /// Attributes of a `TypeDef`.
    pub fn type_flags(&self, rid: u32) -> u32 {
        self.type_def(rid).map(|r| r.flags).unwrap_or(0)
    }

    pub fn method_name(&self, rid: u32) -> &'static str {
        self.method_def(rid).map(|r| self.str(r.name)).unwrap_or("?")
    }

    /// The names of the parameters of `MethodDef` `rid` by 1-based position (0 is the return
    /// value); a parameter without a `Param` row has no entry.
    pub fn param_names(&self, rid: u32) -> Vec<(u16, &'static str)> {
        let Ok(row) = self.method_def(rid) else { return Vec::new() };
        let start = row.param_list.get();
        let end = if rid < self.method_count() {
            self.method_def(rid + 1).map(|r| r.param_list.get()).unwrap_or(start)
        } else {
            self.rows::<cildec::tables::ParamRow>(TableId::Param) + 1
        };
        (start..end.max(start))
            .filter_map(|p| self.md.tables().param(p).ok())
            .map(|p| (p.sequence, self.str(p.name)))
            .collect()
    }

    /// The constructor and the value blob of every custom attribute attached to `parent`.
    pub fn attribute_blobs(&self, parent: Token) -> Vec<(Token, Vec<u8>)> {
        let tables = self.md.tables();
        let Ok(rids) = tables.custom_attributes(parent) else { return Vec::new() };
        rids.into_iter()
            .filter_map(|rid| {
                let row = tables.custom_attribute(rid).ok()?;
                let blob = self.md.blobs().get(row.value).ok()?;
                Some((row.constructor, blob.to_vec()))
            })
            .collect()
    }

    /// The type of the constructor of every custom attribute attached to `parent`.
    pub fn attribute_types(&self, parent: Token) -> Vec<Token> {
        let tables = self.md.tables();
        let Ok(rids) = tables.custom_attributes(parent) else { return Vec::new() };
        rids.into_iter()
            .filter_map(|rid| {
                let ctor = tables.custom_attribute(rid).ok()?.constructor;
                match ctor.table()? {
                    TableId::MemberRef => Some(tables.member_ref(ctor.rid()).ok()?.class),
                    TableId::MethodDef => self.method_owner(ctor.rid()).map(|t| Token::new(TableId::TypeDef, t)),
                    _ => None,
                }
            })
            .collect()
    }

    /// The type that declares `MethodDef` `rid`.
    pub fn method_owner(&self, rid: u32) -> Option<u32> {
        self.owner_of(rid, Self::type_methods)
    }

    /// The type that declares `Field` `rid`.
    pub fn field_owner(&self, rid: u32) -> Option<u32> {
        self.owner_of(rid, Self::type_fields)
    }

    /// The type whose `members` hold `rid`: the rows of a member table are in type order.
    fn owner_of(&self, rid: u32, members: impl Fn(&Self, u32) -> Range<u32>) -> Option<u32> {
        let (mut lo, mut hi) = (1u32, self.type_def_count());
        let mut found = None;
        while lo <= hi {
            let mid = (lo + hi) / 2;
            if members(self, mid).start <= rid {
                found = Some(mid);
                lo = mid + 1;
            } else {
                hi = mid - 1;
            }
        }
        found.filter(|&t| members(self, t).contains(&rid))
    }

    pub fn method_sig(&self, rid: u32) -> Result<MethodSignature> {
        let r = self.method_def(rid)?;
        self.sig_of_blob(r.signature)
    }

    pub fn sig_of_blob(&self, blob: cildec::BlobIndex) -> Result<MethodSignature> {
        let bytes = self.md.blobs().get(blob).map_err(err("signature blob"))?;
        parse_method_sig(bytes)
    }

    pub fn method_body(&self, rid: u32) -> Result<Option<MethodBody<'static>>> {
        let row = self.method_def(rid)?;
        MethodBody::from_image(&self.image, &row).map_err(err("method body"))
    }

    pub fn local_sig(&self, token: Token) -> Result<Vec<SigType>> {
        let row = self.md.tables().stand_alone_sig(token.rid()).map_err(err("StandAloneSig"))?;
        let blob = self.md.blobs().get(row.signature).map_err(err("locals blob"))?;
        let sig = sg::LocalVarSig::parse(blob).map_err(err("locals signature"))?;
        Ok(sig
            .locals
            .iter()
            .map(|l| {
                let t = SigType::from_cildec(&l.type_);
                if l.by_ref {
                    SigType::ByRef(Box::new(t))
                } else {
                    t
                }
            })
            .collect())
    }

    /// The value of the Constant row of field `rid` (an enum member), sign-extended for a signed
    /// type.
    pub fn field_constant(&self, rid: u32) -> Option<u64> {
        let row = self.md.tables().constant_of(Token::new(TableId::Field, rid)).ok()??;
        let b = self.md.blobs().get(row.value).ok()?;
        let signed = |n: usize| -> Option<u64> {
            let mut w = [0u8; 8];
            w[..n].copy_from_slice(b.get(..n)?);
            let x = u64::from_le_bytes(w);
            let shift = 64 - 8 * n as u32;
            Some(((x << shift) as i64 >> shift) as u64)
        };
        let unsigned = |n: usize| -> Option<u64> {
            let mut w = [0u8; 8];
            w[..n].copy_from_slice(b.get(..n)?);
            Some(u64::from_le_bytes(w))
        };
        match row.type_raw & 0xff {
            0x02 | 0x05 => unsigned(1),
            0x04 => signed(1),
            0x03 | 0x07 => unsigned(2),
            0x06 => signed(2),
            0x09 => unsigned(4),
            0x08 => signed(4),
            0x0a | 0x0b => unsigned(8),
            _ => None,
        }
    }

    /// The constructor tokens (`MethodDef` or `MemberRef`) of the custom attributes on `owner`.
    pub fn attribute_constructors(&self, owner: Token) -> Vec<Token> {
        let tables = self.md.tables();
        let Ok(rids) = tables.custom_attributes(owner) else { return Vec::new() };
        rids.into_iter().filter_map(|r| tables.custom_attribute(r).ok().map(|row| row.constructor)).collect()
    }

    /// The assembly's display name as `Type.FullName` qualifies a type: `name, Version=a.b.c.d,
    /// Culture=neutral, PublicKeyToken=...` (`null` without a strong name).
    pub fn display_name(&self) -> String {
        let Ok(r) = self.md.tables().row::<cildec::tables::AssemblyRow>(1) else { return self.name.clone() };
        let token = match self.md.blobs().get(r.public_key) {
            Ok(key) if !key.is_empty() => {
                let d = lumen_common::hash::digest(lumen_common::hash::Algo::Sha1, key);
                d[d.len() - 8..].iter().rev().map(|b| format!("{b:02x}")).collect::<String>()
            }
            _ => "null".to_string(),
        };
        let culture = self.md.strings().str(r.culture).unwrap_or("");
        let culture = if culture.is_empty() { "neutral" } else { culture };
        format!("{}, Version={}.{}.{}.{}, Culture={culture}, PublicKeyToken={token}", self.name, r.major_version, r.minor_version, r.build_number, r.revision_number)
    }

    pub fn field_row(&self, rid: u32) -> Result<FieldRow> {
        self.md.tables().field(rid).map_err(err("Field"))
    }

    pub fn field_type(&self, rid: u32) -> Result<SigType> {
        let r = self.field_row(rid)?;
        let blob = self.md.blobs().get(r.signature).map_err(err("field blob"))?;
        let f = sg::FieldSig::parse(blob).map_err(err("field signature"))?;
        Ok(SigType::from_cildec(&f.type_))
    }

    pub fn standalone_sig(&self, token: Token) -> Result<MethodSignature> {
        let row = self.md.tables().stand_alone_sig(token.rid()).map_err(err("StandAloneSig"))?;
        self.sig_of_blob(row.signature)
    }

    pub fn member_ref(&self, rid: u32) -> Result<MemberRefInfo> {
        let r: MemberRefRow = self.md.tables().member_ref(rid).map_err(err("MemberRef"))?;
        let sig = self.md.blobs().get(r.signature).map_err(err("MemberRef blob"))?;
        Ok(MemberRefInfo { parent: r.class, name: self.str(r.name), sig })
    }

    pub fn method_spec(&self, rid: u32) -> Result<(Token, Vec<SigType>)> {
        let r: MethodSpecRow = self.md.tables().method_spec(rid).map_err(err("MethodSpec"))?;
        let blob = self.md.blobs().get(r.instantiation).map_err(err("MethodSpec blob"))?;
        let s = sg::MethodSpecSig::parse(blob).map_err(err("MethodSpec signature"))?;
        Ok((r.method, s.args.iter().map(SigType::from_cildec).collect()))
    }

    pub fn user_string(&self, token: cildec::UserStringToken) -> String {
        self.md.user_strings().get(token).map(|s| s.to_string_lossy()).unwrap_or_default()
    }

    // ---- generics ---------------------------------------------------------------------------

    /// The generic parameters a TypeDef or MethodDef token declares, in order.
    pub fn generic_params(&self, owner: Token) -> Vec<GenericParamInfo> {
        let tables = self.md.tables();
        let Ok(rids) = tables.generic_params(owner) else { return Vec::new() };
        rids.into_iter()
            .filter_map(|rid| {
                let row = tables.generic_param(rid).ok()?;
                let constraints = tables
                    .generic_param_constraints(cildec::Rid::<cildec::marker::GenericParam>::new(rid))
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|c| tables.generic_param_constraint(c).ok().map(|r| r.constraint))
                    .collect();
                Some(GenericParamInfo { number: row.number as u32, flags: row.flags, name: self.str(row.name), constraints })
            })
            .collect()
    }

    // ---- references -------------------------------------------------------------------------

    pub fn assembly_ref_name(&self, rid: u32) -> Option<&'static str> {
        let r = self.md.tables().assembly_ref(rid).ok()?;
        Some(self.str(r.name))
    }

    /// The `ExportedType` (type forwarder) naming `namespace.name`, as the token of its
    /// implementation (`AssemblyRef` or, for a nested forwarded type, another `ExportedType`).
    pub fn forwarder(&self, namespace: &str, name: &str) -> Option<Token> {
        let map = self.forwarders.get_or_init(|| {
            let mut m = HashMap::new();
            for (_, row) in self.md.tables().iter::<ExportedTypeRow>() {
                let Ok(row) = row else { continue };
                m.insert((self.str(row.type_namespace), self.str(row.type_name)), row.implementation);
            }
            m
        });
        map.get(&(namespace, name)).copied()
    }
}
