//! GDScript bytecode images (AOT-BC): every script a compile loaded, as their class graphs (the
//! classes, their methods' prototypes through the shared image codec, constants, statics,
//! signals and inner classes) plus the entry script's path.
//!
//! Objects are numbered as the encoder meets them. An image lists each object's kind first
//! (script classes, native classes by name, functions, arrays, dictionaries, packed arrays), so
//! the decoder allocates them all before it fills any in: classes and their methods refer to
//! each other.

use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;

use lumen_common::aot::vm_image::{self, Image};
use lumen_common::aot::wire::{Reader, Writer};
use lumen_common::aot::{version_bytes, Language};
use lumen_vm::bytecode::image::{self, Decode, Encode};
use lumen_vm::bytecode::Closure;
use lumen_vm::heap::Gc;

use crate::class::{class_ref, ClassObj, FieldInfo, MethodInfo, StaticVar};
use crate::compile::GdProto;
use crate::ir::bytecode::{serial, skip_serials, CLASS_GLOBAL};
use crate::obj::{alloc, ArrayObj, GdFn, Obj, ObjKind, PackedData, PackedObj};
use crate::runtime::Runtime;
use crate::types::TypeSpec;
use crate::value::Value;

const S_SCRIPT: u8 = 0;
const S_NATIVE_CLASS: u8 = 1;
const S_FUNC: u8 = 2;
const S_COFUNC: u8 = 3;
const S_ARRAY: u8 = 4;
const S_DICT: u8 = 5;
const S_PACKED: u8 = 6;

const V_NIL: u8 = 0;
const V_FALSE: u8 = 1;
const V_TRUE: u8 = 2;
const V_INT: u8 = 3;
const V_FLOAT: u8 = 4;
const V_STR: u8 = 5;
const V_NAME: u8 = 6;
const V_PATH: u8 = 7;
const V_OBJ: u8 = 8;
const V_HOST: u8 = 9;

pub(crate) const CODEC_VERSION: u64 = 0x4744_5343_0003;

fn ptr(g: &Gc<Obj>) -> usize {
    &**g as *const _ as *const u8 as usize
}

/// Assigns object numbers while encoding.
struct Enc {
    ids: HashMap<usize, u32>,
    objs: Vec<Gc<Obj>>,
}

impl Enc {
    fn id(&mut self, g: &Gc<Obj>) -> u32 {
        let k = ptr(g);
        if let Some(&i) = self.ids.get(&k) {
            return i;
        }
        let i = self.objs.len() as u32;
        self.ids.insert(k, i);
        self.objs.push(g.clone());
        i
    }

    fn value(&mut self, w: &mut Writer, v: &Value) -> Result<(), String> {
        match v {
            Value::Nil => w.u8(V_NIL),
            Value::Bool(false) => w.u8(V_FALSE),
            Value::Bool(true) => w.u8(V_TRUE),
            Value::Int(i) => {
                w.u8(V_INT);
                w.iv(*i);
            }
            Value::Float(f) => {
                w.u8(V_FLOAT);
                w.f64(*f);
            }
            Value::Str(s) => {
                w.u8(V_STR);
                w.str(s.as_str());
            }
            Value::StrName(s) => {
                w.u8(V_NAME);
                w.str(s.as_str());
            }
            Value::NodePath(s) => {
                w.u8(V_PATH);
                w.str(s.as_str());
            }
            Value::Array(g) | Value::Dict(g) | Value::Packed(g) | Value::Class(g) | Value::Func(g) => {
                w.u8(V_OBJ);
                let i = self.id(g);
                w.uv(i as u64);
            }
            Value::Host(g) => {
                let o = g.borrow();
                let ObjKind::Host(h) = &o.kind else { return Err("bad host value".into()) };
                let bytes = host_bytes(&*h.data);
                w.u8(V_HOST);
                let i = self.id(&h.class);
                w.uv(i as u64);
                w.bytes(bytes);
            }
            _ => return Err(format!("a constant of type {} has no image encoding", crate::ops::type_name(v))),
        }
        Ok(())
    }

    fn shell(&self, g: &Gc<Obj>) -> Result<(u8, Option<Rc<str>>), String> {
        Ok(match &g.borrow().kind {
            ObjKind::Class(c) if c.is_script => (S_SCRIPT, None),
            ObjKind::Class(c) => (S_NATIVE_CLASS, Some(c.name.clone())),
            ObjKind::Closure(_) => (S_FUNC, None),
            ObjKind::CoClosure(_) => (S_COFUNC, None),
            ObjKind::Array(_) => (S_ARRAY, None),
            ObjKind::Dict(_) => (S_DICT, None),
            ObjKind::Packed(_) => (S_PACKED, None),
            _ => return Err("an object of this kind has no image encoding".into()),
        })
    }

    fn body(&mut self, w: &mut Writer, g: &Gc<Obj>) -> Result<(), String> {
        let o = g.borrow();
        match &o.kind {
            ObjKind::Class(c) if c.is_script => {
                drop(o);
                // SAFETY: classes are not mutably borrowed once built.
                let c = unsafe { class_ref(g) };
                self.class(w, c)?;
            }
            ObjKind::Class(_) => {}
            ObjKind::Closure(f) | ObjKind::CoClosure(f) => {
                let bytes = image::encode(&f.cl.proto, self)?;
                w.bytes(&bytes);
                w.usize(f.cl.upvals.len());
                for u in f.cl.upvals.iter() {
                    self.value(w, u)?;
                }
            }
            ObjKind::Array(a) => {
                write_opt_type(self, w, a.elem.as_ref());
                w.bool(a.read_only);
                w.usize(a.items.len());
                for v in &a.items {
                    self.value(w, v)?;
                }
            }
            ObjKind::Dict(d) => {
                write_opt_type(self, w, d.key.as_ref());
                write_opt_type(self, w, d.val.as_ref());
                w.bool(d.read_only);
                w.usize(d.map.len());
                for e in d.map.iter() {
                    self.value(w, &e.key)?;
                    self.value(w, &e.val)?;
                }
            }
            ObjKind::Packed(p) => {
                if !write_packed(w, &p.data) {
                    return Err("packed arrays of host values have no image encoding".into());
                }
            }
            _ => return Err("an object of this kind has no image encoding".into()),
        }
        Ok(())
    }

    fn class(&mut self, w: &mut Writer, c: &ClassObj) -> Result<(), String> {
        if c.host.is_some() {
            return Err("a script class with a host value class has no image encoding".into());
        }
        write_class(self, w, c)?;
        // A script class's natives are its native base's.
        let base_natives = c.base.as_ref().map(|b| unsafe { class_ref(b) }.natives.len()).unwrap_or(0);
        if c.natives.len() != base_natives {
            return Err(format!("class {}: natives differ from its base", c.name));
        }
        Ok(())
    }
}

impl ClassWriter for Enc {
    fn constant(&mut self, w: &mut Writer, v: &Value) -> Result<(), String> {
        self.value(w, v)
    }

    fn class_object(&mut self, w: &mut Writer, g: &Gc<Obj>) {
        let i = self.id(g);
        w.uv(i as u64);
    }

    fn method(&mut self, w: &mut Writer, m: &Rc<MethodInfo>) -> Result<(), String> {
        write_method(self, w, m)
    }
}

/// How what a class, a type and a function's data refer to is written.
pub(crate) trait ClassWriter {
    fn constant(&mut self, w: &mut Writer, v: &Value) -> Result<(), String>;
    fn class_object(&mut self, w: &mut Writer, g: &Gc<Obj>);
    fn method(&mut self, w: &mut Writer, m: &Rc<MethodInfo>) -> Result<(), String>;
}

/// The reader of what a [`ClassWriter`] wrote.
pub(crate) trait ClassReader {
    fn constant(&mut self, r: &mut Reader<'_>) -> Result<Value, String>;
    fn class_object(&mut self, r: &mut Reader<'_>) -> Result<Gc<Obj>, String>;
    fn method(&mut self, r: &mut Reader<'_>) -> Result<Rc<MethodInfo>, String>;
}

/// How deep the types of elements can be in others.
const MOST_TYPES: usize = 64;

pub(crate) fn write_type<C: ClassWriter + ?Sized>(c: &mut C, w: &mut Writer, t: &TypeSpec) {
    match t {
        TypeSpec::Variant => w.u8(0),
        TypeSpec::Void => w.u8(1),
        TypeSpec::Nil => w.u8(2),
        TypeSpec::Builtin(id) => {
            w.u8(3);
            w.iv(*id);
        }
        TypeSpec::Array(e) => {
            w.u8(4);
            write_type(c, w, e);
        }
        TypeSpec::Dict(k, v) => {
            w.u8(5);
            write_type(c, w, k);
            write_type(c, w, v);
        }
        TypeSpec::Object(g) => {
            w.u8(6);
            c.class_object(w, g);
        }
        TypeSpec::Enum(n) => {
            w.u8(7);
            w.str(n);
        }
        TypeSpec::Meta(g) => {
            w.u8(8);
            c.class_object(w, g);
        }
    }
}

pub(crate) fn read_type<C: ClassReader + ?Sized>(c: &mut C, r: &mut Reader<'_>) -> Result<TypeSpec, String> {
    read_nested_type(c, r, 0)
}

fn read_nested_type<C: ClassReader + ?Sized>(c: &mut C, r: &mut Reader<'_>, depth: usize) -> Result<TypeSpec, String> {
    if depth > MOST_TYPES {
        return Err("types nest too deeply".into());
    }
    Ok(match r.u8()? {
        0 => TypeSpec::Variant,
        1 => TypeSpec::Void,
        2 => TypeSpec::Nil,
        3 => TypeSpec::Builtin(r.iv()?),
        4 => TypeSpec::Array(Rc::new(read_nested_type(c, r, depth + 1)?)),
        5 => {
            let key = Rc::new(read_nested_type(c, r, depth + 1)?);
            TypeSpec::Dict(key, Rc::new(read_nested_type(c, r, depth + 1)?))
        }
        6 => TypeSpec::Object(c.class_object(r)?),
        7 => TypeSpec::Enum(r.str()?.into()),
        8 => TypeSpec::Meta(c.class_object(r)?),
        _ => return Err("unknown type kind".into()),
    })
}

pub(crate) fn write_opt_type<C: ClassWriter + ?Sized>(c: &mut C, w: &mut Writer, t: Option<&Rc<TypeSpec>>) {
    w.bool(t.is_some());
    if let Some(t) = t {
        write_type(c, w, t);
    }
}

pub(crate) fn read_opt_type<C: ClassReader + ?Sized>(c: &mut C, r: &mut Reader<'_>) -> Result<Option<Rc<TypeSpec>>, String> {
    Ok(if r.bool()? { Some(Rc::new(read_type(c, r)?)) } else { None })
}

fn write_opt_class<C: ClassWriter + ?Sized>(c: &mut C, w: &mut Writer, g: Option<&Gc<Obj>>) {
    w.bool(g.is_some());
    if let Some(g) = g {
        c.class_object(w, g);
    }
}

fn read_opt_class<C: ClassReader + ?Sized>(c: &mut C, r: &mut Reader<'_>) -> Result<Option<Gc<Obj>>, String> {
    Ok(if r.bool()? { Some(c.class_object(r)?) } else { None })
}

fn opt_str(w: &mut Writer, s: Option<&str>) {
    w.bool(s.is_some());
    if let Some(s) = s {
        w.str(s);
    }
}

fn read_opt_str(r: &mut Reader<'_>) -> Result<Option<Rc<str>>, String> {
    Ok(if r.bool()? { Some(r.str()?.into()) } else { None })
}

fn sorted<T>(m: &HashMap<Rc<str>, T>) -> Vec<(&Rc<str>, &T)> {
    let mut v: Vec<_> = m.iter().collect();
    v.sort_by(|a, b| a.0.cmp(b.0));
    v
}

/// What a script class holds, but for its native methods.
pub(crate) fn write_class<C: ClassWriter + ?Sized>(out: &mut C, w: &mut Writer, c: &ClassObj) -> Result<(), String> {
    w.str(&c.name);
    opt_str(w, c.global_name.as_deref());
    w.str(&c.path);
    write_opt_class(out, w, c.base.as_ref());
    w.str(&c.native);
    w.bool(c.ref_counted);
    w.bool(c.is_abstract);
    w.bool(c.is_tool);
    w.bool(c.instantiable);
    w.usize(c.fields.len());
    for f in &c.fields {
        w.str(&f.name);
        write_type(out, w, &f.ty);
        opt_str(w, f.setter.as_deref());
        opt_str(w, f.getter.as_deref());
    }
    let fm = sorted(&c.field_map);
    w.usize(fm.len());
    for (k, &i) in fm {
        w.str(k);
        w.uv(i as u64);
    }
    let methods = sorted(&c.methods);
    w.usize(methods.len());
    for (k, m) in methods {
        w.str(k);
        out.method(w, m)?;
    }
    w.usize(c.statics.len());
    for s in &c.statics {
        w.str(&s.name);
        write_type(out, w, &s.ty);
        out.constant(w, &s.value)?;
        opt_str(w, s.setter.as_deref());
        opt_str(w, s.getter.as_deref());
    }
    let consts = sorted(&c.constants);
    w.usize(consts.len());
    for (k, v) in consts {
        w.str(k);
        out.constant(w, v)?;
    }
    let signals = sorted(&c.signals);
    w.usize(signals.len());
    for (k, ps) in signals {
        w.str(k);
        w.usize(ps.len());
        ps.iter().for_each(|p| w.str(p));
    }
    w.bool(c.init.is_some());
    if let Some(v) = &c.init {
        out.constant(w, v)?;
    }
    write_opt_class(out, w, c.outer.as_ref());
    w.usize(c.inner.len());
    for i in &c.inner {
        out.class_object(w, i);
    }
    Ok(())
}

/// Read what [`write_class`] wrote. Its native methods are those of its base.
pub(crate) fn read_class<C: ClassReader + ?Sized>(from: &mut C, r: &mut Reader<'_>) -> Result<ClassObj, String> {
    let name: Rc<str> = r.str()?.into();
    let global_name = read_opt_str(r)?;
    let path: Rc<str> = r.str()?.into();
    let base = read_opt_class(from, r)?;
    let mut c = ClassObj::native(&name, base.clone());
    c.name = name;
    c.global_name = global_name;
    c.path = path;
    c.is_script = true;
    c.native = r.str()?.into();
    c.ref_counted = r.bool()?;
    c.is_abstract = r.bool()?;
    c.is_tool = r.bool()?;
    c.instantiable = r.bool()?;
    for _ in 0..r.count()? {
        let name = r.str()?.into();
        let ty = read_type(from, r)?;
        c.fields.push(FieldInfo { name, ty, setter: read_opt_str(r)?, getter: read_opt_str(r)? });
    }
    c.field_map = (0..r.count()?).map(|_| Ok((r.str()?.into(), r.u32()?))).collect::<Result<_, String>>()?;
    let mut methods = HashMap::new();
    for _ in 0..r.count()? {
        let k: Rc<str> = r.str()?.into();
        methods.insert(k, from.method(r)?);
    }
    c.methods = methods;
    for _ in 0..r.count()? {
        let name = r.str()?.into();
        let ty = read_type(from, r)?;
        let value = from.constant(r)?;
        c.statics.push(StaticVar { name, ty, value, setter: read_opt_str(r)?, getter: read_opt_str(r)? });
    }
    for _ in 0..r.count()? {
        let k: Rc<str> = r.str()?.into();
        c.constants.insert(k, from.constant(r)?);
    }
    c.signals = (0..r.count()?)
        .map(|_| {
            let k: Rc<str> = r.str()?.into();
            let ps = (0..r.count()?).map(|_| r.str().map(Into::into)).collect::<Result<Vec<_>, _>>()?;
            Ok((k, ps))
        })
        .collect::<Result<_, String>>()?;
    c.init = if r.bool()? { Some(from.constant(r)?) } else { None };
    c.outer = read_opt_class(from, r)?;
    for _ in 0..r.count()? {
        c.inner.push(from.class_object(r)?);
    }
    Ok(c)
}

pub(crate) fn write_method<C: ClassWriter + ?Sized>(c: &mut C, w: &mut Writer, m: &MethodInfo) -> Result<(), String> {
    w.str(&m.name);
    c.constant(w, &m.func)?;
    w.bool(m.is_static);
    w.usize(m.params.len());
    for p in &m.params {
        write_type(c, w, p);
    }
    w.usize(m.param_names.len());
    m.param_names.iter().for_each(|p| w.str(p));
    w.uv(m.required as u64);
    w.bool(m.rest);
    write_type(c, w, &m.ret);
    w.bool(m.is_coroutine);
    w.bool(m.is_abstract);
    w.bool(m.script);
    Ok(())
}

pub(crate) fn read_method<C: ClassReader + ?Sized>(c: &mut C, r: &mut Reader<'_>) -> Result<MethodInfo, String> {
    let name = r.str()?.into();
    let func = c.constant(r)?;
    let is_static = r.bool()?;
    let params = (0..r.count()?).map(|_| read_type(c, r)).collect::<Result<_, _>>()?;
    Ok(MethodInfo {
        name,
        func,
        is_static,
        params,
        param_names: (0..r.count()?).map(|_| r.str().map(Into::into)).collect::<Result<_, _>>()?,
        required: r.u32()?,
        rest: r.bool()?,
        ret: read_type(c, r)?,
        is_coroutine: r.bool()?,
        is_abstract: r.bool()?,
        script: r.bool()?,
    })
}

pub(crate) fn write_proto_data<C: ClassWriter + ?Sized>(c: &mut C, w: &mut Writer, d: &GdProto) {
    w.str(&d.path);
    w.str(&d.func);
    w.usize(d.types.len());
    for t in &d.types {
        write_type(c, w, t);
    }
    w.uv(d.nuser as u64);
    w.uv(d.required as u64);
    w.bool(d.rest);
    w.bool(d.coroutine);
    w.bool(d.is_static);
    write_type(c, w, &d.ret);
    w.usize(d.locals.len());
    for (r, n) in &d.locals {
        w.u8(*r);
        w.str(n);
    }
    match d.catch {
        Some((pc, r)) => {
            w.bool(true);
            w.usize(pc);
            w.u8(r);
        }
        None => w.bool(false),
    }
}

pub(crate) fn read_proto_data<C: ClassReader + ?Sized>(c: &mut C, r: &mut Reader<'_>) -> Result<GdProto, String> {
    Ok(GdProto {
        path: r.str()?.into(),
        func: r.str()?.into(),
        types: (0..r.count()?).map(|_| read_type(c, r)).collect::<Result<_, _>>()?,
        nuser: r.u32()?,
        required: r.u32()?,
        rest: r.bool()?,
        coroutine: r.bool()?,
        is_static: r.bool()?,
        ret: read_type(c, r)?,
        locals: (0..r.count()?).map(|_| Ok((r.u8()?, r.str()?.into()))).collect::<Result<_, String>>()?,
        catch: if r.bool()? { Some((r.usize()?, r.u8()?)) } else { None },
    })
}

/// The bytes of a value of one of the math types, which are `Copy` structs of numbers.
pub(crate) fn host_bytes(data: &dyn std::any::Any) -> &[u8] {
    // SAFETY: the bytes of a live value, of which there are `size_of_val`.
    unsafe { std::slice::from_raw_parts(data as *const dyn std::any::Any as *const u8, std::mem::size_of_val(data)) }
}

/// A value of the math type `class` with the bytes that [`host_bytes`] gave.
pub(crate) fn host_from_bytes(rt: &mut Runtime, class: &Gc<Obj>, bytes: &[u8]) -> Result<Value, String> {
    // SAFETY: classes are not mutably borrowed once built.
    let ctor = unsafe { class_ref(class) }.host.as_ref().and_then(|h| h.ctor.clone()).ok_or("host value without a constructor")?;
    let v = rt.call_fn(&ctor, &[]).map_err(|_| "host value constructor failed")?;
    if let Value::Host(g) = &v {
        if let ObjKind::Host(h) = &mut g.borrow_mut().kind {
            let data: &mut dyn std::any::Any = &mut *h.data;
            if std::mem::size_of_val(data) != bytes.len() {
                return Err("host value layout differs from the image".into());
            }
            // SAFETY: the bytes of a value of this type from this build (the fingerprint), into a
            // value of the same size; any bits are a value of a struct of numbers.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), data as *mut dyn std::any::Any as *mut u8, bytes.len()) };
        }
    }
    Ok(v)
}

/// Write a packed array of numbers or strings. `false`: it holds host values, and nothing was written.
pub(crate) fn write_packed(w: &mut Writer, data: &PackedData) -> bool {
    match data {
        PackedData::Byte(v) => {
            w.u8(0);
            w.bytes(v);
        }
        PackedData::Int32(v) => {
            w.u8(1);
            w.usize(v.len());
            v.iter().for_each(|&x| w.iv(x as i64));
        }
        PackedData::Int64(v) => {
            w.u8(2);
            w.usize(v.len());
            v.iter().for_each(|&x| w.iv(x));
        }
        PackedData::Float32(v) => {
            w.u8(3);
            w.usize(v.len());
            v.iter().for_each(|&x| w.f64(x as f64));
        }
        PackedData::Float64(v) => {
            w.u8(4);
            w.usize(v.len());
            v.iter().for_each(|&x| w.f64(x));
        }
        PackedData::Str(v) => {
            w.u8(5);
            w.usize(v.len());
            v.iter().for_each(|s| w.str(s.as_str()));
        }
        PackedData::Vals(..) => return false,
    }
    true
}

/// Read what [`write_packed`] wrote after its first byte, `kind`.
pub(crate) fn read_packed(r: &mut Reader<'_>, kind: u8) -> Result<PackedData, String> {
    Ok(match kind {
        0 => PackedData::Byte(r.bytes()?.to_vec()),
        1 => PackedData::Int32((0..r.count()?).map(|_| r.iv().map(|x| x as i32)).collect::<Result<_, _>>()?),
        2 => PackedData::Int64((0..r.count()?).map(|_| r.iv()).collect::<Result<_, _>>()?),
        3 => PackedData::Float32((0..r.count()?).map(|_| r.f64().map(|x| x as f32)).collect::<Result<_, _>>()?),
        4 => PackedData::Float64((0..r.count()?).map(|_| r.f64()).collect::<Result<_, _>>()?),
        5 => PackedData::Str((0..r.count()?).map(|_| r.str().map(Into::into)).collect::<Result<_, _>>()?),
        _ => return Err("unknown packed array kind".into()),
    })
}

impl Encode<Runtime> for Enc {
    fn encode_value(&mut self, w: &mut Writer, v: &Value) -> Result<(), String> {
        self.value(w, v)
    }

    fn encode_data(&mut self, w: &mut Writer, d: &GdProto) -> Result<(), String> {
        write_proto_data(self, w, d);
        Ok(())
    }
}

/// Resolves object numbers while decoding.
struct Dec<'a> {
    rt: &'a mut Runtime,
    objs: Vec<Gc<Obj>>,
    kinds: Vec<u8>,
    /// Every prototype decoded, in image order.
    protos: Vec<Rc<lumen_vm::bytecode::Proto<Runtime>>>,
}

impl Dec<'_> {
    fn obj(&self, r: &mut Reader<'_>) -> Result<Gc<Obj>, String> {
        let i = r.usize()?;
        self.objs.get(i).cloned().ok_or_else(|| "object number out of range".into())
    }

    fn value(&mut self, r: &mut Reader<'_>) -> Result<Value, String> {
        Ok(match r.u8()? {
            V_NIL => Value::Nil,
            V_FALSE => Value::Bool(false),
            V_TRUE => Value::Bool(true),
            V_INT => Value::Int(r.iv()?),
            V_FLOAT => Value::Float(r.f64()?),
            V_STR => self.rt.intern(r.str()?),
            V_NAME => Value::name(r.str()?),
            V_PATH => Value::NodePath(r.str()?.into()),
            V_HOST => {
                let class = self.obj(r)?;
                let bytes = r.bytes()?;
                host_from_bytes(self.rt, &class, bytes)?
            }
            V_OBJ => {
                let i = r.usize()?;
                let g = self.objs.get(i).cloned().ok_or("object number out of range")?;
                match self.kinds[i] {
                    S_SCRIPT | S_NATIVE_CLASS => Value::Class(g),
                    S_FUNC | S_COFUNC => Value::Func(g),
                    S_ARRAY => Value::Array(g),
                    S_DICT => Value::Dict(g),
                    _ => Value::Packed(g),
                }
            }
            _ => return Err("unknown value kind".into()),
        })
    }

    fn body(&mut self, r: &mut Reader<'_>, kind: u8, g: &Gc<Obj>) -> Result<(), String> {
        match kind {
            S_SCRIPT => {
                let c = read_class(self, r)?;
                g.borrow_mut().kind = ObjKind::Class(c);
            }
            S_NATIVE_CLASS => {}
            S_FUNC | S_COFUNC => {
                let bytes = r.bytes()?;
                let proto = image::decode(bytes, self)?;
                self.protos.push(proto.clone());
                let upvals = (0..r.count()?).map(|_| self.value(r)).collect::<Result<Vec<_>, _>>()?;
                let f = GdFn { cl: Closure::new(proto, upvals.into()) };
                g.borrow_mut().kind = if kind == S_COFUNC { ObjKind::CoClosure(f) } else { ObjKind::Closure(f) };
            }
            S_ARRAY => {
                let elem = read_opt_type(self, r)?;
                let read_only = r.bool()?;
                let items = (0..r.count()?).map(|_| self.value(r)).collect::<Result<Vec<_>, _>>()?;
                g.borrow_mut().kind = ObjKind::Array(ArrayObj { items, elem, read_only });
            }
            S_DICT => {
                let key = read_opt_type(self, r)?;
                let val = read_opt_type(self, r)?;
                let read_only = r.bool()?;
                let n = r.count()?;
                if let ObjKind::Dict(d) = &mut g.borrow_mut().kind {
                    d.key = key;
                    d.val = val;
                }
                for _ in 0..n {
                    let k = self.value(r)?;
                    let v = self.value(r)?;
                    crate::ops::dict_set(g, k, v);
                }
                if let ObjKind::Dict(d) = &mut g.borrow_mut().kind {
                    d.read_only = read_only;
                }
            }
            S_PACKED => {
                let kind = r.u8()?;
                let data = read_packed(r, kind)?;
                g.borrow_mut().kind = ObjKind::Packed(PackedObj { data });
            }
            _ => return Err("unknown object kind".into()),
        }
        Ok(())
    }
}

impl ClassReader for Dec<'_> {
    fn constant(&mut self, r: &mut Reader<'_>) -> Result<Value, String> {
        self.value(r)
    }

    fn class_object(&mut self, r: &mut Reader<'_>) -> Result<Gc<Obj>, String> {
        self.obj(r)
    }

    fn method(&mut self, r: &mut Reader<'_>) -> Result<Rc<MethodInfo>, String> {
        read_method(self, r).map(Rc::new)
    }
}

impl Decode<Runtime> for Dec<'_> {
    fn decode_value(&mut self, r: &mut Reader<'_>) -> Result<Value, String> {
        self.value(r)
    }

    fn decode_data(&mut self, r: &mut Reader<'_>, _: usize) -> Result<GdProto, String> {
        read_proto_data(self, r)
    }
}

pub fn fingerprint() -> u64 {
    image::fingerprint(CODEC_VERSION)
}

pub fn lumen_version() -> [u8; 16] {
    version_bytes(env!("CARGO_PKG_VERSION"))
}

/// The image of the scripts `rt` loaded, `entry` (a key of `rt.scripts`) last.
pub fn encode(rt: &Runtime, entry: &str) -> Result<Vec<u8>, String> {
    let mut roots: Vec<(&Rc<str>, &Value)> = rt.scripts.iter().filter(|(k, _)| &***k != entry).collect();
    roots.sort_by(|a, b| a.0.cmp(b.0));
    roots.push(rt.scripts.get_key_value(entry).ok_or("the entry script was not loaded")?);
    let mut enc = Enc { ids: HashMap::new(), objs: Vec::new() };
    let mut w = Writer::new();
    w.usize(roots.len());
    for (k, v) in &roots {
        let Value::Class(g) = v else { return Err("a loaded script is not a class".into()) };
        w.str(k);
        let i = enc.id(g);
        w.uv(i as u64);
    }
    let globals: Vec<(&Rc<str>, &Rc<str>)> = {
        let mut v: Vec<_> = rt.global_scripts.iter().filter(|(_, p)| rt.scripts.contains_key(*p)).collect();
        v.sort();
        v
    };
    w.usize(globals.len());
    for (n, p) in globals {
        w.str(n);
        w.str(p);
    }
    let mut classes: Vec<(&str, &Gc<Obj>)> = rt
        .global_map
        .iter()
        .filter(|(name, _)| name.starts_with(CLASS_GLOBAL))
        .filter_map(|(name, &i)| match &rt.globals[i as usize] {
            Value::Class(g) => Some((&**name, g)),
            _ => None,
        })
        .collect();
    classes.sort_by_key(|(name, _)| *name);
    w.uv(serial());
    w.usize(classes.len());
    for (name, g) in classes {
        w.str(name);
        let i = enc.id(g);
        w.uv(i as u64);
    }
    let mut bodies = Vec::new();
    let mut done = 0;
    while done < enc.objs.len() {
        let g = enc.objs[done].clone();
        let mut b = Writer::new();
        enc.body(&mut b, &g)?;
        bodies.push(b.finish());
        done += 1;
    }
    w.usize(enc.objs.len());
    for g in &enc.objs.clone() {
        let (kind, name) = enc.shell(g)?;
        w.u8(kind);
        if let Some(n) = name {
            w.str(&n);
        }
    }
    for b in &bodies {
        w.bytes(b);
    }
    let graph = w.finish();
    vm_image::encode(&Image {
        language: Language::GDScript,
        fingerprint: fingerprint(),
        lumen_version: lumen_version(),
        entry,
        protos: &graph,
        lang: &[],
    })
    .map_err(str::to_owned)
}

/// Load an image's scripts into `rt` (registered as loaded, static initializers run in the
/// order they were compiled). With the JIT enabled, native code from an AOT image is
/// installed before anything runs.
pub fn load(rt: &mut Runtime, bytes: &[u8]) -> Result<Value, String> {
    #[cfg(not(feature = "jit"))]
    let roots = decode(rt, bytes)?.0;
    #[cfg(feature = "jit")]
    let roots = {
        let (bc, native) = match lumen_vm::bytecode::jit::aot::parts(bytes) {
            Ok((Language::GDScript, bc, meta)) => (bc, Some(meta)),
            Ok(_) => return Err("not a GDScript image".into()),
            Err(_) => (bytes, None),
        };
        let (roots, protos) = decode(rt, bc)?;
        if let Some(meta) = native {
            let all: Vec<_> = protos.iter().flat_map(lumen_vm::bytecode::jit::aot::tree).collect();
            lumen_vm::bytecode::jit::aot::install(rt, &all, bytes, meta, lumen_version(), fingerprint());
        }
        roots
    };
    let mut entry = Value::Nil;
    for (path, v) in roots {
        rt.scripts.insert(path, v.clone());
        crate::compile::run_static_init(rt, &v);
        entry = v;
    }
    Ok(entry)
}

/// The root script classes of a bytecode image (by path, in load order) and its prototypes, in
/// image order. Nothing is registered or run but the native class lookups.
#[allow(clippy::type_complexity)]
fn decode(rt: &mut Runtime, bytes: &[u8]) -> Result<(Vec<(Rc<str>, Value)>, Vec<Rc<lumen_vm::bytecode::Proto<Runtime>>>), String> {
    let img = vm_image::parse(bytes)?;
    if img.language != Language::GDScript {
        return Err("not a GDScript bytecode image".into());
    }
    if img.fingerprint != fingerprint() || img.lumen_version != lumen_version() {
        return Err("bytecode image from another Lumen build (recompile it)".into());
    }
    let mut r = Reader::new(img.protos);
    let roots = (0..r.count()?).map(|_| Ok((Rc::<str>::from(r.str()?), r.usize()?))).collect::<Result<Vec<_>, String>>()?;
    for _ in 0..r.count()? {
        let n: Rc<str> = r.str()?.into();
        let p: Rc<str> = r.str()?.into();
        rt.global_scripts.insert(n, p);
    }
    skip_serials(r.uv()?);
    let classes = (0..r.count()?).map(|_| Ok((r.str()?, r.usize()?))).collect::<Result<Vec<_>, String>>()?;
    let n = r.count()?;
    let mut shells = Vec::with_capacity(n);
    for _ in 0..n {
        let kind = r.u8()?;
        let g = match kind {
            S_NATIVE_CLASS => {
                let name = r.str()?;
                rt.class(name).ok_or_else(|| format!("unknown native class {name}"))?
            }
            S_SCRIPT => alloc(ObjKind::Class(ClassObj::native("", None))),
            S_DICT => match crate::ops::new_dict(None, None) {
                Value::Dict(g) => g,
                _ => unreachable!(),
            },
            S_FUNC | S_COFUNC | S_ARRAY | S_PACKED => alloc(ObjKind::Cell(Value::Nil)),
            _ => return Err("unknown object kind".into()),
        };
        shells.push((kind, g));
    }
    let mut dec = Dec {
        rt,
        objs: shells.iter().map(|(_, g)| g.clone()).collect(),
        kinds: shells.iter().map(|(k, _)| *k).collect(),
        protos: Vec::new(),
    };
    for (kind, g) in &shells {
        let body = r.bytes()?;
        let mut br = Reader::new(body);
        dec.body(&mut br, *kind, g)?;
        if !br.is_empty() {
            return Err("trailing bytes in an image object".into());
        }
    }
    if !r.is_empty() {
        return Err("trailing bytes after the class graph".into());
    }
    for (name, i) in classes {
        let class = dec.objs.get(i).cloned().ok_or("class out of range")?;
        dec.rt.set_global(name, Value::Class(class));
    }
    let roots = roots
        .into_iter()
        .map(|(path, i)| Ok((path, Value::Class(dec.objs.get(i).cloned().ok_or("root out of range")?))))
        .collect::<Result<Vec<_>, String>>()?;
    Ok((roots, dec.protos))
}

#[cfg(feature = "jit")]
fn decode_protos(rt: &mut Runtime, path: &Path, bc: &[u8]) -> Result<Vec<Rc<lumen_vm::bytecode::Proto<Runtime>>>, String> {
    crate::cli::setup_project(rt, path.parent().unwrap_or(Path::new("")), &lumen_os::access::Files::host());
    crate::bind::enter(rt);
    let (_, protos) = decode(rt, bc)?;
    Ok(protos.iter().flat_map(lumen_vm::bytecode::jit::aot::tree).collect())
}

/// Compile the script at `path` and every script it loads into a native image (AOT-MC); also
/// the functions left to the interpreter and the JIT. No image when no function compiled.
#[allow(clippy::type_complexity)]
#[cfg(feature = "jit")]
pub fn compile_native(path: &Path) -> Result<(Option<Vec<u8>>, Vec<(String, String)>), String> {
    use lumen_vm::bytecode::jit::aot;
    let bc = compile_file(path)?;
    let mut rt = Runtime::new();
    let a = decode_protos(&mut rt, path, &bc)?;
    let mut twin = Runtime::new();
    let b = decode_protos(&mut twin, path, &bc)?;
    aot::encode(&rt, Language::GDScript, lumen_version(), fingerprint(), &bc, &a, &b)
}

/// Compile the script at `path` and every script it loads into an image.
pub fn compile_file(path: &Path) -> Result<Vec<u8>, String> {
    compile_with_class(path).map(|(image, _)| image)
}

fn compile_with_class(path: &Path) -> Result<(Vec<u8>, Rc<crate::ast::Class>), String> {
    let mut rt = Runtime::new();
    let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
    crate::cli::setup_project(&mut rt, &dir, &lumen_os::access::Files::host());
    crate::bind::enter(&mut rt);
    rt.defer_static_init = true;
    let rel = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let key = crate::compile::normalize_path(&rel);
    let (_, class) = crate::compile::load_uncached(&mut rt, key.as_str().into()).map_err(|e| {
        e.errors.iter().map(|(l, m)| format!("{}:{l}: {m}", path.display())).collect::<Vec<_>>().join("\n")
    })?;
    Ok((encode(&rt, &key)?, class))
}
