//! Building descriptors from metadata, and resolving member tokens to them.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use cildec::{TableId, Token};

use super::{FieldDesc, FieldId, InitState, MethodDesc, MethodId, MethodImpl, MethodTable, Prim, Store, TypeDesc, TypeId, TypeKind, TypeSystem};
use crate::metadata::assembly::{Assembly, Result};
use crate::metadata::{AsmId, DefRef, MethodSignature, SigType};
use crate::value::Value;

const TYPE_INTERFACE: u32 = 0x20;
const FIELD_STATIC: u16 = 0x0010;
const FIELD_LITERAL: u16 = 0x0040;
const IMPL_INTERNAL_CALL: u16 = 0x1000;
const METHOD_PINVOKE_IMPL: u16 = 0x2000;

/// What a call-site token names.
pub enum Callee {
    Method(MethodId),
    /// A method implemented by the runtime, keyed `Namespace.Type::name(params)`.
    Icall { key: String, sig: Rc<MethodSignature> },
    /// A method of an array type (`newobj`, `Get`, `Set`, `Address` of a multi-dimensional array).
    ArrayMethod { array: TypeId, op: ArrayOp, sig: Rc<MethodSignature> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArrayOp {
    Ctor,
    Get,
    Set,
    Address,
}

impl TypeSystem {
    pub fn type_from_def(&mut self, d: DefRef) -> Result<TypeId> {
        if let Some(&t) = self.by_def.get(&d) {
            return Ok(t);
        }
        let asm = self.universe.get(d.asm).clone();
        let row = asm.type_def(d.rid)?;
        let name: Rc<str> = asm.full_type_name(d.rid).into();
        let extends = Some(row.extends).filter(|t| !t.is_null());
        let kind = self.classify(d.asm, &name, row.flags, extends);
        let id = TypeId(self.types.len() as u32);
        let mt_flags = match kind {
            TypeKind::Interface => crate::types::method_table::flags::CATEGORY_INTERFACE,
            TypeKind::Struct | TypeKind::Enum => crate::types::method_table::flags::CATEGORY_VALUE_TYPE,
            _ => 0,
        };
        let prim = if asm.name == super::layout::CORELIB { super::layout::prim_of_name(&name) } else { None };
        let mut td = TypeDesc::blank(id, kind, name, mt_flags);
        td.def = Some(d);
        td.extends = extends;
        td.generic_params = asm.generic_params(Token::new(TableId::TypeDef, d.rid)).len() as u32;
        if td.generic_params > 0 {
            td.mt.flags |= crate::types::method_table::flags::TYPICAL_INST;
        }
        td.obj.prim.set(prim);
        td.obj.before_field_init = asm.before_field_init(d.rid);
        self.types.push(td);
        self.by_def.insert(d, id);

        let methods: Vec<MethodId> = asm.type_methods(d.rid).map(|rid| self.push_method(&asm, id, rid)).collect::<Result<_>>()?;
        let cctor = methods.iter().copied().find(|&m| self.method(m).name == ".cctor");

        let (mut instance, mut statics) = (0u32, 0u32);
        let mut fields = Vec::new();
        for rid in asm.type_fields(d.rid) {
            let f = asm.field_row(rid)?;
            let fid = FieldId(self.fields.len() as u32);
            let slot = if f.flags & FIELD_LITERAL != 0 {
                u32::MAX
            } else if f.flags & FIELD_STATIC != 0 {
                statics += 1;
                statics - 1
            } else {
                instance += 1;
                instance - 1
            };
            self.fields.push(FieldDesc {
                id: fid,
                owner: id,
                asm: d.asm,
                rid,
                name: asm.str(f.name).into(),
                flags: f.flags,
                ty: asm.field_type(rid)?,
                slot,
                offset: 0,
                store: Store::Ref,
            });
            self.field_by_def.insert((d.asm, rid), fid);
            fields.push(fid);
        }
        let static_types: Vec<SigType> =
            fields.iter().filter(|&&f| self.field(f).is_static() && !self.field(f).is_literal()).map(|&f| self.field(f).ty.clone()).collect();
        let defaults: Vec<Value> = static_types.iter().map(|ty| self.default_value(d.asm, ty)).collect();

        let t = &mut self.types[id.0 as usize];
        t.methods = methods;
        t.fields = fields;
        t.instance_slots = instance;
        t.statics = RefCell::new(defaults);
        t.cctor = cctor;
        t.init = Cell::new(if cctor.is_some() { InitState::Pending } else { InitState::Done });
        Ok(id)
    }

    fn classify(&mut self, asm: AsmId, name: &str, flags: u32, extends: Option<Token>) -> TypeKind {
        if flags & TYPE_INTERFACE != 0 {
            return TypeKind::Interface;
        }
        if matches!(name, "System.Enum" | "System.ValueType" | "System.Object" | "System.__Canon") {
            return TypeKind::Class;
        }
        let Some(ext) = extends else { return TypeKind::Class };
        match self.token_type_name(asm, ext).as_deref() {
            Some("System.ValueType") => TypeKind::Struct,
            Some("System.Enum") => TypeKind::Enum,
            Some("System.MulticastDelegate" | "System.Delegate") => TypeKind::Delegate,
            _ => TypeKind::Class,
        }
    }

    /// `Namespace.Outer+Inner` of a `TypeDef` or `TypeRef` token, without loading anything.
    pub fn token_type_name(&self, asm: AsmId, t: Token) -> Option<String> {
        let a = self.universe.get(asm);
        match t.table()? {
            TableId::TypeDef => Some(a.full_type_name(t.rid())),
            TableId::TypeRef => {
                let r = a.type_ref(t.rid()).ok()?;
                if r.scope.table() == Some(TableId::TypeRef) {
                    let outer = self.token_type_name(asm, r.scope)?;
                    return Some(format!("{outer}+{}", r.name));
                }
                Some(if r.namespace.is_empty() { r.name.to_string() } else { format!("{}.{}", r.namespace, r.name) })
            }
            _ => None,
        }
    }

    pub fn method_from_def(&mut self, asm: AsmId, rid: u32) -> Result<MethodId> {
        if let Some(&m) = self.method_by_def.get(&(asm, rid)) {
            return Ok(m);
        }
        let a = self.universe.get(asm).clone();
        let owner = match a.method_owner(rid) {
            Some(t) => self.type_from_def(DefRef { asm, rid: t })?,
            None => return Err(format!("method {rid} has no owner")),
        };
        let start = a.type_methods(self.ty(owner).def.map_or(0, |d| d.rid)).start;
        let m = self.ty(owner).methods[(rid - start) as usize];
        self.method(m).check_sig()?;
        self.method_by_def.insert((asm, rid), m);
        Ok(m)
    }

    fn push_method(&mut self, module: &Rc<Assembly>, owner: TypeId, rid: u32) -> Result<MethodId> {
        let row = module.method_def(rid)?;
        let id = MethodId(self.methods.len() as u32);
        let imp = if row.impl_flags & IMPL_INTERNAL_CALL != 0 || row.flags & METHOD_PINVOKE_IMPL != 0 {
            MethodImpl::Internal
        } else if row.rva == 0 {
            MethodImpl::NoBody
        } else {
            MethodImpl::Il
        };
        self.methods.push(MethodDesc {
            id,
            owner,
            asm: module.id,
            rid,
            name: module.str(row.name),
            flags: row.flags,
            impl_flags: row.impl_flags,
            imp,
            vslot: Cell::new(None),
            inst: None,
            module: module.clone(),
            sig: Default::default(),
        });
        Ok(id)
    }

    /// The registry keys of an internal call, most specific first: `module!entry` for a P/Invoke
    /// or QCall, the signature key `Namespace.Type::name(params)`, and the bare `Namespace.Type::name`.
    pub fn icall_keys(&self, m: MethodId) -> (Option<String>, String, String) {
        let md = self.method(m);
        let native = self.universe.get(md.asm).pinvoke(md.rid).map(|(module, entry)| {
            let lower = module.to_ascii_lowercase();
            let module = lower.strip_suffix(".dll").unwrap_or(module);
            format!("{module}!{entry}")
        });
        let bare = format!("{}::{}", self.ty(md.owner).name, md.name);
        let params: Vec<String> = md.sig().params.iter().map(|p| self.canon(md.asm, p)).collect();
        (native, format!("{bare}({})", params.join(",")), bare)
    }

    /// Whether `t` has `beforefieldinit`: its `.cctor` runs at the first static field access, not
    /// at the first call of one of its methods.
    pub fn initialises_lazily(&self, t: TypeId) -> bool {
        self.ty(t).obj.before_field_init
    }

    fn trimmed_note(&self) -> &'static str {
        if crate::corelib::framework::selected() == crate::corelib::framework::FrameworkSource::Trimmed {
            " (it is not in the trimmed framework)"
        } else {
            ""
        }
    }

    /// Whether `asm` is part of the shared framework (`System.*`, `Microsoft.*`, `netstandard`).
    pub fn is_framework(&self, asm: AsmId) -> bool {
        let name = &self.universe.get(asm).name;
        name.starts_with("System.") || name.starts_with("Microsoft.") || name == "netstandard" || name == "mscorlib"
    }

    pub fn field_from_def(&mut self, asm: AsmId, rid: u32) -> Result<FieldId> {
        if let Some(&f) = self.field_by_def.get(&(asm, rid)) {
            return Ok(f);
        }
        let a = self.universe.get(asm).clone();
        let owner = a.field_owner(rid).ok_or_else(|| format!("field {rid} has no owner"))?;
        self.type_from_def(DefRef { asm, rid: owner })?;
        self.field_by_def.get(&(asm, rid)).copied().ok_or_else(|| format!("field {rid} not loaded"))
    }

    /// The field a `Field` or `MemberRef` token names (a field of another assembly is a `MemberRef`
    /// whose parent is the declaring type).
    pub fn resolve_field_ref(&mut self, asm: AsmId, token: Token) -> Result<FieldId> {
        self.resolve_field_token(asm, token, &crate::generics::GenericArgs::default())
    }
    /// The base type of `t`, loading it (and its assembly) on first use.
    pub fn base_of(&mut self, t: TypeId) -> Option<TypeId> {
        if let Some(b) = self.ty(t).base.get() {
            return Some(b);
        }
        let (asm, ext) = (self.ty(t).def?.asm, self.ty(t).extends?);
        let args = crate::generics::GenericArgs { class: self.ty(t).generic_args.clone(), method: Vec::new() };
        let b = if ext.table() == Some(TableId::TypeSpec) {
            self.resolve_type_token(asm, ext, &args).ok()?
        } else {
            let d = self.universe.resolve_type(asm, ext)?;
            self.type_from_def(d).ok()?
        };
        self.ty(t).base.set(Some(b));
        let parent: *const MethodTable = &*self.ty(b).mt;
        // SAFETY: the record is boxed (stable address) and only written here, before any object of
        // the type is allocated on this thread.
        unsafe { (*(&*self.ty(t).mt as *const MethodTable as *mut MethodTable)).parent = parent };
        Some(b)
    }

    /// The underlying integer type of the enum a type token names.
    pub fn enum_underlying(&mut self, asm: AsmId, token: Token) -> Option<SigType> {
        let d = self.universe.resolve_type(asm, token)?;
        let t = self.type_from_def(d).ok()?;
        if self.ty(t).kind != TypeKind::Enum {
            return None;
        }
        let f = self.ty(t).fields.iter().copied().find(|&f| !self.field(f).is_static())?;
        Some(self.field(f).ty.clone())
    }

    /// The zero value of a type: what a fresh local, field or array element holds.
    pub fn default_value(&mut self, asm: AsmId, t: &SigType) -> Value {
        match t {
            SigType::Bool | SigType::Char | SigType::I1 | SigType::U1 | SigType::I2 | SigType::U2 | SigType::I4 | SigType::U4 => {
                Value::i4(0)
            }
            SigType::I8 | SigType::U8 => Value::I8(0),
            SigType::R4 => Value::r4(0.0),
            SigType::R8 => Value::R8(0.0),
            SigType::IntPtr | SigType::UIntPtr => Value::NInt(0),
            SigType::ValueType(tok) => match self.enum_underlying(asm, *tok) {
                Some(u) => self.default_value(asm, &u),
                None => Value::Null,
            },
            SigType::Type(t) => self.default_of_type(*t),
            _ => Value::Null,
        }
    }

    pub fn prim_of(&self, t: &SigType) -> Option<Prim> {
        Some(match t {
            SigType::Bool => Prim::Bool,
            SigType::Char => Prim::Char,
            SigType::I1 => Prim::I1,
            SigType::U1 => Prim::U1,
            SigType::I2 => Prim::I2,
            SigType::U2 => Prim::U2,
            SigType::I4 => Prim::I4,
            SigType::U4 => Prim::U4,
            SigType::I8 => Prim::I8,
            SigType::U8 => Prim::U8,
            SigType::R4 => Prim::R4,
            SigType::R8 => Prim::R8,
            SigType::IntPtr => Prim::IntPtr,
            SigType::UIntPtr => Prim::UIntPtr,
            _ => return None,
        })
    }

    /// A canonical text of a signature type, equal for the same type seen from two assemblies.
    pub fn canon(&self, asm: AsmId, t: &SigType) -> String {
        match t {
            SigType::Class(tok) | SigType::ValueType(tok) => self.token_type_name(asm, *tok).unwrap_or_else(|| "?".into()),
            SigType::Var(n) => format!("!{n}"),
            SigType::MVar(n) => format!("!!{n}"),
            SigType::Ptr(e) => format!("{}*", self.canon(asm, e)),
            SigType::ByRef(e) => format!("{}&", self.canon(asm, e)),
            SigType::SzArray(e) => format!("{}[]", self.canon(asm, e)),
            SigType::Array(e, r) => format!("{}[{r}]", self.canon(asm, e)),
            SigType::GenericInst { def, args, .. } => {
                let a: Vec<String> = args.iter().map(|a| self.canon(asm, a)).collect();
                format!("{}<{}>", self.token_type_name(asm, *def).unwrap_or_else(|| "?".into()), a.join(","))
            }
            SigType::FnPtr(_) => "fnptr".into(),
            SigType::Type(t) => self.canon_of_type(*t),
            prim => prim.short_name().into(),
        }
    }

    /// [`canon`] of the signature that denotes runtime type `t`, so a substituted signature
    /// and a written one compare equal.
    fn canon_of_type(&self, t: TypeId) -> String {
        let td = self.ty(t);
        if let Some(p) = td.obj.prim.get() {
            return crate::generics::sig_of_prim(p).short_name().into();
        }
        match (&*td.name, td.kind) {
            ("System.String", _) => "string".into(),
            ("System.Object", _) => "object".into(),
            (_, TypeKind::SzArray) => format!("{}[]", self.canon_of_type(td.element.unwrap_or(t))),
            (_, TypeKind::Array { rank }) => format!("{}[{rank}]", self.canon_of_type(td.element.unwrap_or(t))),
            (_, TypeKind::ByRef) => format!("{}&", self.canon_of_type(td.element.unwrap_or(t))),
            (_, TypeKind::Pointer) => format!("{}*", self.canon_of_type(td.element.unwrap_or(t))),
            _ => match td.generic_def {
                Some(d) => {
                    let a: Vec<String> = td.generic_args.iter().map(|&a| self.canon_of_type(a)).collect();
                    format!("{}<{}>", self.ty(d).name, a.join(","))
                }
                None => td.name.to_string(),
            },
        }
    }

    pub(crate) fn sigs_match(&self, a_asm: AsmId, a: &MethodSignature, b_asm: AsmId, b: &MethodSignature) -> bool {
        a.has_this == b.has_this
            && a.params.len() == b.params.len()
            && a.generic_arity == b.generic_arity
            && self.canon(a_asm, &a.ret) == self.canon(b_asm, &b.ret)
            && a.params.iter().zip(&b.params).all(|(x, y)| self.canon(a_asm, x) == self.canon(b_asm, y))
    }

    /// The method a call-site token (`call`, `callvirt`, `newobj`, `ldftn`) names.
    pub fn resolve_callee(&mut self, asm: AsmId, token: Token) -> Result<Callee> {
        self.resolve_callee_in(asm, token, &crate::generics::GenericArgs::default())
    }

    /// [`TypeSystem::resolve_callee`] inside a generic context: `!n` / `!!n` in the token's
    /// signatures and type specs are read from `args`.
    pub fn resolve_callee_in(&mut self, asm: AsmId, token: Token, args: &crate::generics::GenericArgs) -> Result<Callee> {
        match token.table() {
            Some(TableId::MethodDef) => Ok(Callee::Method(self.method_from_def(asm, token.rid())?)),
            Some(TableId::MemberRef) => {
                if let Some(&m) = self.member_refs.get(&(asm, token.rid(), None)) {
                    return Ok(Callee::Method(m));
                }
                let a = self.universe.get(asm).clone();
                let info = a.member_ref(token.rid())?;
                let sig = Rc::new(crate::metadata::assembly::parse_method_sig(info.sig)?);
                match info.parent.table() {
                    Some(TableId::TypeRef) | Some(TableId::TypeDef) => {
                        let type_name = self.token_type_name(asm, info.parent).unwrap_or_default();
                        let key = format!("{type_name}::{}{}", info.name, sig.short_params());
                        if crate::corelib::lookup(&key).is_some() {
                            return Ok(Callee::Icall { key, sig });
                        }
                        let d = self
                            .universe
                            .resolve_type(asm, info.parent)
                            .ok_or_else(|| format!("cannot resolve type {type_name} (referenced from {})", a.name))?;
                        let mut cur = Some(self.type_from_def(d)?);
                        while let Some(t) = cur {
                            let found = self.ty(t).methods.clone().into_iter().find(|&m| {
                                let md = self.method(m);
                                *md.name == *info.name && self.sigs_match(asm, &sig, md.asm, md.sig())
                            });
                            if let Some(m) = found {
                                self.member_refs.insert((asm, token.rid(), None), m);
                                return Ok(Callee::Method(m));
                            }
                            cur = self.base_of(t);
                        }
                        Err(format!("method not found: {key}{}", self.trimmed_note()))
                    }
                    Some(TableId::TypeSpec) if self.array_parent(asm, info.parent).is_none() => {
                        let owner = self.resolve_type_token(asm, info.parent, args)?;
                        let key = (asm, token.rid(), Some(owner));
                        if let Some(&m) = self.member_refs.get(&key) {
                            return Ok(Callee::Method(m));
                        }
                        let m = self.member_of_instance(owner, asm, info.name, &sig)?;
                        self.member_refs.insert(key, m);
                        Ok(Callee::Method(m))
                    }
                    Some(TableId::TypeSpec) => {
                        let array = self.array_parent(asm, info.parent).ok_or_else(|| format!("unsupported member reference parent for {}", info.name))?;
                        let op = match &*info.name {
                            ".ctor" => ArrayOp::Ctor,
                            "Get" => ArrayOp::Get,
                            "Set" => ArrayOp::Set,
                            "Address" => ArrayOp::Address,
                            other => return Err(format!("unsupported array method {other}")),
                        };
                        Ok(Callee::ArrayMethod { array, op, sig })
                    }
                    _ => Err(format!("unsupported member reference parent for {}", info.name)),
                }
            }
            Some(TableId::MethodSpec) => self.resolve_method_spec(asm, token.rid(), args).map(Callee::Method),
            _ => Err(format!("bad method token {:#x}", token.value())),
        }
    }
}
