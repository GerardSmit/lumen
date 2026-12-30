//! Saving all that the programs of a runtime have, to go on with it in another process
//! ([`Runtime::save_state`], [`Runtime::restore_state`]): the global variables, what they refer to, the loaded
//! programs, the format settings and the random generator.
//!
//! Functions in Rust are in a state by name only: the new runtime has them, as its host prepares it like the one
//! before. The same goes for what the host has registered with [`Runtime::set_permanent`].

use std::rc::Rc;

use lumen_common::fasthash::FastMap;
use lumen_common::image::saved::{Saved, StateError};
use lumen_common::image::version_bytes;
use lumen_common::image::wire::{Reader, Writer};
use lumen_common::mt19937::Mt19937;
use lumen_vm::bytecode::image::{decode_proto, encode_proto, Decode, Encode};
use lumen_vm::bytecode::Proto;
use lumen_vm::heap::Gc;
use lumen_vm::saved::{Graph, Once, Places, Seen};

use crate::lang::PasProto;
use crate::obj::{alloc, Obj, ObjKind};
use crate::runtime::{Program, Runtime};
use crate::system::Formats;
use crate::types::TypeRef;
use crate::value::{PStr, Value};

mod natives;
mod objects;
mod programs;

const LANGUAGE: &str = "pascal";

/// Bumped when the extension instructions change.
const CODEC_VERSION: u64 = 0x5041_5343_0001;

/// Bumped when what is written here changes.
const FORMAT: u64 = 1;

/// The first byte of a value is its tag.
const T_NIL: u8 = 0;
const T_BOOL: u8 = 1;
const T_INT: u8 = 2;
const T_FLOAT: u8 = 3;
const T_STR: u8 = 4;
const T_CHAR: u8 = 5;
const T_ARRAY: u8 = 6;
const T_RECORD: u8 = 7;
const T_HOST: u8 = 8;
const T_FUNC: u8 = 9;
const T_CELL: u8 = 10;
const T_REF: u8 = 11;
const T_SET: u8 = 12;
const T_EXC: u8 = 13;
const T_NULL: u8 = 14;

/// The value of the tag `tag` that refers to `g`.
fn handle(tag: u8, g: Gc<Obj>) -> Result<Value, String> {
    Ok(match tag {
        T_ARRAY => Value::Array(g),
        T_RECORD => Value::Record(g),
        T_HOST => Value::Host(g),
        T_FUNC => Value::Func(g),
        T_CELL => Value::Cell(g),
        T_REF => Value::Ref(g),
        T_SET => Value::Set(g),
        T_EXC => Value::Exc(g),
        _ => return Err("an unknown kind of value".into()),
    })
}

/// Whether a value of the tag `tag` can refer to such an object.
fn fits(tag: u8, kind: &ObjKind) -> bool {
    matches!(
        (tag, kind),
        (T_ARRAY, ObjKind::Array(_))
            | (T_RECORD, ObjKind::Record(_))
            | (T_HOST, ObjKind::Host(_))
            | (T_FUNC, ObjKind::Closure(_) | ObjKind::Native(_))
            | (T_CELL, ObjKind::Cell(_))
            | (T_REF, ObjKind::Ref(_))
            | (T_SET, ObjKind::Set(_))
            | (T_EXC, ObjKind::Exc(_))
    )
}

fn address(g: &Gc<Obj>) -> usize {
    Gc::as_ptr(g) as usize
}

fn fingerprint() -> u64 {
    lumen_vm::bytecode::image::fingerprint(CODEC_VERSION | FORMAT << 48)
}

fn lumen_version() -> [u8; 16] {
    version_bytes(env!("CARGO_PKG_VERSION"))
}

/// Writes a state. An object that is met gets a number and is written later, so nothing here is recursive but the
/// functions in functions and the types in types.
struct Saver<'a> {
    rt: &'a Runtime,
    objects: Graph<Gc<Obj>>,
    /// What the new runtime has itself, by address: whether it is a function of the host, and its name.
    outside: FastMap<usize, (bool, String)>,
    /// Those that the state refers to, and the place of each in that list.
    used: Vec<usize>,
    used_at: FastMap<usize, usize>,
    texts: Once,
    protos: Once,
    types: Once,
    /// What the first objects are called in messages.
    roots: FastMap<usize, String>,
}

impl<'a> Saver<'a> {
    fn new(rt: &'a Runtime) -> Saver<'a> {
        let mut outside = FastMap::default();
        for (name, f) in natives::all(&rt.env) {
            if let Some(g) = f.as_obj() {
                outside.entry(address(g)).or_insert((true, name));
            }
        }
        for (name, v) in rt.permanent.iter() {
            if let Some(g) = v.as_obj() {
                outside.insert(address(g), (false, name.clone()));
            }
        }
        Saver {
            rt,
            objects: Graph::default(),
            outside,
            used: Vec::new(),
            used_at: FastMap::default(),
            texts: Once::default(),
            protos: Once::default(),
            types: Once::default(),
            roots: FastMap::default(),
        }
    }

    fn object(&mut self, w: &mut Writer, g: &Gc<Obj>) {
        let at = address(g);
        if !self.outside.contains_key(&at) {
            return w.usize((self.objects.id(at, || g.clone()) as usize) << 1);
        }
        let used = &mut self.used;
        let i = *self.used_at.entry(at).or_insert_with(|| {
            used.push(at);
            used.len() - 1
        });
        w.usize(i << 1 | 1);
    }

    fn text(&mut self, w: &mut Writer, text: &PStr) {
        let at = text.as_str().as_ptr() as usize;
        if !self.texts.refer(w, at) {
            w.str(text.as_str());
            self.texts.add(at);
        }
    }

    fn value(&mut self, w: &mut Writer, v: &Value) {
        w.u8(v.tag());
        match v {
            Value::Nil | Value::Null => {}
            Value::Bool(b) => w.bool(*b),
            Value::Int(n) => w.iv(*n),
            Value::Float(x) => w.f64(*x),
            Value::Str(s) => self.text(w, s),
            Value::Char(c) => w.uv((*c).into()),
            v => self.object(w, v.as_obj().expect("the others are objects")),
        }
    }

    /// A value that nothing in the state refers to, which messages call `name`.
    fn root(&mut self, w: &mut Writer, v: &Value, name: impl FnOnce() -> String) {
        if let Some(g) = v.as_obj() {
            self.roots.entry(address(g)).or_insert_with(name);
        }
        self.value(w, v);
    }

    /// What the runtime itself refers to, and `held`.
    fn roots(&mut self, w: &mut Writer, held: &[Value]) -> Result<(), String> {
        let rt = self.rt;
        w.usize(rt.globals.len());
        for (slot, v) in rt.globals.iter().enumerate() {
            let name = rt.global_names.get(&(slot as u32));
            self.root(w, v, || name.map_or_else(|| format!("global {slot}"), |n| n.to_string()));
        }
        let mut names: Vec<_> = rt.global_names.iter().filter(|(slot, _)| (**slot as usize) < rt.globals.len()).collect();
        names.sort_by_key(|(slot, _)| **slot);
        w.usize(names.len());
        for (slot, name) in names {
            w.uv((*slot).into());
            w.str(name);
        }
        w.usize(rt.programs.len());
        for program in &rt.programs {
            self.program(w, program)?;
        }
        w.bool(rt.current_exc.is_some());
        if let Some(e) = &rt.current_exc {
            self.root(w, e, || "the last exception".into());
        }
        w.usize(held.len());
        for (i, v) in held.iter().enumerate() {
            self.root(w, v, || format!("held[{i}]"));
        }
        programs::write_formats(w, &rt.formats);
        w.bool(rt.rng.is_some());
        if let Some(rng) = &rt.rng {
            let (state, index) = rng.state();
            state.iter().for_each(|x| w.u32_le(*x));
            w.usize(index);
        }
        Ok(())
    }

    fn all(mut self, held: &[Value]) -> Result<Vec<u8>, String> {
        let mut w = Writer::new();
        self.roots(&mut w, held)?;
        while let Some(g) = self.objects.next() {
            self.write(&mut w, &g).map_err(|why| format!("cannot save {}: {why}", self.way()))?;
        }
        let mut all = Writer::new();
        all.usize(self.used.len());
        for at in &self.used {
            let (function, name) = &self.outside[at];
            all.bool(*function);
            all.str(name);
        }
        all.bytes(&w.finish());
        Ok(all.finish())
    }
}

impl Encode<Runtime> for Saver<'_> {
    fn encode_value(&mut self, w: &mut Writer, v: &Value) -> Result<(), String> {
        self.value(w, v);
        Ok(())
    }

    fn encode_data(&mut self, w: &mut Writer, data: &PasProto) -> Result<(), String> {
        w.str(&data.name);
        w.usize(data.cols.len());
        for &(pc, col) in &data.cols {
            w.uv(pc.into());
            w.uv(col.into());
        }
        Ok(())
    }

    fn encode_child(&mut self, w: &mut Writer, p: &Rc<Proto<Runtime>>, depth: usize) -> Result<(), String> {
        let at = Rc::as_ptr(p) as usize;
        if !self.protos.refer(w, at) {
            encode_proto(w, p, self, depth)?;
            self.protos.add(at);
        }
        Ok(())
    }
}

/// Reads a state, into objects that nothing else refers to yet.
struct Reading<'a> {
    rt: &'a Runtime,
    /// Each object, and the tag of the values that refer to it.
    objects: Places<(Gc<Obj>, u8)>,
    outside: Vec<Gc<Obj>>,
    texts: Seen<PStr>,
    protos: Seen<Rc<Proto<Runtime>>>,
    types: Seen<TypeRef>,
}

/// What a state has for the runtime itself.
struct Roots {
    globals: Vec<Value>,
    global_names: Vec<(u32, Rc<str>)>,
    programs: Vec<Program>,
    current_exc: Option<Value>,
    held: Vec<Value>,
    formats: Formats,
    rng: Option<Mt19937>,
}

impl<'a> Reading<'a> {
    fn new(rt: &'a Runtime, r: &mut Reader<'_>) -> Result<Reading<'a>, String> {
        let natives = natives::all(&rt.env);
        let mut outside = Vec::new();
        for _ in 0..r.count()? {
            let function = r.bool()?;
            let name = r.str()?;
            let found = if function {
                let found = natives.get(name);
                found.ok_or_else(|| format!("the state needs the function '{name}' of the host, which this runtime does not have"))?
            } else {
                rt.permanent.needed(name)?
            };
            outside.push(found.as_obj().ok_or("a function that is no object")?.clone());
        }
        Ok(Reading {
            rt,
            objects: Places::default(),
            outside,
            texts: Seen::default(),
            protos: Seen::default(),
            types: Seen::default(),
        })
    }

    /// The object that comes next, for a value of the tag `tag`.
    fn refer(&mut self, r: &mut Reader<'_>, tag: u8) -> Result<Gc<Obj>, String> {
        let id = r.usize()?;
        if id & 1 == 1 {
            let g = self.outside.get(id >> 1).ok_or("a reference to nothing")?;
            if !fits(tag, &g.borrow().kind) {
                return Err("an object of another kind".into());
            }
            return Ok(g.clone());
        }
        let id = u32::try_from(id >> 1).map_err(|_| "a reference to nothing")?;
        let (g, is) = self.objects.at(id, || (alloc(ObjKind::Cell(Value::Nil)), tag))?;
        if *is != tag {
            return Err("an object of another kind".into());
        }
        Ok(g.clone())
    }

    fn text(&mut self, r: &mut Reader<'_>) -> Result<PStr, String> {
        if let Some(text) = self.texts.refer(r)? {
            return Ok(text);
        }
        let text = PStr::from(r.str()?);
        Ok(self.texts.add(text))
    }

    fn value(&mut self, r: &mut Reader<'_>) -> Result<Value, String> {
        Ok(match r.u8()? {
            T_NIL => Value::Nil,
            T_NULL => Value::Null,
            T_BOOL => Value::Bool(r.bool()?),
            T_INT => Value::Int(r.iv()?),
            T_FLOAT => Value::Float(r.f64()?),
            T_STR => Value::Str(self.text(r)?),
            T_CHAR => Value::Char(u16::try_from(r.uv()?).map_err(|_| "a character out of range")?),
            tag @ T_ARRAY..=T_EXC => handle(tag, self.refer(r, tag)?)?,
            _ => return Err("an unknown kind of value".into()),
        })
    }

    fn roots(&mut self, r: &mut Reader<'_>) -> Result<Roots, String> {
        let globals = (0..r.count()?).map(|_| self.value(r)).collect::<Result<Vec<_>, _>>()?;
        let mut global_names = Vec::new();
        for _ in 0..r.count()? {
            global_names.push((r.u32()?, Rc::from(r.str()?)));
        }
        let mut programs = Vec::new();
        for _ in 0..r.count()? {
            programs.push(self.program(r)?);
        }
        let current_exc = r.bool()?.then(|| self.value(r)).transpose()?;
        let held = (0..r.count()?).map(|_| self.value(r)).collect::<Result<_, _>>()?;
        let formats = programs::read_formats(r)?;
        let rng = if r.bool()? {
            let mut state = [0; lumen_common::mt19937::N];
            for x in &mut state {
                *x = r.u32_le()?;
            }
            Some(Mt19937::from_state(state, r.usize()?))
        } else {
            None
        };
        Ok(Roots { globals, global_names, programs, current_exc, held, formats, rng })
    }

    fn all(mut self, r: &mut Reader<'_>) -> Result<Roots, String> {
        let roots = self.roots(r)?;
        let mut at = 0;
        while let Some((g, tag)) = self.objects.get(at).cloned() {
            let kind = self.read(r)?;
            if !fits(tag, &kind) {
                return Err("an object of another kind".into());
            }
            g.borrow_mut().kind = kind;
            at += 1;
        }
        if !r.is_empty() {
            return Err("more than there should be".into());
        }
        Ok(roots)
    }
}

impl Decode<Runtime> for Reading<'_> {
    fn decode_value(&mut self, r: &mut Reader<'_>) -> Result<Value, String> {
        self.value(r)
    }

    fn decode_data(&mut self, r: &mut Reader<'_>, _: usize) -> Result<PasProto, String> {
        let name = r.str()?.into();
        let cols = (0..r.count()?).map(|_| Ok::<_, String>((r.u32()?, r.u32()?))).collect::<Result<_, _>>()?;
        Ok(PasProto { name, cols })
    }

    fn decode_child(&mut self, r: &mut Reader<'_>, depth: usize) -> Result<Rc<Proto<Runtime>>, String> {
        if let Some(p) = self.protos.refer(r)? {
            return Ok(p);
        }
        let p = decode_proto(r, self, depth)?;
        Ok(self.protos.add(p))
    }
}

impl Runtime {
    /// Have states refer to `value`, an object of the host, by `name`: whatever it holds is not in them. The runtime
    /// that loads such a state needs a permanent value of the same kind with that name. It is for what cannot be
    /// saved, such as an object that stands for something outside, and for what is the same in all runtimes.
    pub fn set_permanent(&mut self, name: &str, value: &Value) {
        assert!(value.as_obj().is_some(), "only an object can be permanent");
        self.permanent.set(name, value.clone());
    }

    /// Everything that the programs have, for [`Runtime::restore_state`] in this or another process. With it go the
    /// loaded programs ([`Runtime::program`] gives them back) and the values `held` that the host needs again.
    /// Nothing changes for the programs. This fails while one runs.
    ///
    /// What the host itself keeps is not in it: its limits and tick budgets, what scripts may reach, where they
    /// write, what it has declared, and what is in types of its own. A host object needs [`lumen_bind::Stored`] or
    /// [`Runtime::set_permanent`], otherwise the state cannot be saved, and the error tells which one it is. A
    /// file stream cannot be saved.
    pub fn save_state(&mut self, held: &[Value]) -> Result<Vec<u8>, StateError> {
        self.check_idle()?;
        let body = Saver::new(self).all(held)?;
        let saved = Saved { language: LANGUAGE, fingerprint: fingerprint(), lumen_version: lumen_version(), body: &body };
        Ok(saved.encode()?)
    }

    /// Go on with a `state` of [`Runtime::save_state`]: the values that were held. This runtime has to be made like
    /// the one that was saved: the same modules, functions and classes of the host, by the same names. The programs
    /// do not have to be loaded again: [`Runtime::program`] gives them. What this runtime's programs had until now
    /// is gone, and programs and values that the host took from it before belong to nothing any more. If this fails,
    /// nothing has changed.
    ///
    /// Only load what this host has saved itself. A state is checked for damage and for being of the same version
    /// of Lumen, but it holds code for the virtual machine, which one that somebody made up can break.
    pub fn restore_state(&mut self, state: &[u8]) -> Result<Vec<Value>, StateError> {
        self.check_idle()?;
        let body = Saved::read(state, LANGUAGE, fingerprint(), lumen_version())?;
        let mut r = Reader::new(body);
        let reading = Reading::new(self, &mut r)?;
        let objects = r.bytes()?;
        let roots = reading.all(&mut Reader::new(objects))?;
        self.globals = roots.globals;
        self.global_names = roots.global_names.into_iter().collect();
        self.programs = roots.programs;
        self.current_exc = roots.current_exc;
        self.formats = roots.formats;
        self.rng = roots.rng;
        crate::obj::collect_garbage();
        Ok(roots.held)
    }

    fn check_idle(&mut self) -> Result<(), StateError> {
        let main = self.main_thread();
        if main.running() || main.depth() > 0 {
            return Err("a script is running".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whatever is in a state, reading it ends with a runtime or an error.
    #[test]
    fn a_state_with_other_bytes_is_read_or_refused() {
        let source = "program s;
            type TRec = record A: Integer; B: String; end;
                 TFn = function(x: Integer): Integer;
            var a: array of Integer; r: TRec; f: TFn; s: set of Byte; v: Variant; l: TStringList; m: TMemoryStream;
            function Outer(n: Integer): Integer;
              function Inner(x: Integer): Integer;
              begin Result := x + n; end;
            begin f := @Inner; Result := f(1); end;
            begin
              SetLength(a, 3); r.B := 'text'; s := [1, 2]; v := 1.5; Outer(5);
              l := TStringList.Create; l.AddObject('me', l); m := TMemoryStream.Create; m.Write('ab', 2);
              try RaiseException(erCustomError, 'x'); except end;
            end.";
        let mut rt = Runtime::new();
        let program = rt.load("s", source).unwrap();
        rt.run_main(&program).unwrap();
        let state = rt.save_state(&[]).unwrap();
        let saved = Saved::parse(&state).unwrap();
        rt.restore_state(&state).unwrap();
        // One that was read is not run: only code that Lumen compiled is safe to run.
        saved.try_other_bytes(20_000, |state| rt.restore_state(state));
    }
}
