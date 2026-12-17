//! The image file: shared tables (assemblies, strings, types, methods, fields, lookups) and one
//! entry per translated method. Everything is written by name: an assembly by name and closure
//! hash, a definition by assembly and metadata row, an instantiation as a definition with
//! arguments, a method as its owner and position, so that a later process resolves it to its own
//! ids. A table entry refers only to earlier entries or to other tables.
//!
//! ```text
//! file    = "LCIM" fingerprint:u64le assemblies strings types methods fields lookups entries
//! entries = count (length-prefixed entry)*
//! entry   = assembly row class-args method-args has-code [body consts relocs catches]
//! ```

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use lumen_common::aot::wire::{Reader, Writer};

use super::{Code, Item, Reloc, Target};
use crate::generics::{GenericArgs, Lookup, LookupKind};
use crate::metadata::{AsmId, DefRef, MethodSignature};
use crate::runtime::Runtime;
use crate::translate::Const;
use crate::types::{FieldId, MethodId, TokenHandle, TypeId, TypeKind};

const MAGIC: &[u8; 4] = b"LCIM";
const HEADER: usize = 12;
const MAX_RANK: u32 = 32;
const MAX_DEPTH: u32 = 64;

const T_DEF: u8 = 0;
const T_INST: u8 = 1;
const T_ARRAY: u8 = 2;
const T_BYREF: u8 = 3;
const T_PTR: u8 = 4;
const T_FRAME: u8 = 5;
const T_FUNCTION: u8 = 6;

const HAS_THIS: u8 = 1;
const UNMANAGED: u8 = 2;
const VARARG: u8 = 4;

const FLAG_LAYOUT: u8 = 1;
const FLAG_DISPATCH: u8 = 2;

const C_NULL: u8 = 0;
const C_I4: u8 = 1;
const C_I8: u8 = 2;
const C_NINT: u8 = 3;
const C_PTR0: u8 = 4;
const C_R4: u8 = 5;
const C_R8: u8 = 6;
const C_TYPE: u8 = 8;
const C_TYPE_ID: u8 = 9;
const C_METHOD: u8 = 10;
const C_BODY: u8 = 11;
const C_ICALL: u8 = 12;
const C_DATA: u8 = 14;
const C_LOOKUP: u8 = 15;
const C_METHOD_INFO: u8 = 16;
const C_FIELD_INFO: u8 = 17;

const R_TYPE: u8 = 0;
const R_METHOD: u8 = 1;
const R_FIELD: u8 = 2;
const R_LOOKUP: u8 = 3;
const R_LITERAL: u8 = 4;

fn lookup_kind_byte(k: LookupKind) -> u8 {
    match k {
        LookupKind::Type => 0,
        LookupKind::TypeObject => 1,
        LookupKind::Method => 2,
        LookupKind::Field => 3,
        LookupKind::MemberHandle => 4,
    }
}

fn lookup_kind_of(b: u8) -> Option<LookupKind> {
    Some(match b {
        0 => LookupKind::Type,
        1 => LookupKind::TypeObject,
        2 => LookupKind::Method,
        3 => LookupKind::Field,
        4 => LookupKind::MemberHandle,
        _ => return None,
    })
}

// ---- writing -------------------------------------------------------------------------------

#[derive(Default)]
struct Table {
    bytes: Vec<u8>,
    count: u32,
    ids: HashMap<Vec<u8>, u32>,
}

impl Table {
    fn add(&mut self, rec: Writer) -> u32 {
        let rec = rec.finish();
        if let Some(&i) = self.ids.get(&rec) {
            return i;
        }
        let i = self.count;
        self.count += 1;
        self.bytes.extend_from_slice(&rec);
        self.ids.insert(rec, i);
        i
    }
}

struct Out<'a> {
    rt: &'a Runtime,
    frames: HashMap<TypeId, (u32, &'a [u32])>,
    asms: Table,
    strs: Table,
    types: Table,
    methods: Table,
    fields: Table,
    lookups: Table,
    asm_memo: HashMap<AsmId, Option<u32>>,
    type_memo: HashMap<TypeId, Option<u32>>,
    method_memo: HashMap<MethodId, Option<u32>>,
    field_memo: HashMap<FieldId, Option<u32>>,
}

impl<'a> Out<'a> {
    fn new(rt: &'a Runtime) -> Out<'a> {
        let frames = rt.ts.obj.frames.iter().map(|((size, refs), &t)| (t, (*size, refs.as_slice()))).collect();
        Out {
            rt,
            frames,
            asms: Table::default(),
            strs: Table::default(),
            types: Table::default(),
            methods: Table::default(),
            fields: Table::default(),
            lookups: Table::default(),
            asm_memo: HashMap::new(),
            type_memo: HashMap::new(),
            method_memo: HashMap::new(),
            field_memo: HashMap::new(),
        }
    }

    fn asm(&mut self, a: AsmId) -> Option<u32> {
        if let Some(&r) = self.asm_memo.get(&a) {
            return r;
        }
        let u = &self.rt.ts.universe;
        let r = u.closure_hash(a).map(|h| {
            let mut w = Writer::new();
            w.str(&u.get(a).name);
            w.u64_le(h);
            self.asms.add(w)
        });
        self.asm_memo.insert(a, r);
        r
    }

    fn str(&mut self, s: &str) -> u32 {
        let mut w = Writer::new();
        w.str(s);
        self.strs.add(w)
    }

    fn ty(&mut self, t: TypeId) -> Option<u32> {
        if let Some(&r) = self.type_memo.get(&t) {
            return r;
        }
        let r = self.ty_rec(t);
        self.type_memo.insert(t, r);
        r
    }

    fn type_list(&mut self, w: &mut Writer, types: &[TypeId]) -> Option<()> {
        w.usize(types.len());
        for &t in types {
            w.uv(self.ty(t)? as u64);
        }
        Some(())
    }

    fn ty_rec(&mut self, t: TypeId) -> Option<u32> {
        let rt = self.rt;
        let td = rt.ts.ty(t);
        let mut flags = 0;
        if td.obj.layout.get() == 2 {
            flags |= FLAG_LAYOUT;
        }
        if td.obj.dispatch.get() == 2 {
            flags |= FLAG_DISPATCH;
        }
        let mut w = Writer::new();
        if let Some(&(size, refs)) = self.frames.get(&t) {
            w.u8(T_FRAME);
            w.u8(flags);
            w.uv(size as u64);
            w.usize(refs.len());
            for &r in refs {
                w.uv(r as u64);
            }
            return Some(self.types.add(w));
        }
        match td.kind {
            TypeKind::GenericParam { .. } => return None,
            TypeKind::SzArray | TypeKind::Array { .. } => {
                let rank = if let TypeKind::Array { rank } = td.kind { rank } else { 0 };
                let elem = self.ty(td.element?)?;
                w.u8(T_ARRAY);
                w.u8(flags);
                w.uv(elem as u64);
                w.uv(rank as u64);
            }
            TypeKind::FunctionPointer(_) => {
                let sig = rt.ts.function_signature(t)?;
                w.u8(T_FUNCTION);
                w.u8(flags);
                let mut convention = 0;
                if sig.has_this { convention |= HAS_THIS; }
                if sig.unmanaged { convention |= UNMANAGED; }
                if sig.vararg { convention |= VARARG; }
                w.u8(convention);
                w.uv(sig.generic_arity as u64);
                w.uv(self.ty(sig.ret)? as u64);
                self.type_list(&mut w, &sig.params)?;
                if sig.vararg {
                    self.type_list(&mut w, &sig.vararg_params)?;
                }
            }
            TypeKind::ByRef | TypeKind::Pointer => {
                let elem = self.ty(td.element?)?;
                w.u8(if td.kind == TypeKind::ByRef { T_BYREF } else { T_PTR });
                w.u8(flags);
                w.uv(elem as u64);
            }
            _ => {
                if let Some(def) = td.generic_def {
                    let def = self.ty(def)?;
                    w.u8(T_INST);
                    w.u8(flags);
                    w.uv(def as u64);
                    self.type_list(&mut w, &td.generic_args)?;
                } else {
                    let d = td.def?;
                    w.u8(T_DEF);
                    w.u8(flags);
                    w.uv(self.asm(d.asm)? as u64);
                    w.uv(d.rid as u64);
                }
            }
        }
        Some(self.types.add(w))
    }

    fn method(&mut self, m: MethodId) -> Option<u32> {
        if let Some(&r) = self.method_memo.get(&m) {
            return r;
        }
        let r = self.method_rec(m);
        self.method_memo.insert(m, r);
        r
    }

    fn method_rec(&mut self, m: MethodId) -> Option<u32> {
        let rt = self.rt;
        let md = rt.ts.method(m);
        let (def, margs): (MethodId, &[TypeId]) = match &md.inst {
            Some(mi) => (mi.def, &mi.args.method),
            None => (m, &[]),
        };
        let owner = md.owner;
        let home = rt.ts.ty(owner).generic_def.unwrap_or(owner);
        let pos = rt.ts.ty(home).methods.iter().position(|&x| x == def)?;
        let mut w = Writer::new();
        w.uv(self.ty(owner)? as u64);
        w.usize(pos);
        self.type_list(&mut w, margs)?;
        Some(self.methods.add(w))
    }

    fn field(&mut self, f: FieldId) -> Option<u32> {
        if let Some(&r) = self.field_memo.get(&f) {
            return r;
        }
        let r = self.field_rec(f);
        self.field_memo.insert(f, r);
        r
    }

    fn field_rec(&mut self, f: FieldId) -> Option<u32> {
        let rt = self.rt;
        let owner = rt.ts.field(f).owner;
        let pos = rt.ts.ty(owner).fields.iter().position(|&x| x == f)?;
        let mut w = Writer::new();
        w.uv(self.ty(owner)? as u64);
        w.usize(pos);
        Some(self.fields.add(w))
    }

    fn lookup(&mut self, l: Lookup) -> Option<u32> {
        let mut w = Writer::new();
        w.u8(lookup_kind_byte(l.kind));
        w.uv(self.asm(l.asm)? as u64);
        w.uv(l.token.value() as u64);
        Some(self.lookups.add(w))
    }

    fn constant(&mut self, w: &mut Writer, c: &Const) -> Option<()> {
        match c {
            Const::Null => w.u8(C_NULL),
            Const::I4(v) => {
                w.u8(C_I4);
                w.iv(*v as i64);
            }
            Const::I8(v) => {
                w.u8(C_I8);
                w.iv(*v);
            }
            Const::NInt(v) => {
                w.u8(C_NINT);
                w.iv(*v);
            }
            Const::Ptr(0) => w.u8(C_PTR0),
            Const::Ptr(_) => return None,
            #[cfg(feature = "interop")]
            Const::Entry(_) => return None,
            Const::R4(b) => {
                w.u8(C_R4);
                w.u32_le(*b);
            }
            Const::R8(b) => {
                w.u8(C_R8);
                w.u64_le(*b);
            }
            Const::Handle(TokenHandle::Type(t)) => {
                w.u8(C_TYPE);
                w.uv(self.ty(*t)? as u64);
            }
            Const::Handle(TokenHandle::Method(m)) => {
                w.u8(C_METHOD_INFO);
                w.uv(self.method(*m)? as u64);
            }
            Const::Handle(TokenHandle::Field(f)) => {
                w.u8(C_FIELD_INFO);
                w.uv(self.field(*f)? as u64);
            }
            Const::TypeId(t) => {
                w.u8(C_TYPE_ID);
                w.uv(self.ty(*t)? as u64);
            }
            Const::Method(m) => {
                w.u8(C_METHOD);
                w.uv(self.method(*m)? as u64);
            }
            Const::Body(m) => {
                w.u8(C_BODY);
                w.uv(self.method(*m)? as u64);
            }
            Const::Icall(s) => {
                w.u8(C_ICALL);
                w.uv(self.str(s) as u64);
            }
            Const::Data { field, len, .. } => {
                w.u8(C_DATA);
                w.uv(self.field(*field)? as u64);
                w.usize(*len);
            }
            Const::Lookup(i) => {
                let l = *self.rt.ts.generics.lookups.get(*i as usize)?;
                w.u8(C_LOOKUP);
                w.uv(self.lookup(l)? as u64);
            }
        }
        Some(())
    }

    fn reloc(&mut self, w: &mut Writer, r: &Reloc) -> Option<()> {
        w.uv(r.pc as u64);
        match r.target {
            Target::Type(t) => {
                w.u8(R_TYPE);
                w.uv(self.ty(t)? as u64);
            }
            Target::Method(m) => {
                w.u8(R_METHOD);
                w.uv(self.method(m)? as u64);
            }
            Target::Field(f) => {
                w.u8(R_FIELD);
                w.uv(self.field(f)? as u64);
            }
            Target::Literal(key) => {
                w.u8(R_LITERAL);
                w.uv(self.asm(key.asm)? as u64);
                w.uv(key.token.value() as u64);
            }
            Target::Lookup(l) => {
                w.u8(R_LOOKUP);
                w.uv(self.lookup(l)? as u64);
            }
        }
        w.uv(r.flags as u64);
        Some(())
    }

    fn code(&mut self, w: &mut Writer, c: &Code) -> Option<()> {
        w.bytes(&c.body);
        w.usize(c.consts.len());
        for k in &c.consts {
            self.constant(w, k)?;
        }
        w.usize(c.relocs.len());
        for r in &c.relocs {
            self.reloc(w, r)?;
        }
        w.usize(c.catches.len());
        for &t in &c.catches {
            w.uv(self.ty(t)? as u64);
        }
        Some(())
    }

    fn item(&mut self, it: &Item) -> Option<Vec<u8>> {
        let md = self.rt.ts.method(it.method);
        if md.inst.is_some() {
            return None;
        }
        let mut w = Writer::new();
        w.uv(self.asm(md.asm)? as u64);
        w.uv(md.rid as u64);
        for list in [&it.args.class, &it.args.method] {
            self.type_list(&mut w, list)?;
        }
        match &it.code {
            None => w.u8(0),
            Some(c) => {
                w.u8(1);
                self.code(&mut w, c)?;
            }
        }
        Some(w.finish())
    }
}

// ---- reading -------------------------------------------------------------------------------

#[derive(Clone)]
enum TyRec {
    Def { asm: u32, row: u32 },
    Inst { def: u32, args: Vec<u32> },
    Array { elem: u32, rank: u32 },
    ByRef(u32),
    Ptr(u32),
    Function(Box<MethodSignature<u32>>),
    Frame { size: u32, refs: Vec<u32> },
}

struct TyEnt {
    rec: TyRec,
    layout: bool,
    dispatch: bool,
}

#[derive(Clone)]
struct MethodRec {
    owner: u32,
    pos: u32,
    margs: Vec<u32>,
}

struct FieldRec {
    owner: u32,
    pos: u32,
}

struct LookupRec {
    kind: LookupKind,
    asm: u32,
    token: u32,
}

type Memo<T> = Vec<Option<Option<T>>>;

/// A loaded image: the tables decoded, the entries indexed and left as bytes, and what was
/// resolved to this process's ids so far.
pub(crate) struct Image {
    bytes: Rc<Vec<u8>>,
    asms: Vec<(String, u64)>,
    asm_ix: HashMap<String, u32>,
    strings: Vec<Box<str>>,
    types: Vec<TyEnt>,
    methods: Vec<MethodRec>,
    fields: Vec<FieldRec>,
    lookups: Vec<LookupRec>,
    entries: HashMap<(u32, u32), Vec<(usize, usize)>>,
    asm_memo: Vec<Option<AsmId>>,
    type_memo: Memo<TypeId>,
    method_memo: Memo<MethodId>,
    field_memo: Memo<FieldId>,
    lookup_memo: Memo<u32>,
}

type R<T> = Result<T, &'static str>;

fn below(x: u32, limit: usize) -> R<u32> {
    if (x as usize) < limit {
        Ok(x)
    } else {
        Err("bad reference in image")
    }
}

/// Type records form a DAG. A list can only refer to earlier records.
fn type_list(r: &mut Reader, limit: usize) -> R<Vec<u32>> {
    (0..r.count()?).map(|_| below(r.u32()?, limit)).collect()
}

impl Image {
    pub(crate) fn write(rt: &Runtime, items: &[Item]) -> Vec<u8> {
        let mut out = Out::new(rt);
        let mut entries = Vec::new();
        let mut seen = HashSet::new();
        for it in items {
            if !seen.insert((it.method, it.args.clone())) {
                continue;
            }
            if let Some(e) = out.item(it) {
                entries.push(e);
            }
        }
        let mut w = Writer::new();
        w.bytes.extend_from_slice(MAGIC);
        w.u64_le(super::item::fingerprint());
        for t in [&out.asms, &out.strs, &out.types, &out.methods, &out.fields, &out.lookups] {
            w.uv(t.count as u64);
            w.bytes.extend_from_slice(&t.bytes);
        }
        w.usize(entries.len());
        for e in &entries {
            w.bytes(e);
        }
        w.finish()
    }

    pub(crate) fn open(_rt: &Runtime, bytes: Vec<u8>) -> Result<Image, String> {
        Image::parse(bytes).map_err(str::to_string)
    }

    fn parse(bytes: Vec<u8>) -> R<Image> {
        if bytes.len() < HEADER || bytes[..4] != MAGIC[..] {
            return Err("not a bytecode image");
        }
        let fp = u64::from_le_bytes(bytes[4..HEADER].try_into().map_err(|_| "truncated header")?);
        if fp != super::item::fingerprint() {
            return Err("bytecode image of another build");
        }
        let base = bytes.as_ptr() as usize;
        let mut r = Reader::new(&bytes[HEADER..]);

        let n = r.count()?;
        let mut asms = Vec::with_capacity(n);
        let mut asm_ix = HashMap::new();
        for i in 0..n {
            let name = r.str()?.to_string();
            let hash = r.u64_le()?;
            asm_ix.entry(name.clone()).or_insert(i as u32);
            asms.push((name, hash));
        }

        let n = r.count()?;
        let mut strings = Vec::with_capacity(n);
        for _ in 0..n {
            strings.push(Box::<str>::from(r.str()?));
        }

        let n = r.count()?;
        let mut types: Vec<TyEnt> = Vec::with_capacity(n);
        for i in 0..n {
            let tag = r.u8()?;
            let flags = r.u8()?;
            let rec = match tag {
                T_DEF => TyRec::Def { asm: below(r.u32()?, asms.len())?, row: r.u32()? },
                T_INST => {
                    let def = below(r.u32()?, i)?;
                    TyRec::Inst { def, args: type_list(&mut r, i)? }
                }
                T_ARRAY => {
                    let elem = below(r.u32()?, i)?;
                    let rank = r.u32()?;
                    if rank > MAX_RANK {
                        return Err("bad array rank in image");
                    }
                    TyRec::Array { elem, rank }
                }
                T_BYREF => TyRec::ByRef(below(r.u32()?, i)?),
                T_PTR => TyRec::Ptr(below(r.u32()?, i)?),
                T_FUNCTION => {
                    let conv = r.u8()?;
                    if conv & !(HAS_THIS | UNMANAGED | VARARG) != 0 {
                        return Err("invalid calling convention in image");
                    }
                    let vararg = conv & VARARG != 0;
                    TyRec::Function(Box::new(MethodSignature {
                        has_this: conv & HAS_THIS != 0,
                        unmanaged: conv & UNMANAGED != 0,
                        vararg,
                        generic_arity: r.u32()?,
                        ret: below(r.u32()?, i)?,
                        params: type_list(&mut r, i)?,
                        vararg_params: if vararg { type_list(&mut r, i)? } else { Vec::new() },
                    }))
                }
                T_FRAME => {
                    let size = r.u32()?;
                    let k = r.count()?;
                    let mut refs = Vec::with_capacity(k);
                    for _ in 0..k {
                        refs.push(r.u32()?);
                    }
                    TyRec::Frame { size, refs }
                }
                _ => return Err("unknown type record in image"),
            };
            types.push(TyEnt { rec, layout: flags & FLAG_LAYOUT != 0, dispatch: flags & FLAG_DISPATCH != 0 });
        }

        let n = r.count()?;
        let mut methods = Vec::with_capacity(n);
        for _ in 0..n {
            let owner = below(r.u32()?, types.len())?;
            let pos = r.u32()?;
            let margs = type_list(&mut r, types.len())?;
            methods.push(MethodRec { owner, pos, margs });
        }

        let n = r.count()?;
        let mut fields = Vec::with_capacity(n);
        for _ in 0..n {
            fields.push(FieldRec { owner: below(r.u32()?, types.len())?, pos: r.u32()? });
        }

        let n = r.count()?;
        let mut lookups = Vec::with_capacity(n);
        for _ in 0..n {
            let kind = lookup_kind_of(r.u8()?).ok_or("bad lookup in image")?;
            lookups.push(LookupRec { kind, asm: below(r.u32()?, asms.len())?, token: r.u32()? });
        }

        let n = r.count()?;
        let mut entries: HashMap<(u32, u32), Vec<(usize, usize)>> = HashMap::new();
        for _ in 0..n {
            let blob = r.bytes()?;
            let mut b = Reader::new(blob);
            let asm = below(b.u32()?, asms.len())?;
            let row = b.u32()?;
            let start = (blob.as_ptr() as usize).checked_sub(base).ok_or("bad entry")?;
            entries.entry((asm, row)).or_default().push((start, start + blob.len()));
        }
        if !r.is_empty() {
            return Err("trailing bytes in image");
        }

        Ok(Image {
            bytes: Rc::new(bytes),
            asm_memo: vec![None; asms.len()],
            type_memo: vec![None; types.len()],
            method_memo: vec![None; methods.len()],
            field_memo: vec![None; fields.len()],
            lookup_memo: vec![None; lookups.len()],
            asms,
            asm_ix,
            strings,
            types,
            methods,
            fields,
            lookups,
            entries,
        })
    }

    fn asm(&mut self, rt: &Runtime, ix: u32) -> Option<AsmId> {
        if let Some(Some(a)) = self.asm_memo.get(ix as usize) {
            return Some(*a);
        }
        let (name, hash) = self.asms.get(ix as usize)?;
        let id = rt.ts.universe.assemblies().iter().find(|a| a.name == *name)?.id;
        if rt.ts.universe.closure_hash(id)? != *hash {
            return None;
        }
        self.asm_memo[ix as usize] = Some(id);
        Some(id)
    }

    fn ty(&mut self, rt: &mut Runtime, i: u32, depth: u32) -> Option<TypeId> {
        if let Some(r) = self.type_memo.get(i as usize)? {
            return *r;
        }
        if depth > MAX_DEPTH {
            return None;
        }
        let r = self.build_ty(rt, i as usize, depth);
        self.type_memo[i as usize] = Some(r);
        r
    }

    fn tys(&mut self, rt: &mut Runtime, list: &[u32], depth: u32) -> Option<Vec<TypeId>> {
        list.iter().map(|&i| self.ty(rt, i, depth)).collect()
    }

    fn build_ty(&mut self, rt: &mut Runtime, i: usize, depth: u32) -> Option<TypeId> {
        let (layout, dispatch) = (self.types[i].layout, self.types[i].dispatch);
        let t = match self.types[i].rec.clone() {
            TyRec::Def { asm, row } => {
                let a = self.asm(rt, asm)?;
                if row == 0 || row > rt.ts.universe.get(a).type_def_count() {
                    return None;
                }
                rt.ts.type_from_def(DefRef { asm: a, rid: row }).ok()?
            }
            TyRec::Inst { def, args } => {
                let d = self.ty(rt, def, depth + 1)?;
                let args = self.tys(rt, &args, depth + 1)?;
                rt.ts.instantiate_type(d, &args).ok()?
            }
            TyRec::Array { elem, rank } => {
                let e = self.ty(rt, elem, depth + 1)?;
                rt.ts.array_type(e, rank).ok()?
            }
            TyRec::ByRef(e) => {
                let e = self.ty(rt, e, depth + 1)?;
                rt.ts.derived_type(TypeKind::ByRef, e).ok()?
            }
            TyRec::Ptr(e) => {
                let e = self.ty(rt, e, depth + 1)?;
                rt.ts.derived_type(TypeKind::Pointer, e).ok()?
            }
            TyRec::Function(sig) => {
                let resolved = sig.try_map_types(|&id| self.ty(rt, id, depth + 1).ok_or(())).ok()?;
                rt.ts.function_pointer_type(resolved)
            }
            TyRec::Frame { size, refs } => rt.ts.frame_type(size, &refs),
        };
        if layout {
            rt.ts.ensure_layout(t).ok()?;
        }
        if dispatch {
            rt.ts.ensure_dispatch(t).ok()?;
        }
        Some(t)
    }

    fn method(&mut self, rt: &mut Runtime, i: u32) -> Option<MethodId> {
        if let Some(r) = self.method_memo.get(i as usize)? {
            return *r;
        }
        let r = self.build_method(rt, i as usize);
        self.method_memo[i as usize] = Some(r);
        r
    }

    fn build_method(&mut self, rt: &mut Runtime, i: usize) -> Option<MethodId> {
        let rec = self.methods[i].clone();
        let owner = self.ty(rt, rec.owner, 0)?;
        let m = *rt.ts.ty(owner).methods.get(rec.pos as usize)?;
        let margs = self.tys(rt, &rec.margs, 0)?;
        rt.ts.instantiate_method(m, &margs).ok()
    }

    fn field(&mut self, rt: &mut Runtime, i: u32) -> Option<FieldId> {
        if let Some(r) = self.field_memo.get(i as usize)? {
            return *r;
        }
        let (owner, pos) = {
            let f = &self.fields[i as usize];
            (f.owner, f.pos)
        };
        let r = self.ty(rt, owner, 0).and_then(|o| rt.ts.ty(o).fields.get(pos as usize).copied());
        self.field_memo[i as usize] = Some(r);
        r
    }

    fn lookup(&mut self, rt: &mut Runtime, i: u32) -> Option<u32> {
        if let Some(r) = self.lookup_memo.get(i as usize)? {
            return *r;
        }
        let (kind, asm, token) = {
            let l = &self.lookups[i as usize];
            (l.kind, l.asm, l.token)
        };
        let r = self.asm(rt, asm).map(|asm| rt.ts.generics.lookup_index(Lookup { kind, asm, token: cildec::Token(token) }));
        self.lookup_memo[i as usize] = Some(r);
        r
    }

    fn constant(&mut self, rt: &mut Runtime, r: &mut Reader) -> Option<Const> {
        Some(match r.u8().ok()? {
            C_NULL => Const::Null,
            C_I4 => Const::I4(i32::try_from(r.iv().ok()?).ok()?),
            C_I8 => Const::I8(r.iv().ok()?),
            C_NINT => Const::NInt(r.iv().ok()?),
            C_PTR0 => Const::Ptr(0),
            C_R4 => Const::R4(r.u32_le().ok()?),
            C_R8 => Const::R8(r.u64_le().ok()?),
            C_TYPE => Const::Handle(TokenHandle::Type(self.ty(rt, r.u32().ok()?, 0)?)),
            C_METHOD_INFO => Const::Handle(TokenHandle::Method(self.method(rt, r.u32().ok()?)?)),
            C_FIELD_INFO => Const::Handle(TokenHandle::Field(self.field(rt, r.u32().ok()?)?)),
            C_TYPE_ID => Const::TypeId(self.ty(rt, r.u32().ok()?, 0)?),
            C_METHOD => Const::Method(self.method(rt, r.u32().ok()?)?),
            C_BODY => Const::Body(self.method(rt, r.u32().ok()?)?),
            C_ICALL => Const::Icall(self.strings.get(r.u32().ok()? as usize)?.clone()),
            C_DATA => {
                let field = self.field(rt, r.u32().ok()?)?;
                let len = r.usize().ok()?;
                let data = rt.ts.rva_data(field).ok()??.get(..len)?;
                Const::Data { field, len, addr: data.as_ptr() as usize }
            }
            C_LOOKUP => Const::Lookup(self.lookup(rt, r.u32().ok()?)?),
            _ => return None,
        })
    }

    fn reloc(&mut self, rt: &mut Runtime, r: &mut Reader) -> Option<Reloc> {
        let pc = r.u32().ok()?;
        let tag = r.u8().ok()?;
        let i = r.u32().ok()?;
        let target = match tag {
            R_TYPE => Target::Type(self.ty(rt, i, 0)?),
            R_METHOD => Target::Method(self.method(rt, i)?),
            R_FIELD => Target::Field(self.field(rt, i)?),
            R_LITERAL => Target::Literal(crate::objects::Literal {
                asm: self.asm(rt, i)?,
                token: cildec::UserStringToken(r.u32().ok()?),
            }),
            R_LOOKUP => {
                let l = self.lookups.get(i as usize)?;
                let (kind, asm, token) = (l.kind, l.asm, l.token);
                let asm = self.asm(rt, asm)?;
                Target::Lookup(Lookup { kind, asm, token: cildec::Token(token) })
            }
            _ => return None,
        };
        Some(Reloc { pc, target, flags: r.u32().ok()? })
    }

    fn code(&mut self, rt: &mut Runtime, r: &mut Reader) -> Option<Code> {
        let body: Rc<[u8]> = Rc::from(r.bytes().ok()?);
        let n = r.count().ok()?;
        let mut consts = Vec::with_capacity(n);
        for _ in 0..n {
            consts.push(self.constant(rt, r)?);
        }
        let n = r.count().ok()?;
        let mut relocs = Vec::with_capacity(n);
        for _ in 0..n {
            relocs.push(self.reloc(rt, r)?);
        }
        let n = r.count().ok()?;
        let mut catches = Vec::with_capacity(n);
        for _ in 0..n {
            catches.push(self.ty(rt, r.u32().ok()?, 0)?);
        }
        if !r.is_empty() {
            return None;
        }
        Some(Code { body, consts, relocs, catches })
    }

    /// Whether the entry in `r` is for the arguments `args`, with `r` left at the code.
    fn same_args(&mut self, rt: &mut Runtime, r: &mut Reader, args: &GenericArgs) -> Option<bool> {
        for want in [&args.class, &args.method] {
            let n = r.count().ok()?;
            let mut ix = Vec::with_capacity(n);
            for _ in 0..n {
                ix.push(r.u32().ok()?);
            }
            if n != want.len() {
                return Some(false);
            }
            for (&i, &w) in ix.iter().zip(want.iter()) {
                if self.ty(rt, i, 0)? != w {
                    return Some(false);
                }
            }
        }
        Some(true)
    }

    pub(crate) fn find(&mut self, rt: &mut Runtime, method: MethodId, args: &GenericArgs) -> Option<Item> {
        let md = rt.ts.method(method);
        let (asm, rid) = (md.asm, md.rid);
        let ix = *self.asm_ix.get(&rt.ts.universe.get(asm).name)?;
        if self.asm(rt, ix)? != asm {
            return None;
        }
        let ranges = self.entries.get(&(ix, rid))?.clone();
        let bytes = self.bytes.clone();
        for (start, end) in ranges {
            let mut r = Reader::new(bytes.get(start..end)?);
            r.u32().ok()?;
            r.u32().ok()?;
            match self.same_args(rt, &mut r, args) {
                Some(true) => {}
                Some(false) => continue,
                None => return None,
            }
            let code = match r.u8().ok()? {
                0 => None,
                1 => Some(self.code(rt, &mut r)?),
                _ => return None,
            };
            return Some(Item { method, args: args.clone(), code });
        }
        None
    }
}

// ---- the runtime's side --------------------------------------------------------------------

impl Runtime {
    /// Starts recording the methods the program uses, for [`Runtime::take_image`].
    pub fn record_image(&mut self) {
        self.image.recorded = Some(Vec::new());
        self.image.stale = false;
    }

    /// Makes the methods of an image available instead of translating them.
    pub fn load_image(&mut self, bytes: Vec<u8>) -> Result<(), String> {
        let image = Image::open(self, bytes)?;
        self.image.loaded = Some(image);
        Ok(())
    }

    /// Ends recording; the image of everything recorded when some method did not come from the
    /// loaded image, else `None`.
    pub fn take_image(&mut self) -> Option<Vec<u8>> {
        let items = self.image.recorded.take()?;
        if !std::mem::take(&mut self.image.stale) {
            return None;
        }
        Some(Image::write(self, &items))
    }

    pub(crate) fn image_wanted(&self) -> bool {
        self.image.loaded.is_some() || self.image.recorded.is_some()
    }

    pub(crate) fn image_item(&mut self, method: MethodId, args: &GenericArgs) -> Option<Item> {
        let mut image = self.image.loaded.take()?;
        let item = image.find(self, method, args);
        self.image.loaded = Some(image);
        item
    }

    pub(crate) fn image_record(&mut self, item: Item, loaded: bool) {
        if let Some(items) = &mut self.image.recorded {
            items.push(item);
            self.image.stale |= !loaded;
        }
    }
}
