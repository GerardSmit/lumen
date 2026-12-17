//! Turning a translated prototype into an [`Item`] and back.
//!
//! The prototype goes through the shared encoding of `lumen_vm::bytecode::image`. This module's
//! codec leaves the constants out (they are `Const`s, rebuilt from the item) and writes the
//! exception tables and the lookup constants as the language data. The aux words of the
//! extension ops that name a type, method or field are listed as relocations, and written again
//! with this process's numbers when the item is decoded.

use std::rc::Rc;

use lumen_common::aot::wire::{Reader, Writer};
use lumen_vm::bytecode::image::{self, ImageCodec};
use lumen_vm::bytecode::Proto;

use super::{Code, Item, Reloc, Target};
use crate::delegates::LDFTN_METHOD;
use crate::exceptions::{EhClause, EhKind, EhRegion, EhTables};
use crate::extops;
use crate::generics::GenericArgs;
use crate::runtime::Runtime;
use crate::translate::{CilProto, Const, NEEDS_EXACT};
use crate::types::{FieldId, MethodId, TypeId};
use crate::value::{Value, W};

// v5 records normalized stack joins, direct normal exits from finally
// handlers and verified RVA lengths. Older translations must be rebuilt.
const CODEC_VERSION: u64 = 5;

pub(super) fn fingerprint() -> u64 {
    image::fingerprint::<Runtime>(&Enc { consts: &[], catches: Vec::new() })
}

const CLAUSE_CATCH: u8 = 0;
const CLAUSE_FINALLY: u8 = 1;
const CLAUSE_FAULT: u8 = 2;

struct Enc<'a> {
    consts: &'a [Const],
    catches: Vec<TypeId>,
}

impl ImageCodec<Runtime> for Enc<'_> {
    fn version(&self) -> u64 {
        CODEC_VERSION
    }

    // One byte per constant keeps the reader's count check (`Reader::count`) satisfied.
    fn encode_const(&mut self, w: &mut Writer, _v: &Value) -> Result<(), String> {
        w.u8(0);
        Ok(())
    }

    fn decode_const(&mut self, _r: &mut Reader<'_>) -> Result<Value, String> {
        Err("not a decoder".into())
    }

    fn encode_data(&mut self, w: &mut Writer, d: &CilProto) -> Result<(), String> {
        w.usize(d.eh.regions.len());
        for r in &d.eh.regions {
            w.usize(r.stub_pc);
            w.u8(r.exc_reg);
            w.u8(r.stack_reg);
            w.usize(r.clauses.len());
            for c in &r.clauses {
                match &c.kind {
                    EhKind::Catch(t) => {
                        w.u8(CLAUSE_CATCH);
                        self.catches.push(*t);
                    }
                    EhKind::Finally => w.u8(CLAUSE_FINALLY),
                    EhKind::Fault => w.u8(CLAUSE_FAULT),
                    EhKind::Filter { .. } => return Err("filter clause".into()),
                }
                w.usize(c.entry_pc);
                w.usize(c.finally);
                w.u8(c.cont_reg);
            }
        }
        w.usize(d.eh.conts.len());
        for c in &d.eh.conts {
            w.usize(c.len());
            for &pc in c {
                w.usize(pc);
            }
        }
        w.usize(d.lookups.len());
        for &(k, idx) in &d.lookups {
            match self.consts.get(k as usize) {
                Some(Const::Lookup(i)) if *i == idx => {}
                _ => return Err("lookup constant mismatch".into()),
            }
            w.uv(k as u64);
        }
        Ok(())
    }

    fn decode_data(&mut self, _r: &mut Reader<'_>) -> Result<CilProto, String> {
        Err("not a decoder".into())
    }
}

struct Dec<'a> {
    rt: &'a mut Runtime,
    code: &'a Code,
    method: MethodId,
    next_const: usize,
    next_catch: usize,
}

impl ImageCodec<Runtime> for Dec<'_> {
    fn version(&self) -> u64 {
        CODEC_VERSION
    }

    fn encode_const(&mut self, _w: &mut Writer, _v: &Value) -> Result<(), String> {
        Err("not an encoder".into())
    }

    fn decode_const(&mut self, r: &mut Reader<'_>) -> Result<Value, String> {
        if r.u8()? != 0 {
            return Err("bad constant".into());
        }
        let c = self.code.consts.get(self.next_const).ok_or("the prototype has more constants than the item")?;
        self.next_const += 1;
        Ok(match c {
            Const::Null => Value::Null,
            Const::I4(x) => Value::I4(W(*x)),
            Const::I8(x) => Value::I8(*x),
            Const::NInt(x) => Value::NInt(*x),
            Const::Ptr(x) => Value::Ptr(*x),
            Const::R4(b) => Value::R4(W(f32::from_bits(*b))),
            Const::R8(b) => Value::R8(f64::from_bits(*b)),
            Const::Handle(h) => self.rt.handle_object(*h).map_err(|_| "runtime handle is unavailable".to_string())?,
            Const::TypeId(t) => Value::i4(t.0 as i32),
            Const::Method(m) => self.rt.method_value(*m),
            Const::Body(m) => self.rt.body_value(*m),
            Const::Icall(k) => self.rt.icall_value(k).ok_or_else(|| format!("missing internal call {k}"))?,
            Const::Data { addr, .. } => Value::Ptr(*addr),
            Const::Lookup(idx) => Value::Ptr(*idx as usize),
            #[cfg(feature = "interop")]
            Const::Entry(_) => return Err("unmanaged entry constant".into()),
        })
    }

    fn encode_data(&mut self, _w: &mut Writer, _d: &CilProto) -> Result<(), String> {
        Err("not an encoder".into())
    }

    fn decode_data(&mut self, r: &mut Reader<'_>) -> Result<CilProto, String> {
        let n = r.count()?;
        let mut regions = Vec::with_capacity(n);
        for _ in 0..n {
            let stub_pc = r.usize()?;
            let exc_reg = r.u8()?;
            let stack_reg = r.u8()?;
            let nc = r.count()?;
            let mut clauses = Vec::with_capacity(nc);
            for _ in 0..nc {
                let kind = match r.u8()? {
                    CLAUSE_CATCH => {
                        let t = *self.code.catches.get(self.next_catch).ok_or("more catch clauses than the item has types")?;
                        self.next_catch += 1;
                        EhKind::Catch(t)
                    }
                    CLAUSE_FINALLY => EhKind::Finally,
                    CLAUSE_FAULT => EhKind::Fault,
                    _ => return Err("bad clause kind".into()),
                };
                clauses.push(EhClause { kind, entry_pc: r.usize()?, finally: r.usize()?, cont_reg: r.u8()? });
            }
            regions.push(EhRegion { stub_pc, exc_reg, stack_reg, clauses });
        }
        let n = r.count()?;
        let mut conts = Vec::with_capacity(n);
        for _ in 0..n {
            let m = r.count()?;
            let mut pcs = Vec::with_capacity(m);
            for _ in 0..m {
                pcs.push(r.usize()?);
            }
            conts.push(pcs);
        }
        let n = r.count()?;
        let mut lookups = Vec::with_capacity(n);
        for _ in 0..n {
            let k = r.u32()?;
            match self.code.consts.get(k as usize) {
                Some(Const::Lookup(idx)) => lookups.push((k, *idx)),
                _ => return Err("lookup constant mismatch".into()),
            }
        }
        Ok(CilProto { method: self.method, lookups, eh: EhTables { regions, conts, ..EhTables::default() } })
    }

    fn link(&mut self, code: &mut [u32]) -> Result<(), String> {
        for r in &self.code.relocs {
            let number = match r.target {
                Target::Type(t) => t.0,
                Target::Method(m) => m.0,
                Target::Field(f) => f.0,
                Target::Lookup(l) => self.rt.ts.generics.lookup_index(l),
                Target::Literal(key) => self.rt.bind_literal(key)?,
            };
            let word = code.get_mut(r.pc as usize).ok_or("relocation outside the code")?;
            *word = number | r.flags;
        }
        Ok(())
    }
}

/// The prototype of `p` as an item, or `None` when the image cannot express it.
pub(super) fn from_proto(rt: &Runtime, method: MethodId, args: &GenericArgs, p: &Proto<Runtime>, consts: &[(u32, Const)]) -> Option<Item> {
    if !p.protos.is_empty() {
        return None;
    }
    let mut table: Vec<Option<Const>> = vec![None; p.consts.len()];
    for (k, c) in consts {
        #[cfg(feature = "interop")]
        if matches!(c, Const::Entry(_)) {
            return None;
        }
        if matches!(c, Const::Ptr(1..)) {
            return None;
        }
        let slot = table.get_mut(*k as usize)?;
        if slot.is_some() {
            return None;
        }
        *slot = Some(c.clone());
    }
    let table: Vec<Const> = table.into_iter().collect::<Option<_>>()?;
    let relocs = relocs(rt, p)?;
    let mut enc = Enc { consts: &table, catches: Vec::new() };
    let body = image::encode::<Runtime>(p, &mut enc).ok()?;
    let catches = enc.catches;
    Some(Item { method, args: args.clone(), code: Some(Code { body: Rc::from(body), consts: table, relocs, catches }) })
}

fn relocs(rt: &Runtime, p: &Proto<Runtime>) -> Option<Vec<Reloc>> {
    use extops::*;
    let mut out = Vec::new();
    for (pc, i) in p.insns() {
        if !i.is_ext() {
            continue;
        }
        let aux = i.aux;
        let (target, flags) = match i.opcode() {
            NEWOBJ | CASTCLASS | ISINST | NEWARR | NEWMDARR | BOX | UNBOX | BOXV | UNBOXV | RETV | TAKE | ISTYPE | NEWDELEGATE => (Target::Type(TypeId(aux)), 0),
            MKREFANY | REFANYVAL | ARRAY_REF => (Target::Type(TypeId(aux)), 0),
            REFANYTYPE | PIN | TAIL_PINS => continue,
            COPY | ZERO => {
                if aux & BLOCK != 0 {
                    continue;
                }
                let f = aux & ELEMS;
                (Target::Type(TypeId(aux & !f)), f)
            }
            FRAME => {
                let f = aux & FRAME_HEAP;
                (Target::Type(TypeId(aux & !f)), f)
            }
            FRAME_END => {
                let f = aux & FRAME_TRIM;
                (Target::Type(TypeId(aux & !f)), f)
            }
            LDSTR => (Target::Literal(rt.literal_key(aux)?), 0),
            LDSFLD | STSFLD | LDSFLDA | INITARR => (Target::Field(FieldId(aux)), 0),
            LDVIRT | LDVIRTFTN => (Target::Method(MethodId(aux)), 0),
            LDFTN if i.b() == LDFTN_METHOD as usize => (Target::Method(MethodId(aux)), 0),
            LDFTN => return None,
            crate::generics::GVMTARGET => match i.c() {
                0 => (Target::Method(MethodId(aux)), 0),
                1 => (Target::Lookup(*rt.ts.generics.lookups.get(aux as usize)?), 0),
                _ => return None,
            },
            ARITH | CONV | CMP | LDFLD | STFLD | ADDR | LEA | LDELEM | STELEM | MDELEM | LDELEMA | LDIND | STIND | LOCALLOC | EH_ENTER | ENDFINALLY | ENDFILTER => continue,
            crate::generics::GLOOKUP | crate::generics::GLDSFLD | crate::generics::GSTSFLD => continue,
            THROW | RETHROW | NULLCHK | LDLEN | XFER | ADOPT => continue,
            FNPTR if aux == 0 => continue,
            _ => return None,
        };
        if i.len != 2 {
            return None;
        }
        out.push(Reloc { pc: pc as u32 + 1, target, flags });
    }
    Some(out)
}

impl Runtime {
    /// The translation of `method` in `args` from the loaded image: the prototype, or the
    /// `NEEDS_EXACT` failure the image recorded. `None` when the image has nothing usable.
    pub(crate) fn translated(&mut self, method: MethodId, args: &GenericArgs) -> Option<Result<Proto<Runtime>, String>> {
        let item = self.image_item(method, args)?;
        if item.code.is_none() {
            self.image_record(item, true);
            return Some(Err(format!("recorded as unsupported in a shared instantiation: {NEEDS_EXACT}")));
        }
        match to_proto(self, method, item.code.as_ref()?) {
            Ok(p) => {
                self.image_record(item, true);
                Some(Ok(p))
            }
            Err(_) => None,
        }
    }

    /// Keep a fresh translation for the image: `consts` names the prototype's constants by index.
    pub(crate) fn record_translation(&mut self, method: MethodId, args: &GenericArgs, result: &Result<Proto<Runtime>, String>, consts: &[(u32, Const)]) {
        let item = match result {
            Ok(p) => match from_proto(self, method, args, p, consts) {
                Some(item) => item,
                None => return,
            },
            Err(e) if e.contains(NEEDS_EXACT) => Item { method, args: args.clone(), code: None },
            Err(_) => return,
        };
        self.image_record(item, false);
    }
}

/// The prototype of an item. Its parameter guards and native request are part of the encoding
/// (they are set from the method alone before an item is made), so nothing prepares it again.
pub(super) fn to_proto(rt: &mut Runtime, method: MethodId, code: &Code) -> Result<Proto<Runtime>, String> {
    let mut dec = Dec { rt, code, method, next_const: 0, next_catch: 0 };
    let p = image::decode::<Runtime>(&code.body, &mut dec)?;
    if dec.next_const != code.consts.len() || dec.next_catch != code.catches.len() {
        return Err("the item's constants or catch types do not match its prototype".into());
    }
    Rc::into_inner(p).ok_or_else(|| "decoded prototype is shared".to_string())
}
