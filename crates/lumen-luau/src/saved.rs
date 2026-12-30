//! Saving all that the scripts of a runtime have, to go on with it in another process
//! ([`Runtime::save_state`], [`Runtime::restore_state`]): tables, functions, coroutines and scripts that are
//! paused, wherever that is.
//!
//! A state holds everything that can be reached from the globals, the registry and what the host names. Functions
//! in Rust are in it by name only: the new runtime has them, as its host prepares it like the one before. The same
//! goes for what the host has registered with [`Runtime::set_permanent`].

use std::rc::Rc;

use lumen_common::fasthash::{FastMap, FastSet};
use lumen_common::image::saved::{Saved, StateError};
pub(crate) use lumen_common::image::wire::{Reader, Writer};
use lumen_vm::bytecode::image::{decode_proto, encode_proto, Decode, Encode};
use lumen_vm::bytecode::saved::{closure_in, Parked};
use lumen_vm::bytecode::Proto;
use lumen_vm::heap::Gc;
use lumen_vm::saved::{Graph, Once, Places, Seen};
use lumen_vm::string::ByteStr;

use crate::lang::ProtoInfo;
use crate::obj::{self, alloc, LuauHeap, NativeFunc, Obj, ObjKind, Upval};
use crate::runtime::Runtime;
use crate::value::{Value, Vec3};

pub(crate) mod natives;
mod objects;

const LANGUAGE: &str = "luau";

/// Bumped when what is written here changes.
const FORMAT: u64 = 1;

/// The first byte of a value. Those from [`OBJECT`] on are for objects, by the tag of the value.
const NIL: u8 = 0;
const FALSE: u8 = 1;
const TRUE: u8 = 2;
/// A whole number of not too many digits, which most are.
const WHOLE: u8 = 3;
const NUMBER: u8 = 4;
const VECTOR: u8 = 5;
const TEXT: u8 = 6;
const LIGHT: u8 = 7;
const OBJECT: u8 = 16;

/// The kinds of values that are objects, by the first byte from [`OBJECT`] on.
const KINDS: [fn(Gc<Obj>) -> Value; 7] =
    [Value::Table, Value::Function, Value::Userdata, Value::Thread, Value::Buffer, Value::Class, Value::Object];

/// The first byte of a value that is this object.
fn kind_of(object: &ObjKind) -> u8 {
    OBJECT
        + match object {
            ObjKind::Table(_) => 0,
            ObjKind::Closure(_) | ObjKind::Native(_) => 1,
            ObjKind::Userdata(_) | ObjKind::Unfinished(_) | ObjKind::Upval(_) => 2,
            ObjKind::Thread(_) => 3,
            ObjKind::Buffer(_) => 4,
            ObjKind::Class(_) => 5,
            ObjKind::Object(_) => 6,
        }
}

/// What a state needs to be read by: the encoding of functions, and this one.
fn fingerprint() -> u64 {
    lumen_vm::bytecode::image::fingerprint(crate::image::CODEC_VERSION | FORMAT << 48)
}

/// Writes a state. An object that is met gets a number and is written later, so nothing here is recursive but the
/// functions in functions.
pub(crate) struct Saver<'a> {
    rt: &'a Runtime,
    objects: Graph<Gc<Obj>>,
    /// The number of each permanent object by its address, and in the state if that refers to it.
    permanent: FastMap<usize, (usize, Option<usize>)>,
    used: Vec<usize>,
    texts: Once,
    sources: Once,
    protos: Once,
    natives: natives::Written,
    /// The functions that are there of prototypes ([`crate::lang::Shared`]).
    shared: Vec<(u32, Gc<Obj>)>,
}

impl<'a> Saver<'a> {
    fn new(rt: &'a Runtime) -> Saver<'a> {
        let permanent = rt.permanent.iter().enumerate();
        let mut saver = Saver {
            rt,
            objects: Graph::default(),
            permanent: permanent.map(|(i, (_, v))| (v.identity(), (i, None))).collect(),
            used: Vec::new(),
            texts: Once::default(),
            sources: Once::default(),
            protos: Once::default(),
            natives: Default::default(),
            shared: Vec::new(),
        };
        for p in rt.lib.as_ref().expect("built-ins").all() {
            saver.protos.add(Rc::as_ptr(p) as usize);
        }
        saver
    }

    /// A reference to the object `g`.
    pub fn object(&mut self, w: &mut Writer, g: &Gc<Obj>) {
        let at = Gc::as_ptr(g) as usize;
        w.u8(kind_of(&g.borrow().kind));
        let Some((permanent, place)) = self.permanent.get_mut(&at) else {
            return w.usize((self.objects.id(at, || g.clone()) as usize) << 1);
        };
        let place = *place.get_or_insert_with(|| {
            self.used.push(*permanent);
            self.used.len() - 1
        });
        w.usize(place << 1 | 1);
    }

    pub fn text(&mut self, w: &mut Writer, text: &ByteStr) {
        let at = text.core().address();
        if !self.texts.refer(w, at) {
            let names = self.rt.names.borrow();
            w.bool(names.find(text).is_some_and(|name| name.core().address() == at));
            w.bytes(text);
            self.texts.add(at);
        }
    }

    pub fn value(&mut self, w: &mut Writer, v: &Value) {
        match v {
            Value::Nil => w.u8(NIL),
            Value::Bool(false) => w.u8(FALSE),
            Value::Bool(true) => w.u8(TRUE),
            Value::Num(n) => match *n as i32 {
                whole if f64::from(whole).to_bits() == n.to_bits() => {
                    w.u8(WHOLE);
                    w.iv(whole.into());
                }
                _ => {
                    w.u8(NUMBER);
                    w.f64(*n);
                }
            },
            Value::Vector(v) => {
                w.u8(VECTOR);
                [v.x, v.y, v.z].into_iter().for_each(|x| w.u32_le(x.to_bits()));
            }
            Value::Str(text) => {
                w.u8(TEXT);
                self.text(w, text);
            }
            Value::LightUserdata(tag, p) => {
                w.u8(LIGHT);
                w.u8(*tag);
                w.usize(*p);
            }
            v => self.object(w, v.as_obj().expect("the others are objects")),
        }
    }

    /// What the runtime itself refers to, and `held`.
    fn roots(&mut self, w: &mut Writer, held: &[Value]) {
        let rt = self.rt;
        self.object(w, &rt.globals);
        self.object(w, &rt.registry);
        for object in rt.type_meta.iter().chain([&rt.next_fn, &rt.inext_fn]) {
            w.bool(object.is_some());
            object.iter().for_each(|g| self.object(w, g));
        }
        let made = rt.class_meta.values().map(|class| (class.path, &class.meta));
        let mut classes: Vec<_> = made.chain(rt.loaded_meta.iter().map(|(path, meta)| (path.as_str(), meta))).collect();
        classes.sort_by_key(|(path, _)| *path);
        w.usize(classes.len());
        for (path, meta) in classes {
            w.str(path);
            self.object(w, meta);
        }
        w.usize(held.len());
        held.iter().for_each(|v| self.value(w, v));
        w.u64_le(rt.rng.0);
        w.u64_le(rt.rng.1);
        for flag in [rt.gc_stopped, rt.envs_moved, rt.reads_locals] {
            w.bool(flag);
        }
    }

    /// What is only known once all objects are written.
    fn rest(&mut self, w: &mut Writer) {
        // A function that nothing else has is not there any more for the scripts.
        let shared = std::mem::take(&mut self.shared);
        let known = |g: &Gc<Obj>| self.objects.known(Gc::as_ptr(g) as usize);
        let there: Vec<_> = shared.iter().filter_map(|(p, g)| Some((*p, known(g)?))).collect();
        w.usize(there.len());
        for (proto, function) in there {
            w.uv(proto.into());
            w.uv(function.into());
        }
        let seen = |id: u32| Some((id, obj::id_seen(self.objects.get(id))?));
        let seen: Vec<_> = (0..self.objects.len() as u32).filter_map(seen).collect();
        w.usize(seen.len());
        for (object, shown) in seen {
            w.uv(object.into());
            w.uv(shown);
        }
        w.uv(LuauHeap::with(|heap| heap.shown.loads.get()).into());
    }

    /// The state, and the functions in Rust that it refers to.
    fn all(mut self, held: &[Value]) -> Result<(Vec<u8>, Vec<NativeFunc>), String> {
        let mut w = Writer::new();
        self.roots(&mut w, held);
        while let Some(g) = self.objects.next() {
            self.write(&mut w, &g).map_err(|why| format!("cannot save {}: {why}", self.way()))?;
        }
        self.rest(&mut w);
        let mut all = Writer::new();
        all.bool(self.rt.lua);
        all.usize(self.used.len());
        self.used.iter().for_each(|i| all.str(&self.rt.permanent[*i].0));
        self.natives.write(&mut all);
        all.bytes(&w.finish());
        Ok((all.finish(), self.natives.into_all()))
    }

    /// The way to the object that is written, as a script would write it.
    fn way(&self) -> String {
        let Some(now) = self.objects.now() else { return "a value".into() };
        let path = self.objects.path(now);
        let mut way = match path[0] {
            g if Gc::ptr_eq(g, &self.rt.globals) => "_G".to_owned(),
            g if Gc::ptr_eq(g, &self.rt.registry) => "the registry".to_owned(),
            g => format!("a {} of the host", KINDS[usize::from(kind_of(&g.borrow().kind) - OBJECT)](g.clone()).type_name()),
        };
        path.windows(2).for_each(|step| objects::step(&mut way, step[0], step[1]));
        way
    }
}

impl Encode<Runtime> for Saver<'_> {
    fn encode_value(&mut self, w: &mut Writer, v: &Value) -> Result<(), String> {
        self.value(w, v);
        Ok(())
    }

    fn encode_data(&mut self, w: &mut Writer, info: &ProtoInfo) -> Result<(), String> {
        let at = info.src.as_ptr() as usize;
        if !self.sources.refer(w, at) {
            w.str(&info.src);
            self.sources.add(at);
        }
        crate::image::encode_info(w, info);
        Ok(())
    }

    fn encode_child(&mut self, w: &mut Writer, p: &Rc<Proto<Runtime>>, depth: usize) -> Result<(), String> {
        let at = Rc::as_ptr(p) as usize;
        if !self.protos.refer(w, at) {
            encode_proto(w, p, self, depth)?;
            self.protos.add(at);
            let id = self.protos.known(at).expect("it was added");
            self.shared.extend(p.data.shared.kept().map(|g| (id, g)));
        }
        Ok(())
    }
}

/// Reads a state, into objects that nothing else refers to yet.
pub(crate) struct Loader<'a> {
    rt: &'a Runtime,
    /// Each object, and what kind it is.
    objects: Places<(Gc<Obj>, u8)>,
    permanent: Vec<Gc<Obj>>,
    /// The hashes that permanent objects had where the state was saved, for those that can have them here.
    hashes: FastMap<usize, (Gc<Obj>, u32)>,
    /// The permanent objects that are keys in tables of the runtime.
    keys: Option<FastSet<usize>>,
    texts: Seen<ByteStr>,
    sources: Seen<Rc<str>>,
    protos: Seen<Rc<Proto<Runtime>>>,
    natives: Vec<NativeFunc>,
    /// The coroutines whose threads wait for their functions.
    parked: Vec<(Gc<Obj>, Parked<Runtime>)>,
}

/// What a state has for the runtime itself.
struct Roots {
    globals: Gc<Obj>,
    registry: Gc<Obj>,
    type_meta: [Option<Gc<Obj>>; 13],
    next_fn: Option<Gc<Obj>>,
    inext_fn: Option<Gc<Obj>>,
    class_meta: Vec<(String, Gc<Obj>)>,
    held: Vec<Value>,
    hashes: FastMap<usize, (Gc<Obj>, u32)>,
    rng: (u64, u64),
    gc_stopped: bool,
    envs_moved: bool,
    reads_locals: bool,
}

impl<'a> Loader<'a> {
    fn new(rt: &'a Runtime, r: &mut Reader<'_>) -> Result<Loader<'a>, String> {
        if r.bool()? != rt.lua {
            return Err(format!("the state is of a runtime for {}", if rt.lua { "Luau" } else { "Lua" }));
        }
        let mut permanent = Vec::new();
        for _ in 0..r.count()? {
            permanent.push(rt.permanent.needed(r.str()?)?.as_obj().expect("an object").clone());
        }
        let mut protos = Seen::default();
        for p in rt.lib.as_ref().expect("built-ins").all() {
            protos.add(p.clone());
        }
        Ok(Loader {
            rt,
            objects: Places::default(),
            permanent,
            hashes: FastMap::default(),
            keys: None,
            texts: Seen::default(),
            sources: Seen::default(),
            protos,
            natives: natives::read(rt, r)?,
            parked: Vec::new(),
        })
    }

    /// The object of kind `kind` that comes next.
    fn refer(&mut self, r: &mut Reader<'_>, kind: u8) -> Result<Gc<Obj>, String> {
        let id = r.usize()?;
        let (g, is) = if id & 1 == 1 {
            let g = self.permanent.get(id >> 1).ok_or("a reference to nothing")?;
            (g, kind_of(&g.borrow().kind))
        } else {
            let id = u32::try_from(id >> 1).map_err(|_| "a reference to nothing")?;
            let (g, is) = self.objects.at(id, || (alloc(ObjKind::Upval(Upval { value: Value::Nil })), kind))?;
            (g, *is)
        };
        if is != kind {
            return Err("an object of another kind".into());
        }
        Ok(g.clone())
    }

    pub fn object(&mut self, r: &mut Reader<'_>) -> Result<Gc<Obj>, String> {
        let kind = r.u8()?;
        if !(OBJECT..OBJECT + KINDS.len() as u8).contains(&kind) {
            return Err("a value that is no object".into());
        }
        self.refer(r, kind)
    }

    /// An object that is a class of a script.
    pub fn class(&mut self, r: &mut Reader<'_>) -> Result<Gc<Obj>, String> {
        match self.value(r)? {
            Value::Class(g) => Ok(g),
            _ => Err("a value that is no class".into()),
        }
    }

    /// An object that is a table.
    pub fn table(&mut self, r: &mut Reader<'_>) -> Result<Gc<Obj>, String> {
        match self.value(r)? {
            Value::Table(g) => Ok(g),
            _ => Err("a value that is no table".into()),
        }
    }

    pub fn text(&mut self, r: &mut Reader<'_>) -> Result<ByteStr, String> {
        if let Some(text) = self.texts.refer(r)? {
            return Ok(text);
        }
        let name = r.bool()?;
        let bytes = r.bytes()?;
        let text = if name { self.rt.names.borrow_mut().get(bytes) } else { ByteStr::from_bytes(bytes) };
        Ok(self.texts.add(text))
    }

    pub fn value(&mut self, r: &mut Reader<'_>) -> Result<Value, String> {
        Ok(match r.u8()? {
            NIL => Value::Nil,
            FALSE => Value::Bool(false),
            TRUE => Value::Bool(true),
            WHOLE => Value::Num(r.iv()? as f64),
            NUMBER => Value::Num(r.f64()?),
            VECTOR => {
                let mut part = || Ok::<f32, String>(f32::from_bits(r.u32_le()?));
                let (x, y, z) = (part()?, part()?, part()?);
                Value::Vector(Vec3 { x, y, z })
            }
            TEXT => Value::Str(self.text(r)?),
            LIGHT => Value::LightUserdata(r.u8()?, r.usize()?),
            kind => {
                let make = KINDS.get(usize::from(kind.wrapping_sub(OBJECT))).ok_or("an unknown kind of value")?;
                make(self.refer(r, kind)?)
            }
        })
    }

    /// Have the object `g` keep `hash`, which it has in the tables it is a key of. `false`: it has another one, as
    /// it is a permanent object that is a key here already.
    pub fn keep_hash(&mut self, g: &Gc<Obj>, hash: u32) -> bool {
        if !self.permanent.iter().any(|permanent| Gc::ptr_eq(permanent, g)) {
            obj::keep_hash(g, hash);
            return true;
        }
        let at = Gc::as_ptr(g) as usize;
        if let Some((_, kept)) = self.hashes.get(&at) {
            return *kept == hash;
        }
        if obj::hash_of(g) == hash {
            return true;
        }
        let (rt, permanent) = (self.rt, &self.permanent);
        let keys = self.keys.get_or_insert_with(|| {
            let permanent: FastSet<usize> = permanent.iter().map(|g| Gc::as_ptr(g) as usize).collect();
            let mut keys = FastSet::default();
            rt.heap.heap.for_each_live_gc(|object| {
                let Ok(object) = object.try_borrow() else { return };
                let ObjKind::Table(t) = &object.kind else { return };
                keys.extend(t.object_keys().filter(|at| permanent.contains(at)));
            });
            keys
        });
        if keys.contains(&at) {
            return false;
        }
        self.hashes.insert(at, (g.clone(), hash));
        true
    }

    fn roots(&mut self, r: &mut Reader<'_>) -> Result<Roots, String> {
        let globals = self.table(r)?;
        let registry = self.table(r)?;
        let mut type_meta: [Option<Gc<Obj>>; 13] = Default::default();
        for meta in &mut type_meta {
            *meta = r.bool()?.then(|| self.table(r)).transpose()?;
        }
        let mut maybe = |r: &mut Reader<'_>| r.bool()?.then(|| self.object(r)).transpose();
        let (next_fn, inext_fn) = (maybe(r)?, maybe(r)?);
        let mut class_meta = Vec::new();
        for _ in 0..r.count()? {
            class_meta.push((r.str()?.to_owned(), self.table(r)?));
        }
        let held = (0..r.count()?).map(|_| self.value(r)).collect::<Result<_, _>>()?;
        let rng = (r.u64_le()?, r.u64_le()?);
        let [gc_stopped, envs_moved, reads_locals] = [r.bool()?, r.bool()?, r.bool()?];
        let hashes = FastMap::default();
        Ok(Roots { globals, registry, type_meta, next_fn, inext_fn, class_meta, held, hashes, rng, gc_stopped, envs_moved, reads_locals })
    }

    fn all(mut self, r: &mut Reader<'_>) -> Result<Roots, String> {
        let mut roots = self.roots(r)?;
        let mut at = 0;
        while let Some((g, kind)) = self.objects.get(at).cloned() {
            self.read(r, &g)?;
            if kind_of(&g.borrow().kind) != kind {
                return Err("an object of another kind".into());
            }
            at += 1;
        }
        for (g, parked) in std::mem::take(&mut self.parked) {
            let thread = parked.thread(closure_in::<Runtime>)?;
            lumen_vm::footprint::count(thread.bytes());
            let ObjKind::Thread(t) = &mut g.borrow_mut().kind else { unreachable!("it was read as one") };
            t.th = Some(Box::new(thread));
        }
        for _ in 0..r.count()? {
            let proto = self.protos.get(r.u32()?).ok_or("a reference to nothing")?;
            let (g, _) = self.objects.get(r.u32()?).ok_or("a reference to nothing")?;
            proto.data.shared.keep(&Value::Function(g.clone()));
        }
        let mut shown = Vec::new();
        for _ in 0..r.count()? {
            let (g, _) = self.objects.get(r.u32()?).ok_or("a reference to nothing")?;
            shown.push((g.clone(), r.uv()?));
        }
        let loads = u16::try_from(r.uv()?).map_err(|_| "a number out of range")?;
        if !r.is_empty() {
            return Err("more than there should be".into());
        }
        shown.iter().for_each(|(g, id)| obj::keep_shown_id(g, *id));
        LuauHeap::with(|heap| heap.shown.loads.set(heap.shown.loads.get().max(loads).wrapping_add(1)));
        roots.hashes = self.hashes;
        Ok(roots)
    }
}

impl Decode<Runtime> for Loader<'_> {
    fn decode_value(&mut self, r: &mut Reader<'_>) -> Result<Value, String> {
        self.value(r)
    }

    fn decode_data(&mut self, r: &mut Reader<'_>, _: usize) -> Result<ProtoInfo, String> {
        let src = match self.sources.refer(r)? {
            Some(src) => src,
            None => self.sources.add(r.str()?.into()),
        };
        crate::image::decode_info(r, src)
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

    /// Everything that the scripts have, for [`Runtime::restore_state`] in this or another process. With it go the
    /// values `held` that the host needs again, such as the [threads](crate::Script::thread) of the scripts it runs:
    /// those are saved wherever they yielded or paused. Nothing changes for the scripts. This fails while one runs.
    ///
    /// What the host itself keeps is not in it: its limits and tick budgets, what scripts may reach, and what is in
    /// the closures and types of its own. A host object needs [`lumen_bind::Stored`] or
    /// [`Runtime::set_permanent`], otherwise the state cannot be saved, and the error tells which one it is.
    pub fn save_state(&mut self, held: &[Value]) -> Result<Vec<u8>, StateError> {
        self.check_idle()?;
        let _in = self.enter();
        self.collect_gc().map_err(|e| e.to_string())?;
        let (body, natives) = Saver::new(self).all(held)?;
        self.natives.add_all(&natives);
        let saved = Saved { language: LANGUAGE, fingerprint: fingerprint(), lumen_version: crate::image::lumen_version(), body: &body };
        Ok(saved.encode()?)
    }

    /// Go on with a `state` of [`Runtime::save_state`]: the values that were held. This runtime has to be made like
    /// the one that was saved: the same functions and classes of the host, by the same names. What its scripts had
    /// until now is gone, and values that the host took from it before belong to nothing any more. If this fails,
    /// nothing has changed.
    ///
    /// Only load what this host has saved itself. A state is checked for damage and for being of the same version
    /// of Lumen, but it holds code for the virtual machine, which one that somebody made up can break.
    pub fn restore_state(&mut self, state: &[u8]) -> Result<Vec<Value>, StateError> {
        self.check_idle()?;
        let _in = self.enter();
        let body = Saved::read(state, LANGUAGE, fingerprint(), crate::image::lumen_version())?;
        let mut r = Reader::new(body);
        self.know_natives();
        let loader = Loader::new(self, &mut r)?;
        let objects = r.bytes()?;
        let roots = loader.all(&mut Reader::new(objects))?;
        self.globals = roots.globals;
        self.registry = roots.registry;
        self.type_meta = roots.type_meta;
        self.next_fn = roots.next_fn;
        self.inext_fn = roots.inext_fn;
        self.loaded_meta.clear();
        for (path, meta) in roots.class_meta {
            match self.class_meta.values_mut().find(|class| class.path == path) {
                Some(class) => class.meta = meta,
                None => self.loaded_meta.push((path, meta)),
            }
        }
        for (g, hash) in roots.hashes.into_values() {
            obj::keep_hash(&g, hash);
        }
        self.rng = roots.rng;
        self.gc_stopped = roots.gc_stopped;
        self.envs_moved = roots.envs_moved;
        self.reads_locals = roots.reads_locals;
        self.main_co = None;
        // Without the memory for this, a later one takes what the scripts had until now.
        let _ = self.collect_gc();
        if self.heap.is_limited() {
            self.measure();
        }
        Ok(roots.held)
    }

    fn check_idle(&self) -> Result<(), StateError> {
        // SAFETY: the main thread is there as long as the runtime.
        let main = unsafe { &*self.main_th };
        if self.in_nested_native() || !self.co_stack.is_empty() || main.running() || main.depth() > 0 {
            return Err("a script is running".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Script;
    use lumen_common::limits::{TickBudget, WhenSpent};

    /// Whatever is in a state, reading it ends with a runtime or an error.
    #[test]
    fn a_state_with_other_bytes_is_read_or_refused() {
        let source = b"
            t = setmetatable({1, 2.5, 'x', {}, a = {b = 1}}, {__index = function(_, k) return k end, __mode = 'k'})
            t[t] = 5 t[{}] = 1
            local n = 0
            function f() n += 1 return n end
            class C public x end
            c = C { x = 1 }
            co = coroutine.create(function() for i, v in ipairs(t) do coroutine.yield(v) end end)
            coroutine.resume(co)
            b = buffer.create(10) v = vector.create(1, 2, 3) p = newproxy(true)
            table.sort({5, 2, 9, 1}, function(a, b) for i = 1, 1000 do end return a < b end)";
        let mut rt = Runtime::new();
        let budget = TickBudget::new(1500, WhenSpent::Pause);
        rt.set_tick_budget(Some(budget));
        let script = Script::new(rt.load(source, "=s").unwrap());
        script.resume(&mut rt, &[]).unwrap();
        assert!(script.is_paused());
        let state = rt.save_state(&[script.thread()]).unwrap();
        let saved = Saved::parse(&state).unwrap();
        rt.restore_state(&state).unwrap();
        // One that was read is not run: only code that Lumen compiled is safe to run.
        saved.try_other_bytes(20_000, |state| rt.restore_state(state));
    }
}
