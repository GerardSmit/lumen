//! Fields and custom attributes of the types a program names, read from metadata when it is compiled.
use super::calls::Fw;
use super::tx::{display_type, Tx};
use super::Gen;
use crate::generics::GenericArgs;
use crate::metadata::{attribute::Reader, AsmId};
use crate::types::{FieldId, MethodId, Prim, TokenHandle, TypeId};
use cildec::{TableId, Token};
use lumen_vm::aot_abi::dynamic as abi;
use lumen_vm::aot_abi::dynamic::Intrinsic as I;
use lumen_vm::ir::{run, Args, Arith, Compare, Const, FuncId, Label, Narrow, Op, Results};

const FIELDS_GLOBAL: &str = "$fields";
const METHODS_GLOBAL: &str = "$methods";
const ACTIVATORS_GLOBAL: &str = "$activators";
const TYPE_ATTRIBUTES_GLOBAL: &str = "$typeattrs";

#[derive(Clone)]
pub(super) struct Attribute {
    name: String,
    factory: FuncId,
}

pub(super) struct Facts {
    fields: Vec<(String, Vec<Attribute>)>,
    own: Vec<Attribute>,
    activator: Option<FuncId>,
    methods: Option<Vec<MethodFact>>,
}

#[derive(Clone)]
pub(super) struct MethodFact {
    name: String,
    invoke: FuncId,
    function: FuncId,
    is_static: bool,
}

struct Call {
    args: Vec<Const>,
    named: Vec<(String, bool, Const)>,
}

fn primitive(r: &mut Reader<'_>, p: Prim) -> Option<Const> {
    Some(match p {
        Prim::Bool => Const::Int32(i32::from(r.u8()? != 0)),
        Prim::Char | Prim::U2 => Const::Int32(i32::from(r.u16()?)),
        Prim::I1 => Const::Int32(i32::from(r.u8()? as i8)),
        Prim::U1 => Const::Int32(i32::from(r.u8()?)),
        Prim::I2 => Const::Int32(i32::from(r.u16()? as i16)),
        Prim::I4 | Prim::U4 => Const::Int32(r.u32()? as i32),
        Prim::I8 | Prim::U8 => Const::Int(r.u64()? as i64),
        Prim::R4 => Const::Float32(f32::from_bits(r.u32()?)),
        Prim::R8 => Const::Num(f64::from_bits(r.u64()?)),
        Prim::IntPtr | Prim::UIntPtr => return None,
    })
}

fn string(r: &mut Reader<'_>) -> Option<Const> {
    Some(match r.string()? {
        Some(s) => Const::text(s),
        None => Const::Nil,
    })
}

/// A value the blob tags with its own element type code.
fn tagged(r: &mut Reader<'_>, tag: u8) -> Result<Const, String> {
    const PRIMITIVES: [Prim; 12] = [Prim::Bool, Prim::Char, Prim::I1, Prim::U1, Prim::I2, Prim::U2, Prim::I4, Prim::U4, Prim::I8, Prim::U8, Prim::R4, Prim::R8];
    let bad = || "malformed custom attribute".to_string();
    match tag {
        0x02..=0x0d => primitive(r, PRIMITIVES[usize::from(tag) - 2]).ok_or_else(bad),
        0x0e => string(r).ok_or_else(bad),
        0x55 => {
            r.string().flatten().ok_or_else(bad)?;
            primitive(r, Prim::I4).ok_or_else(bad)
        }
        _ => Err(format!("custom attribute argument of kind {tag:#x} is not supported")),
    }
}

impl<'r> Gen<'r> {
    pub(super) fn reflect_facts(&mut self) -> Result<(), String> {
        for t in self.typeofs.clone() {
            if self.facts.contains_key(&t) { continue; }
            let Some(def) = self.rt.ts.ty(t).def else { continue };
            if self.rt.ts.is_framework(def.asm) { continue; }
            let own = self.attributes_of(def.asm, Token::new(TableId::TypeDef, def.rid))?;
            let mut fields = Vec::new();
            for f in self.rt.ts.ty(t).fields.clone() {
                let (name, asm, rid) = {
                    let fd = self.rt.ts.field(f);
                    (fd.name.to_string(), fd.asm, fd.rid)
                };
                if name == "value__" { continue; }
                let attrs = self.attributes_of(asm, Token::new(TableId::Field, rid))?;
                fields.push((name, attrs));
            }
            let activator = self.activator_of(t)?;
            self.facts.insert(t, Facts { fields, own, activator, methods: None });
        }
        if self.reflect_methods {
            for t in self.facts.keys().copied().collect::<Vec<_>>() {
                if self.facts[&t].methods.is_some() { continue; }
                let methods = self.method_facts(t)?;
                if let Some(f) = self.facts.get_mut(&t) { f.methods = Some(methods); }
            }
        }
        Ok(())
    }

    fn method_facts(&mut self, t: TypeId) -> Result<Vec<MethodFact>, String> {
        let mut out = Vec::new();
        for m in self.rt.ts.ty(t).methods.clone() {
            let (name, is_static, params, has_this, returns, skip) = {
                let md = self.rt.ts.method(m);
                let sig = md.sig();
                (md.name.to_string(), md.is_static(), sig.params.len(), sig.has_this, sig.returns_value(), md.is_ctor() || md.is_abstract() || md.imp != crate::types::MethodImpl::Il || sig.generic_arity != 0 || md.name == ".cctor")
            };
            if skip { continue; }
            let function = self.want(m)?;
            let invoke = self.synth(&format!("$invoke#{}", m.0), 2, move |tx| {
                let n = params + usize::from(has_this);
                let w = tx.tmp(n + 1);
                if has_this { tx.copy(w, 0); }
                for i in 0..params {
                    let at = tx.tmp(1);
                    tx.int32(at, i as i32);
                    tx.emit(Op::GetIndex { dst: w + usize::from(has_this) + i, on: 1, key: at });
                }
                tx.direct_call(m, w, n, 0)?;
                if returns { tx.give(w); } else { tx.constant(w, Const::Nil); tx.give(w); }
                Ok(())
            })?;
            out.push(MethodFact { name, invoke, function, is_static });
        }
        Ok(out)
    }

    /// A function making an instance of the class with its parameterless constructor, when it has one.
    fn activator_of(&mut self, t: TypeId) -> Result<Option<FuncId>, String> {
        let kind = self.rt.ts.ty(t).kind;
        if kind != crate::types::TypeKind::Class { return Ok(None); }
        let Some(ctor) = self.rt.ts.method_named(t, ".ctor", 0) else { return Ok(None) };
        if self.rt.ts.method(ctor).is_abstract() || self.rt.ts.method(ctor).is_static() { return Ok(None); }
        let name = format!("$new#{}", t.0);
        let key = self.synth(&name, 0, move |tx| {
            let a0 = tx.tmp(2);
            let fw = tx.fw_of(ctor)?;
            tx.new_object(Some(ctor), &fw, a0, 0, 0)?;
            tx.give(a0);
            Ok(())
        })?;
        Ok(Some(key))
    }

    fn attributes_of(&mut self, asm: AsmId, parent: Token) -> Result<Vec<Attribute>, String> {
        let module = self.rt.ts.universe.get(asm).clone();
        let mut out = Vec::new();
        for (constructor, blob) in module.attribute_blobs(parent) {
            let Some(token) = module.attribute_type(constructor) else { continue };
            let ty = self.rt.ts.type_of_token(asm, token).map_err(|e| e.to_string())?;
            if self.rt.ts.ty(ty).def.map_or(true, |d| self.rt.ts.is_framework(d.asm)) { continue; }
            let handle = self.rt.ts.resolve_handle(asm, constructor, &GenericArgs::default()).map_err(|e| e.to_string())?;
            let TokenHandle::Method(ctor) = handle else { continue };
            let call = self.decode_attribute(ctor, &blob)?;
            let factory = self.attribute_factory(ctor, call)?;
            out.push(Attribute { name: display_type(&self.rt.ts.ty(ty).name), factory });
        }
        Ok(out)
    }

    fn decode_attribute(&mut self, ctor: MethodId, blob: &[u8]) -> Result<Call, String> {
        let bad = || "malformed custom attribute".to_string();
        let (types, _) = self.rt.ts.sig_types(ctor, &[]).ok_or_else(bad)?;
        let mut r = Reader::new(blob).ok_or_else(bad)?;
        let (object, string_type) = (self.rt.ts.known_type("System.Object").map_err(|e| e.to_string())?, self.rt.ts.known_type("System.String").map_err(|e| e.to_string())?);
        let mut args = Vec::new();
        for ty in types {
            let value = if let Some(p) = self.rt.ts.prim_of_type(ty) {
                primitive(&mut r, p).ok_or_else(bad)?
            } else if ty == string_type {
                string(&mut r).ok_or_else(bad)?
            } else if ty == object {
                let tag = r.u8().ok_or_else(bad)?;
                tagged(&mut r, tag)?
            } else {
                return Err(format!("custom attribute argument of type {} is not supported", self.rt.ts.ty(ty).name));
            };
            args.push(value);
        }
        let mut named = Vec::new();
        for _ in 0..r.u16().ok_or_else(bad)? {
            let member = r.named().ok_or_else(bad)?;
            let value = tagged(&mut r, member.tag)?;
            named.push((member.name.to_string(), member.field, value));
        }
        Ok(Call { args, named })
    }

    fn find_field(&mut self, mut owner: TypeId, name: &str) -> Result<FieldId, String> {
        loop {
            for f in self.rt.ts.ty(owner).fields.clone() {
                let fd = self.rt.ts.field(f);
                if &*fd.name == name && !fd.is_static() { return Ok(f); }
            }
            owner = self.rt.ts.base_of(owner).ok_or_else(|| format!("attribute field {name} is missing"))?;
        }
    }

    fn find_setter(&mut self, mut owner: TypeId, name: &str) -> Result<MethodId, String> {
        let setter = format!("set_{name}");
        loop {
            if let Some(m) = self.rt.ts.method_named(owner, &setter, 1) { return Ok(m); }
            owner = self.rt.ts.base_of(owner).ok_or_else(|| format!("attribute property {name} is missing"))?;
        }
    }

    /// A function that makes one instance of the attribute, running its constructor and setting its named arguments.
    fn attribute_factory(&mut self, ctor: MethodId, call: Call) -> Result<FuncId, String> {
        let name = format!("$attr#{}#{}", ctor.0, self.synths.len());
        self.synth(&name, 0, move |tx| {
            let n = call.args.len();
            let a0 = tx.tmp(n.max(2) + 2);
            for (i, c) in call.args.iter().enumerate() { tx.constant(a0 + i, c.clone()); }
            let fw = tx.fw_of(ctor)?;
            tx.new_object(Some(ctor), &fw, a0, n, 0)?;
            let owner = tx.g.rt.ts.method(ctor).owner;
            for (member, is_field, value) in call.named {
                let v = tx.tmp(1);
                tx.constant(v, value);
                if is_field {
                    let f = tx.g.find_field(owner, &member)?;
                    let key = tx.field_name(f);
                    tx.set_field(a0, &key, v);
                } else {
                    let m = tx.g.find_setter(owner, &member)?;
                    tx.copy(a0 + 1, v);
                    tx.direct_call(m, a0, 2, 0)?;
                }
            }
            tx.give(a0);
            Ok(())
        })
    }

    /// A function `(member, filter)` returning the attributes of a field or type, those named `filter` only when it is given.
    fn attribute_collector(&mut self) -> Result<FuncId, String> {
        self.synth("$attrs.collect", 2, |tx| {
            let (attrs, tag, k, f, out, n, i, pair, name, w, p, take, top, done) = (
                tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(3),
                tx.label(), tx.label(), tx.label(),
            );
            let (field, ready) = (tx.label(), tx.label());
            tx.library(tag, I::TagOf, [0]);
            tx.int32(k, (abi::REF + 1 + u32::from(abi::ON_LIST)) as i32);
            tx.compare(f, Compare::Eq, tag, k);
            tx.branch(f, true, field);
            tx.get_global(p, TYPE_ATTRIBUTES_GLOBAL);
            tx.copy(p + 1, 0);
            tx.constant(p + 2, Const::Nil);
            tx.library(attrs, I::MapGet, [p, p + 1, p + 2]);
            tx.jump(ready);
            tx.bind(field);
            tx.element(attrs, 0, 1);
            tx.bind(ready);
            tx.emit(Op::New { dst: out, kind: abi::LIST, items: vec![] });
            tx.name_table(out, Const::text("System.Attribute[]"));
            tx.branch_nil(attrs, true, done);
            tx.emit(Op::Length { dst: n, src: attrs });
            tx.int32(i, 0);
            tx.bind(top);
            tx.compare(f, Compare::Lt, i, n);
            tx.branch(f, false, done);
            tx.emit(Op::GetIndex { dst: pair, on: attrs, key: i });
            tx.branch_nil(1, true, take);
            tx.element(name, pair, 0);
            tx.compare(f, Compare::Eq, name, 1);
            tx.branch(f, false, take);
            tx.jump_next_attribute(i, top);
            tx.bind(take);
            tx.element(w, pair, 1);
            tx.emit(Op::Call { callee: w, receiver: None, args: Args::none(), results: Results::one(w) });
            tx.copy(p, out);
            tx.copy(p + 1, w);
            tx.library(k, I::ListPush, [p, p + 1]);
            tx.jump_next_attribute(i, top);
            tx.bind(done);
            tx.give(out);
            Ok(())
        })
    }
}

impl<'g, 'r> Tx<'g, 'r> {
    fn jump_next_attribute(&mut self, i: usize, top: Label) {
        self.binary(i, Arith::Add, i, Const::Int32(1));
        self.jump(top);
    }

    /// The tables of fields and attributes of the types the program names.
    pub(super) fn emit_reflection(&mut self) -> Result<(), String> {
        let (fields, types, p, makers) = (self.tmp(1), self.tmp(1), self.tmp(3), self.tmp(1));
        self.emit(Op::New { dst: makers, kind: abi::MAP, items: vec![] });
        self.emit(Op::New { dst: fields, kind: abi::MAP, items: vec![] });
        self.emit(Op::New { dst: types, kind: abi::MAP, items: vec![] });
        let facts: Vec<TypeId> = self.g.facts.keys().copied().collect();
        for t in facts {
            let name = display_type(&self.g.rt.ts.ty(t).name);
            let (rows, own) = {
                let facts = &self.g.facts[&t];
                (facts.fields.clone(), facts.own.clone())
            };
            if let Some(key) = self.g.facts[&t].activator {
                self.copy(p, makers);
                self.constant(p + 1, Const::text(&name));
                self.closure(p + 2, key);
                self.library(p, I::MapSet, [p, p + 1, p + 2]);
            }
            let own_list = self.attribute_list(&own);
            self.copy(p, types);
            self.constant(p + 1, Const::text(&name));
            self.copy(p + 2, own_list);
            self.library(p, I::MapSet, [p, p + 1, p + 2]);
            let members = self.tmp(1);
            self.emit(Op::New { dst: members, kind: abi::MAP, items: vec![] });
            for (field, attrs) in &rows {
                let entry = self.tmp(3);
                self.constant(entry, Const::text(field));
                let list = self.attribute_list(attrs);
                self.copy(entry + 1, list);
                self.constant(entry + 2, Const::text(&name));
                let e = self.tmp(1);
                self.emit(Op::New { dst: e, kind: abi::LIST, items: vec![entry, entry + 1, entry + 2] });
                self.copy(p, members);
                self.constant(p + 1, Const::text(field));
                self.copy(p + 2, e);
                self.library(p, I::MapSet, [p, p + 1, p + 2]);
            }
            self.copy(p, fields);
            self.constant(p + 1, Const::text(&name));
            self.copy(p + 2, members);
            self.library(p, I::MapSet, [p, p + 1, p + 2]);
        }
        let methods = self.tmp(1);
        self.emit(Op::New { dst: methods, kind: abi::MAP, items: vec![] });
        for t in self.g.facts.keys().copied().collect::<Vec<_>>() {
            let Some(list) = self.g.facts[&t].methods.clone() else { continue };
            let name = display_type(&self.g.rt.ts.ty(t).name);
            let table = self.tmp(1);
            self.emit(Op::New { dst: table, kind: abi::MAP, items: vec![] });
            for m in list {
                let entry = self.tmp(5);
                self.constant(entry, Const::text(&m.name));
                self.closure(entry + 1, m.invoke);
                self.constant(entry + 2, Const::text(&name));
                self.closure(entry + 3, m.function);
                self.int32(entry + 4, i32::from(m.is_static));
                let e = self.tmp(1);
                self.emit(Op::New { dst: e, kind: abi::LIST, items: vec![entry, entry + 1, entry + 2, entry + 3, entry + 4] });
                self.copy(p, table);
                self.constant(p + 1, Const::text(&m.name));
                self.copy(p + 2, e);
                self.library(p, I::MapSet, [p, p + 1, p + 2]);
            }
            self.copy(p, methods);
            self.constant(p + 1, Const::text(&name));
            self.copy(p + 2, table);
            self.library(p, I::MapSet, [p, p + 1, p + 2]);
        }
        self.set_global(METHODS_GLOBAL, methods);
        self.set_global(ACTIVATORS_GLOBAL, makers);
        self.set_global(FIELDS_GLOBAL, fields);
        self.set_global(TYPE_ATTRIBUTES_GLOBAL, types);
        Ok(())
    }

    fn attribute_list(&mut self, attrs: &[Attribute]) -> usize {
        let items = self.tmp(attrs.len().max(1));
        for (i, a) in attrs.iter().enumerate() {
            let pair = self.tmp(2);
            self.constant(pair, Const::text(&a.name));
            self.closure(pair + 1, a.factory);
            self.emit(Op::New { dst: items + i, kind: abi::LIST, items: vec![pair, pair + 1] });
        }
        let list = self.tmp(1);
        self.emit(Op::New { dst: list, kind: abi::LIST, items: run(items, attrs.len()) });
        list
    }

    /// `GetField`, `GetFields` and the attribute queries on fields and types.
    pub(super) fn reflect_members(&mut self, fw: &Fw, a0: usize, n: usize) -> Result<bool, String> {
        let owner = fw.owner.as_str();
        let on_type = matches!(owner, "System.Type" | "System.RuntimeType" | "System.Reflection.TypeInfo");
        match fw.name.as_str() {
            "GetField" if on_type && fw.has_this => {
                self.g.reflect = true;
                let (row, p, done) = (self.tmp(1), self.tmp(3), self.label());
                self.field_row(row, a0);
                self.constant(a0, Const::Nil);
                self.branch_nil(row, true, done);
                self.copy(p, row);
                self.copy(p + 1, a0 + 1);
                self.constant(p + 2, Const::Nil);
                self.library(a0, I::MapGet, [p, p + 1, p + 2]);
                self.bind(done);
                Ok(true)
            }
            "GetMethod" if on_type && fw.has_this && n >= 2 => {
                self.g.reflect = true;
                self.g.reflect_methods = true;
                let (row, p, done) = (self.tmp(1), self.tmp(3), self.label());
                self.get_global(p, METHODS_GLOBAL);
                self.copy(p + 1, a0);
                self.constant(p + 2, Const::Nil);
                self.library(row, I::MapGet, [p, p + 1, p + 2]);
                self.constant(a0, Const::Nil);
                self.branch_nil(row, true, done);
                self.copy(p, row);
                self.copy(p + 1, a0 + 1);
                self.library(a0, I::MapGet, [p, p + 1, p + 2]);
                self.bind(done);
                Ok(true)
            }
            "Invoke" if matches!(owner, "System.Reflection.MethodBase" | "System.Reflection.MethodInfo" | "System.Reflection.RuntimeMethodInfo") && fw.has_this && n == 3 => {
                self.g.reflect = true;
                self.g.reflect_methods = true;
                let w = self.tmp(3);
                self.element(w, a0, 1);
                self.copy(w + 1, a0 + 1);
                self.copy(w + 2, a0 + 2);
                self.emit(Op::Call { callee: w, receiver: None, args: Args::run(w + 1, 2), results: Results::one(w) });
                self.copy(a0, w);
                Ok(true)
            }
            "CreateDelegate" if owner == "System.Delegate" && !fw.has_this && n >= 2 => {
                self.g.reflect = true;
                self.g.reflect_methods = true;
                let with_target = fw.params.get(1).is_some_and(|p| p == "object");
                let method = if with_target { a0 + 2 } else { a0 + 1 };
                let (function, is_static, p, done) = (self.tmp(1), self.tmp(1), self.tmp(2), self.label());
                self.element(function, method, 3);
                self.element(is_static, method, 4);
                self.copy(a0, function);
                if with_target {
                    self.branch(is_static, true, done);
                    self.copy(p, function);
                    self.copy(p + 1, a0 + 1);
                    self.library(a0, I::Bind, [p, p + 1]);
                }
                self.bind(done);
                Ok(true)
            }
            "GetFields" if on_type && fw.has_this => {
                self.g.reflect = true;
                let (row, done) = (self.tmp(1), self.label());
                self.field_row(row, a0);
                self.emit(Op::New { dst: a0, kind: abi::LIST, items: vec![] });
                self.branch_nil(row, true, done);
                self.library(a0, I::MapValues, [row]);
                self.bind(done);
                Ok(true)
            }
            "GetCustomAttributes" | "GetCustomAttribute" | "IsDefined" if self.attribute_owner(owner) => {
                self.g.reflect = true;
                let collector = self.g.attribute_collector()?;
                let generic = fw.targs.first().copied();
                if let Some(t) = generic {
                    let name = display_type(&self.g.rt.ts.ty(t).name);
                    self.constant(a0 + 1, Const::text(&name));
                } else if fw.params.len() == 1 && fw.name == "GetCustomAttributes" {
                    self.constant(a0 + 1, Const::Nil);
                } else if fw.params.len() < 2 {
                    return Ok(false);
                }
                self.call_key(collector, &[a0, a0 + 1], Some(a0));
                match fw.name.as_str() {
                    "IsDefined" => {
                        let (len, zero) = (self.tmp(1), self.tmp(1));
                        self.emit(Op::Length { dst: len, src: a0 });
                        self.int32(zero, 0);
                        self.compare(a0, Compare::Ne, len, zero);
                        self.convert(a0, a0, abi::INT32, Narrow::Wrap);
                    }
                    "GetCustomAttribute" => {
                        let (len, zero, none, end, f) = (self.tmp(1), self.tmp(1), self.label(), self.label(), self.tmp(1));
                        self.emit(Op::Length { dst: len, src: a0 });
                        self.int32(zero, 0);
                        self.compare(f, Compare::Eq, len, zero);
                        self.branch(f, true, none);
                        self.emit(Op::GetIndex { dst: a0, on: a0, key: zero });
                        self.jump(end);
                        self.bind(none);
                        self.constant(a0, Const::Nil);
                        self.bind(end);
                    }
                    _ => {}
                }
                Ok(true)
            }
            "CreateInstance" if owner == "System.Activator" => {
                self.g.reflect = true;
                if let Some(&t) = fw.targs.first() {
                    let ctor = self.g.rt.ts.method_named(t, ".ctor", 0).ok_or("Activator.CreateInstance needs a parameterless constructor")?;
                    let fwc = self.fw_of(ctor)?;
                    self.new_object(Some(ctor), &fwc, a0, 0, 0)?;
                    return Ok(true);
                }
                if fw.params.len() != 1 { return Ok(false); }
                let (p, maker, fail, end) = (self.tmp(3), self.tmp(1), self.label(), self.label());
                self.get_global(p, ACTIVATORS_GLOBAL);
                self.copy(p + 1, a0);
                self.constant(p + 2, Const::Nil);
                self.library(maker, I::MapGet, [p, p + 1, p + 2]);
                self.branch_nil(maker, true, fail);
                self.copy(a0, maker);
                self.emit(Op::Call { callee: a0, receiver: None, args: Args::none(), results: Results::one(a0) });
                self.jump(end);
                self.bind(fail);
                self.throw_new("System.MissingMethodException", "No parameterless constructor is defined for this type.");
                self.bind(end);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn attribute_owner(&self, owner: &str) -> bool {
        matches!(
            owner,
            "System.Type" | "System.RuntimeType" | "System.Reflection.MemberInfo" | "System.Reflection.FieldInfo" | "System.Reflection.RuntimeFieldInfo"
                | "System.Reflection.ICustomAttributeProvider" | "System.Reflection.CustomAttributeExtensions" | "System.Attribute"
        )
    }

    fn field_row(&mut self, row: usize, ty: usize) {
        let p = self.tmp(3);
        self.get_global(p, FIELDS_GLOBAL);
        self.copy(p + 1, ty);
        self.constant(p + 2, Const::Nil);
        self.library(row, I::MapGet, [p, p + 1, p + 2]);
    }
}
