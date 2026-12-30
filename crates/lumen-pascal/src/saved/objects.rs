//! What is in each kind of object.

use std::any::{Any, TypeId};
use std::rc::Rc;

use lumen_bind::{read_stored, write_stored, Class};
use lumen_common::image::wire::{Reader, Writer};
use lumen_vm::bytecode::image::{Decode, Encode};
use lumen_vm::bytecode::Closure;
use lumen_vm::heap::Gc;

use super::{address, Reading, Saver, T_ARRAY, T_HOST, T_RECORD};
use crate::ast::Pos;
use crate::obj::{payload, ExcObj, HostData, HostObj, Obj, ObjKind, PasFn, RefObj, SetBits};
use crate::ops;
use crate::system::lists::fns::{Object, StringList, Strings};
use crate::system::lists::StringsParts;
use crate::system::streams::fns::{FileStream, MemoryStream, Stream, StringStream};
use crate::value::Value;

const O_ARRAY: u8 = 0;
const O_CLOSURE: u8 = 1;
const O_RECORD: u8 = 2;
const O_SET: u8 = 3;
const O_HOST: u8 = 4;
const O_CELL: u8 = 5;
const O_REF: u8 = 6;
const O_EXC: u8 = 7;

const R_ELEM: u8 = 0;
const R_FIELD: u8 = 1;
const R_GLOBAL: u8 = 2;
const R_GLOBALS: u8 = 3;

const H_OBJECT: u8 = 0;
const H_STRINGS: u8 = 1;
const H_STRING_LIST: u8 = 2;
const H_STREAM: u8 = 3;
const H_MEMORY_STREAM: u8 = 4;
const H_STRING_STREAM: u8 = 5;
const H_FILE_STREAM: u8 = 6;
const H_STORED: u8 = 7;

impl Saver<'_> {
    pub(super) fn write(&mut self, w: &mut Writer, g: &Gc<Obj>) -> Result<(), String> {
        let object = g.try_borrow().map_err(|_| "it is in use")?;
        match &object.kind {
            ObjKind::Array(items) | ObjKind::Record(items) => {
                w.u8(if matches!(object.kind, ObjKind::Array(_)) { O_ARRAY } else { O_RECORD });
                w.usize(items.len());
                items.iter().for_each(|v| self.value(w, v));
            }
            ObjKind::Closure(f) => {
                w.u8(O_CLOSURE);
                self.encode_child(w, &f.cl.proto, 0)?;
                w.usize(f.cl.upvals.len());
                f.cl.upvals.iter().for_each(|v| self.value(w, v));
            }
            ObjKind::Set(bits) => {
                w.u8(O_SET);
                bits.0.iter().for_each(|x| w.u64_le(*x));
            }
            ObjKind::Native(n) => {
                return Err(format!(
                    "it is the function '{}' of the host, which this runtime does not declare and needs `set_permanent`",
                    n.name
                ));
            }
            ObjKind::Host(h) => {
                w.u8(O_HOST);
                self.host(w, h)?;
            }
            ObjKind::Cell(v) => {
                w.u8(O_CELL);
                self.value(w, v);
            }
            ObjKind::Ref(target) => {
                w.u8(O_REF);
                match target {
                    RefObj::Elem(array, i) => {
                        w.u8(R_ELEM);
                        self.value(w, array);
                        w.usize(*i);
                    }
                    RefObj::Field(record, i) => {
                        w.u8(R_FIELD);
                        self.value(w, record);
                        w.usize(*i);
                    }
                    RefObj::Global(slot) => {
                        w.u8(R_GLOBAL);
                        w.uv((*slot).into());
                    }
                    RefObj::Globals => w.u8(R_GLOBALS),
                }
            }
            ObjKind::Exc(e) => {
                w.u8(O_EXC);
                w.u8(e.kind);
                w.str(&e.param);
                w.uv(e.pos.line.into());
                w.uv(e.pos.col.into());
                w.uv(e.pos.file.into());
                w.str(&e.proc);
                w.bool(e.fatal);
            }
        }
        Ok(())
    }

    fn host(&mut self, w: &mut Writer, h: &HostObj) -> Result<(), String> {
        let value = h.data.any();
        if value.is::<Object>() {
            w.u8(H_OBJECT);
        } else if let Some(list) = value.downcast_ref::<StringList>() {
            w.u8(H_STRING_LIST);
            self.strings(w, list.strings().parts());
        } else if let Some(list) = value.downcast_ref::<Strings>() {
            w.u8(H_STRINGS);
            self.strings(w, list.parts());
        } else if let Some(stream) = value.downcast_ref::<StringStream>() {
            w.u8(H_STRING_STREAM);
            write_stream(w, stream.stream())?;
        } else if let Some(stream) = value.downcast_ref::<MemoryStream>() {
            w.u8(H_MEMORY_STREAM);
            write_stream(w, stream.stream())?;
        } else if let Some(stream) = value.downcast_ref::<FileStream>() {
            w.u8(H_FILE_STREAM);
            // A freed one has no file.
            if !matches!(stream.stream().saved(), Ok(None)) {
                return Err("it is a file stream, which needs `set_permanent`".into());
            }
        } else if let Some(stream) = value.downcast_ref::<Stream>() {
            w.u8(H_STREAM);
            write_stream(w, stream)?;
        } else {
            w.u8(H_STORED);
            let written = write_stored(w, value);
            written.ok_or("it is an object of the host, which needs `register_stored` or `set_permanent`")??;
        }
        Ok(())
    }

    fn strings(&mut self, w: &mut Writer, list: StringsParts) {
        for flag in [list.sorted, list.case_sensitive, list.strict] {
            w.bool(flag);
        }
        w.uv(u32::from(list.delimiter).into());
        w.uv(u32::from(list.quote).into());
        w.usize(list.items.len());
        for (text, object) in &list.items {
            w.str(text);
            self.value(w, object);
        }
    }

    /// The way to the object that is written, as a script would write it.
    pub(super) fn way(&self) -> String {
        let Some(now) = self.objects.now() else { return "a value".into() };
        let path = self.objects.path(now);
        let mut way = self.roots.get(&address(path[0])).cloned().unwrap_or_else(|| "a value".into());
        let mut at = 0;
        while at + 1 < path.len() {
            let (parent, child) = (path[at], path[at + 1]);
            at += 1;
            // SAFETY: nothing runs while a state is written.
            let ObjKind::Closure(f) = (unsafe { &payload(parent).kind }) else {
                step(&mut way, parent, child);
                continue;
            };
            let Some(i) = f.cl.upvals.iter().position(|v| v.as_obj().is_some_and(|g| Gc::ptr_eq(g, child))) else { continue };
            match f.cl.proto.debug.upvals.get(i) {
                Some(upval) => way += &format!(" (its variable '{}')", upval.name),
                None => way += " (a variable of it)",
            }
            // A captured variable is a list of the key and the list that holds it.
            let boxed = child.try_borrow().ok().and_then(|b| match &b.kind {
                ObjKind::Array(a) => ops::pair_ref(&Value::Array(child.clone())).map(|_| a[1].clone()),
                _ => None,
            });
            if let (Some(boxed), Some(next)) = (boxed, path.get(at + 1)) {
                if boxed.as_obj().is_some_and(|g| Gc::ptr_eq(g, next)) {
                    at += 2;
                }
            }
        }
        way
    }
}

/// Add to `way` the step from `parent` to `child`, which it refers to.
fn step(way: &mut String, parent: &Gc<Obj>, child: &Gc<Obj>) {
    let is = |v: &Value| v.as_obj().is_some_and(|g| Gc::ptr_eq(g, child));
    // SAFETY: nothing runs while a state is written.
    match unsafe { &payload(parent).kind } {
        ObjKind::Array(a) => {
            if let Some(i) = a.iter().position(is) {
                *way += &format!("[{i}]");
            }
        }
        ObjKind::Record(fields) => {
            if let Some(i) = fields.iter().position(is) {
                *way += &format!(" (field {})", i + 1);
            }
        }
        ObjKind::Ref(_) => *way += " (what it refers to)",
        ObjKind::Host(h) => {
            let value = h.data.any();
            let list = value.downcast_ref::<StringList>().map(StringList::strings).or_else(|| value.downcast_ref());
            if let Some(i) = list.and_then(|l| l.parts().items.iter().position(|(_, object)| is(object))) {
                *way += &format!(" (the object of line {i})");
            }
        }
        _ => {}
    }
}

fn write_stream(w: &mut Writer, stream: &Stream) -> Result<(), String> {
    let parts = stream.saved().map_err(|()| "it is a stream over a file, which needs `set_permanent`")?;
    w.bool(parts.is_some());
    if let Some((bytes, at)) = parts {
        w.bytes(bytes);
        w.uv(at);
    }
    Ok(())
}

fn read_stream(r: &mut Reader<'_>) -> Result<Stream, String> {
    let parts = if r.bool()? { Some((r.bytes()?.to_vec(), r.uv()?)) } else { None };
    Ok(Stream::restored(parts))
}

fn read_char(r: &mut Reader<'_>) -> Result<char, String> {
    char::from_u32(r.u32()?).ok_or_else(|| "a character out of range".to_owned())
}

impl Reading<'_> {
    pub(super) fn read(&mut self, r: &mut Reader<'_>) -> Result<ObjKind, String> {
        Ok(match r.u8()? {
            O_ARRAY => ObjKind::Array(self.values(r)?),
            O_RECORD => ObjKind::Record(self.values(r)?),
            O_CLOSURE => {
                let proto = self.decode_child(r, 0)?;
                let upvals = self.values(r)?;
                if upvals.len() != usize::from(proto.nupvals) {
                    return Err("a function with other variables than its code".into());
                }
                ObjKind::Closure(PasFn { cl: Closure::new(proto, upvals.into_boxed_slice()) })
            }
            O_SET => ObjKind::Set(SetBits([r.u64_le()?, r.u64_le()?, r.u64_le()?, r.u64_le()?])),
            O_HOST => ObjKind::Host(self.host(r)?),
            O_CELL => ObjKind::Cell(self.value(r)?),
            O_REF => ObjKind::Ref(match r.u8()? {
                R_ELEM => RefObj::Elem(self.of_tag(r, T_ARRAY)?, r.usize()?),
                R_FIELD => RefObj::Field(self.of_tag(r, T_RECORD)?, r.usize()?),
                R_GLOBAL => RefObj::Global(r.u32()?),
                R_GLOBALS => RefObj::Globals,
                _ => return Err("an unknown kind of reference".into()),
            }),
            O_EXC => {
                let kind = r.u8()?;
                if kind > ops::exc::CUSTOM_ERROR {
                    return Err("an unknown kind of exception".into());
                }
                let param = r.str()?.into();
                let (line, col) = (r.u32()?, r.u32()?);
                let file = u16::try_from(r.uv()?).map_err(|_| "a number out of range")?;
                let proc = Rc::from(r.str()?);
                ObjKind::Exc(ExcObj { kind, param, pos: Pos { line, col, file }, proc, fatal: r.bool()? })
            }
            _ => return Err("an unknown kind of object".into()),
        })
    }

    fn values(&mut self, r: &mut Reader<'_>) -> Result<Vec<Value>, String> {
        (0..r.count()?).map(|_| self.value(r)).collect()
    }

    fn of_tag(&mut self, r: &mut Reader<'_>, tag: u8) -> Result<Value, String> {
        let v = self.value(r)?;
        if v.tag() != tag {
            return Err("a value of another kind".into());
        }
        Ok(v)
    }

    /// An instance of the class that this runtime has for `value`.
    fn instance<T: Class>(&self, value: T) -> Result<HostObj, String> {
        let class = self.class_of(TypeId::of::<T>(), T::DESC.name)?;
        Ok(HostObj { class, data: Box::new(value) })
    }

    fn class_of(&self, id: TypeId, name: &str) -> Result<u32, String> {
        let class = self.rt.host_classes.get(&id).copied();
        class.ok_or_else(|| format!("the state needs the class '{name}', which this runtime does not have"))
    }

    fn host(&mut self, r: &mut Reader<'_>) -> Result<HostObj, String> {
        match r.u8()? {
            H_OBJECT => self.instance(Object),
            H_STRINGS => {
                let list = self.strings(r)?;
                self.instance(list)
            }
            H_STRING_LIST => {
                let list = self.strings(r)?;
                self.instance(StringList::over(list))
            }
            H_STREAM => self.instance(read_stream(r)?),
            H_MEMORY_STREAM => self.instance(MemoryStream::over(read_stream(r)?)),
            H_STRING_STREAM => self.instance(StringStream::over(MemoryStream::over(read_stream(r)?))),
            H_FILE_STREAM => self.instance(FileStream::over(Stream::restored(None))),
            H_STORED => {
                let (name, made) = read_stored(r)?;
                let id = (*made).type_id();
                let class = self.class_of(id, name)?;
                let boxed = self.rt.host_boxes.get(&id).and_then(|boxed| boxed(made));
                let data: Box<dyn HostData> = boxed.ok_or("an instance of another class")?;
                Ok(HostObj { class, data })
            }
            _ => Err("an unknown kind of host object".into()),
        }
    }

    fn strings(&mut self, r: &mut Reader<'_>) -> Result<Strings, String> {
        let [sorted, case_sensitive, strict] = [r.bool()?, r.bool()?, r.bool()?];
        let (delimiter, quote) = (read_char(r)?, read_char(r)?);
        let mut items = Vec::new();
        for _ in 0..r.count()? {
            let text = r.str()?.to_owned();
            let object = self.value(r)?;
            if !matches!(object.tag(), 0 | T_HOST) {
                return Err("a line with an object that is none".into());
            }
            items.push((text, object));
        }
        Ok(Strings::from_parts(StringsParts { items, sorted, case_sensitive, delimiter, quote, strict }))
    }
}
