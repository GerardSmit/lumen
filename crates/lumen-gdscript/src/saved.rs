//! Saving all that the scripts of a runtime have, to go on with it in another process
//! ([`Runtime::save_state`], [`Runtime::restore_state`]): values, objects, script classes and functions that
//! wait in an `await`.
//!
//! A state holds everything that can be reached from the globals, the loaded scripts, the deferred calls and
//! what the host names. Functions in Rust and native classes are in it by name only: the new runtime has them,
//! as its host prepares it like the one before. The same goes for what the host has registered with
//! [`Runtime::set_permanent`].

use std::collections::HashMap;
use std::rc::Rc;

use lumen_common::fasthash::FastMap;
use lumen_common::image::saved::{Saved, StateError};
use lumen_common::image::wire::{Reader, Writer};
use lumen_vm::bytecode::image::{decode_proto, encode_proto, Decode, Encode};
use lumen_vm::bytecode::saved::Parked;
use lumen_vm::bytecode::Proto;
use lumen_vm::heap::Gc;
use lumen_vm::saved::{Graph, Once, Places, Seen};

use crate::class::{class_ref, instance_ref, MethodInfo};
use crate::compile::GdProto;
use crate::image::{read_proto_data, write_proto_data};
use crate::ir::bytecode::{serial, skip_serials, CLASS_GLOBAL};
use crate::obj::{alloc, Obj, ObjKind};
use crate::runtime::Runtime;
use crate::value::Value;

mod natives;
mod objects;

const LANGUAGE: &str = "gdscript";

/// Bumped when what is written here changes.
const FORMAT: u64 = 1;

/// The first byte of a value. Those from [`OBJECT`] on are for objects, by the tag of the value.
const NIL: u8 = 0;
const FALSE: u8 = 1;
const TRUE: u8 = 2;
const INT: u8 = 3;
const FLOAT: u8 = 4;
const STR: u8 = 5;
const STR_NAME: u8 = 6;
const NODE_PATH: u8 = 7;
/// The name of the global that holds a script class, which is another one in each runtime.
const CLASS_NAME: u8 = 8;
const OBJECT: u8 = 16;

/// The kinds of values that are objects, by the first byte from [`OBJECT`] on.
const KINDS: [fn(Gc<Obj>) -> Value; 10] = [
    Value::Array,
    Value::Dict,
    Value::Packed,
    Value::Object,
    Value::Callable,
    Value::Signal,
    Value::Class,
    Value::Func,
    Value::Cell,
    Value::Host,
];

const ARRAY: u8 = OBJECT;
const DICT: u8 = OBJECT + 1;
const PACKED: u8 = OBJECT + 2;
const INSTANCE: u8 = OBJECT + 3;
const CALLABLE: u8 = OBJECT + 4;
const SIGNAL: u8 = OBJECT + 5;
const CLASS: u8 = OBJECT + 6;
const FUNC: u8 = OBJECT + 7;
const CELL: u8 = OBJECT + 8;
const HOST: u8 = OBJECT + 9;

/// The first byte of a value that is this object.
fn kind_of(object: &ObjKind) -> u8 {
    match object {
        ObjKind::Array(_) => ARRAY,
        ObjKind::Dict(_) => DICT,
        ObjKind::Packed(_) => PACKED,
        ObjKind::Instance(_) | ObjKind::State(_) => INSTANCE,
        ObjKind::Callable(_) => CALLABLE,
        ObjKind::Signal(_) => SIGNAL,
        ObjKind::Class(_) => CLASS,
        ObjKind::Closure(_) | ObjKind::CoClosure(_) | ObjKind::Native(_) => FUNC,
        ObjKind::Cell(_) => CELL,
        ObjKind::Host(_) => HOST,
    }
}

/// What a state needs to be read by: the encoding of functions, and this one.
fn fingerprint() -> u64 {
    lumen_vm::bytecode::image::fingerprint(crate::image::CODEC_VERSION | FORMAT << 48)
}

fn address(g: &Gc<Obj>) -> usize {
    Gc::as_ptr(g) as usize
}

/// Writes a state. An object that is met gets a number and is written later, so nothing here is recursive but
/// the functions in functions.
struct Saver<'a> {
    rt: &'a Runtime,
    objects: Graph<Gc<Obj>>,
    /// The name of each object that the new runtime has itself, by its address, and whether it is a permanent
    /// one of the host.
    external: FastMap<usize, (bool, String)>,
    /// Those that the state refers to, and the number of each by its address.
    used: Vec<(bool, String)>,
    used_ids: FastMap<usize, usize>,
    /// What refers to each object that the runtime refers to itself, for messages.
    roots: FastMap<u32, String>,
    root: String,
    texts: Once,
    protos: Once,
    methods: Once,
    keys: objects::Keys,
}

impl<'a> Saver<'a> {
    fn new(rt: &'a Runtime) -> Saver<'a> {
        let mut external = FastMap::default();
        for (name, g) in natives::built_in(rt) {
            external.entry(address(&g)).or_insert((false, name));
        }
        for (name, v) in rt.permanent.iter() {
            external.insert(v.identity(), (true, name.clone()));
        }
        Saver {
            rt,
            objects: Graph::default(),
            external,
            used: Vec::new(),
            used_ids: FastMap::default(),
            roots: FastMap::default(),
            root: String::new(),
            texts: Once::default(),
            protos: Once::default(),
            methods: Once::default(),
            keys: Default::default(),
        }
    }

    /// A reference to the object `g`, which a value with the first byte `kind` holds.
    fn object(&mut self, w: &mut Writer, g: &Gc<Obj>, kind: u8) {
        let at = address(g);
        w.u8(kind);
        if let Some(external) = self.external.get(&at) {
            let used = &mut self.used;
            let i = *self.used_ids.entry(at).or_insert_with(|| {
                used.push(external.clone());
                used.len() - 1
            });
            return w.usize(i << 1 | 1);
        }
        let id = self.objects.id(at, || g.clone());
        if self.objects.now().is_none() {
            self.roots.entry(id).or_insert_with(|| self.root.clone());
        }
        w.usize((id as usize) << 1);
    }

    fn text(&mut self, w: &mut Writer, text: &crate::value::GStr) {
        let at = text.core().address();
        if !self.texts.refer(w, at) {
            w.str(text.as_str());
            self.texts.add(at);
        }
    }

    fn value(&mut self, w: &mut Writer, v: &Value) {
        match v {
            Value::Nil => w.u8(NIL),
            Value::Bool(false) => w.u8(FALSE),
            Value::Bool(true) => w.u8(TRUE),
            Value::Int(n) => {
                w.u8(INT);
                w.iv(*n);
            }
            Value::Float(x) => {
                w.u8(FLOAT);
                w.f64(*x);
            }
            Value::Str(s) => {
                w.u8(STR);
                self.text(w, s);
            }
            Value::StrName(s) => {
                w.u8(STR_NAME);
                self.text(w, s);
            }
            Value::NodePath(s) => {
                w.u8(NODE_PATH);
                self.text(w, s);
            }
            Value::Array(g) => self.object(w, g, ARRAY),
            Value::Dict(g) => self.object(w, g, DICT),
            Value::Packed(g) => self.object(w, g, PACKED),
            Value::Object(g) => self.object(w, g, INSTANCE),
            Value::Callable(g) => self.object(w, g, CALLABLE),
            Value::Signal(g) => self.object(w, g, SIGNAL),
            Value::Class(g) => self.object(w, g, CLASS),
            Value::Func(g) => self.object(w, g, FUNC),
            Value::Cell(g) => self.object(w, g, CELL),
            Value::Host(g) => self.object(w, g, HOST),
        }
    }

    /// The class that the global `name` of the code holds, if it is one of a script class.
    fn class_global(&self, name: &Value) -> Option<(bool, Gc<Obj>)> {
        let (symbol, text) = match name {
            Value::Str(s) => (false, s),
            Value::StrName(s) => (true, s),
            _ => return None,
        };
        if !text.as_str().starts_with(CLASS_GLOBAL) {
            return None;
        }
        match self.rt.get_global(text.as_str()) {
            Some(Value::Class(g)) => Some((symbol, g)),
            _ => None,
        }
    }

    /// What the runtime itself refers to, and `held`.
    fn roots(&mut self, w: &mut Writer, held: &[Value]) {
        let rt = self.rt;
        let mut globals: Vec<_> = rt.global_map.iter().filter(|(name, _)| !name.starts_with(CLASS_GLOBAL)).collect();
        globals.sort();
        w.usize(globals.len());
        for (name, &i) in globals {
            w.str(name);
            self.root = format!("global {name}");
            self.value(w, &rt.globals[i as usize]);
        }
        let mut names: Vec<_> = rt.global_scripts.iter().collect();
        names.sort();
        w.usize(names.len());
        for (name, path) in names {
            w.str(name);
            w.str(path);
        }
        let mut scripts: Vec<_> = rt.scripts.iter().collect();
        scripts.sort_by(|a, b| a.0.cmp(b.0));
        w.usize(scripts.len());
        for (path, class) in scripts {
            w.str(path);
            self.root = format!("script {path}");
            self.value(w, class);
        }
        let mut classes: Vec<_> = rt.loading_classes.iter().collect();
        classes.sort_by(|a, b| a.0.cmp(b.0));
        w.usize(classes.len());
        for (path, class) in classes {
            w.str(path);
            self.root = format!("script {path}");
            self.object(w, class, CLASS);
        }
        w.usize(rt.deferred.len());
        for (i, (callable, args)) in rt.deferred.iter().enumerate() {
            self.root = format!("deferred call {i}");
            self.value(w, callable);
            w.usize(args.len());
            args.iter().for_each(|v| self.value(w, v));
        }
        w.usize(held.len());
        for (i, v) in held.iter().enumerate() {
            self.root = format!("held[{i}]");
            self.value(w, v);
        }
        w.iv(rt.next_id);
        w.u64_le(rt.rng);
        w.str(&rt.raw);
    }

    fn all(mut self, held: &[Value]) -> Result<Vec<u8>, String> {
        let mut w = Writer::new();
        self.roots(&mut w, held);
        while let Some(g) = self.objects.next() {
            self.write(&mut w, &g).map_err(|why| format!("cannot save {}: {why}", self.way()))?;
        }
        let mut all = Writer::new();
        all.usize(self.used.len());
        for (permanent, name) in &self.used {
            all.bool(*permanent);
            all.str(name);
        }
        all.bytes(&w.finish());
        Ok(all.finish())
    }

    /// The way to the object that is written, as a script would write it.
    fn way(&self) -> String {
        let Some(now) = self.objects.now() else { return "a value".into() };
        let path = self.objects.path(now);
        let first = self.objects.known(address(path[0])).and_then(|id| self.roots.get(&id));
        let mut way = first.cloned().unwrap_or_else(|| "a value".into());
        path.windows(2).for_each(|step| objects::step(&mut way, step[0], step[1]));
        way
    }
}

impl Encode<Runtime> for Saver<'_> {
    fn encode_value(&mut self, w: &mut Writer, v: &Value) -> Result<(), String> {
        match self.class_global(v) {
            Some((symbol, class)) => {
                w.u8(CLASS_NAME);
                w.bool(symbol);
                self.object(w, &class, CLASS);
            }
            None => self.value(w, v),
        }
        Ok(())
    }

    fn encode_data(&mut self, w: &mut Writer, data: &GdProto) -> Result<(), String> {
        write_proto_data(self, w, data);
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

/// The entries of a dictionary that is to be filled.
type Entries = (Gc<Obj>, Vec<(Value, Value)>);

/// Reads a state, into objects that nothing else refers to yet.
struct Loader<'a> {
    rt: &'a mut Runtime,
    /// Each object, and what kind it is.
    objects: Places<(Gc<Obj>, u8)>,
    external: Vec<(Gc<Obj>, u8)>,
    texts: Seen<crate::value::GStr>,
    protos: Seen<Rc<Proto<Runtime>>>,
    methods: Seen<Rc<MethodInfo>>,
    /// The global of each script class that code names, by the address of the class.
    class_names: FastMap<usize, (String, Gc<Obj>)>,
    serial: u64,
    /// The threads whose functions wait for their closures.
    parked: Vec<(Gc<Obj>, Parked<Runtime>)>,
    /// Dictionaries are filled last: what a key hashes to depends on all that is in it.
    dicts: Vec<Entries>,
    classes: Vec<Gc<Obj>>,
    instances: Vec<Gc<Obj>>,
}

/// What a state has for the runtime itself.
struct Roots {
    globals: Vec<(String, Value)>,
    global_scripts: Vec<(Rc<str>, Rc<str>)>,
    scripts: HashMap<Rc<str>, Value>,
    loading_classes: HashMap<Rc<str>, Gc<Obj>>,
    deferred: Vec<(Value, Vec<Value>)>,
    held: Vec<Value>,
    next_id: i64,
    rng: u64,
    raw: String,
    class_names: Vec<(String, Gc<Obj>)>,
    dicts: Vec<Entries>,
}

impl<'a> Loader<'a> {
    fn new(rt: &'a mut Runtime, r: &mut Reader<'_>) -> Result<Loader<'a>, String> {
        let built_in: HashMap<String, Gc<Obj>> = natives::built_in(rt).into_iter().collect();
        let mut external = Vec::new();
        for _ in 0..r.count()? {
            let permanent = r.bool()?;
            let name = r.str()?;
            let g = if permanent {
                rt.permanent.needed(name)?.as_obj().expect("an object")
            } else {
                built_in.get(name).ok_or_else(|| format!("the state needs the {name}, which this runtime does not have"))?
            };
            let kind = kind_of(&g.borrow().kind);
            external.push((g.clone(), kind));
        }
        skip_serials(serial() + 1);
        Ok(Loader {
            rt,
            objects: Places::default(),
            external,
            texts: Seen::default(),
            protos: Seen::default(),
            methods: Seen::default(),
            class_names: FastMap::default(),
            serial: serial(),
            parked: Vec::new(),
            dicts: Vec::new(),
            classes: Vec::new(),
            instances: Vec::new(),
        })
    }

    /// The object of kind `kind` that comes next.
    fn refer(&mut self, r: &mut Reader<'_>, kind: u8) -> Result<Gc<Obj>, String> {
        let id = r.usize()?;
        let (g, is) = if id & 1 == 1 {
            self.external.get(id >> 1).ok_or("a reference to nothing")?
        } else {
            let id = u32::try_from(id >> 1).map_err(|_| "a reference to nothing")?;
            self.objects.at(id, || (alloc(ObjKind::Cell(Value::Nil)), kind))?
        };
        if *is != kind {
            return Err("an object of another kind".into());
        }
        Ok(g.clone())
    }

    /// An object that a value with the first byte `kind` holds.
    fn object(&mut self, r: &mut Reader<'_>, kind: u8) -> Result<Gc<Obj>, String> {
        if r.u8()? != kind {
            return Err("an object of another kind".into());
        }
        self.refer(r, kind)
    }

    fn text(&mut self, r: &mut Reader<'_>) -> Result<crate::value::GStr, String> {
        if let Some(text) = self.texts.refer(r)? {
            return Ok(text);
        }
        Ok(self.texts.add(r.str()?.into()))
    }

    fn value(&mut self, r: &mut Reader<'_>) -> Result<Value, String> {
        Ok(match r.u8()? {
            NIL => Value::Nil,
            FALSE => Value::Bool(false),
            TRUE => Value::Bool(true),
            INT => Value::Int(r.iv()?),
            FLOAT => Value::Float(r.f64()?),
            STR => Value::Str(self.text(r)?),
            STR_NAME => Value::StrName(self.text(r)?),
            NODE_PATH => Value::NodePath(self.text(r)?),
            CLASS_NAME => {
                let symbol = r.bool()?;
                let class = self.object(r, CLASS)?;
                let number = self.class_names.len();
                let serial = self.serial;
                let (name, _) = self
                    .class_names
                    .entry(address(&class))
                    .or_insert_with(|| (format!("{CLASS_GLOBAL}{serial:x}.saved.{number}"), class));
                let name = crate::value::GStr::from(name.as_str());
                if symbol {
                    Value::StrName(name)
                } else {
                    Value::Str(name)
                }
            }
            kind => {
                let make = KINDS.get(usize::from(kind.wrapping_sub(OBJECT))).ok_or("an unknown kind of value")?;
                make(self.refer(r, kind)?)
            }
        })
    }

    fn values(&mut self, r: &mut Reader<'_>) -> Result<Vec<Value>, String> {
        (0..r.count()?).map(|_| self.value(r)).collect()
    }

    fn roots(&mut self, r: &mut Reader<'_>) -> Result<Roots, String> {
        let mut globals = Vec::new();
        for _ in 0..r.count()? {
            globals.push((r.str()?.to_owned(), self.value(r)?));
        }
        let mut global_scripts = Vec::new();
        for _ in 0..r.count()? {
            global_scripts.push((r.str()?.into(), r.str()?.into()));
        }
        let mut scripts = HashMap::new();
        for _ in 0..r.count()? {
            scripts.insert(r.str()?.into(), self.value(r)?);
        }
        let mut loading_classes = HashMap::new();
        for _ in 0..r.count()? {
            loading_classes.insert(r.str()?.into(), self.object(r, CLASS)?);
        }
        let mut deferred = Vec::new();
        for _ in 0..r.count()? {
            deferred.push((self.value(r)?, self.values(r)?));
        }
        let held = self.values(r)?;
        let (next_id, rng, raw) = (r.iv()?, r.u64_le()?, r.str()?.to_owned());
        Ok(Roots {
            globals,
            global_scripts,
            scripts,
            loading_classes,
            deferred,
            held,
            next_id,
            rng,
            raw,
            class_names: Vec::new(),
            dicts: Vec::new(),
        })
    }

    fn all(mut self, r: &mut Reader<'_>) -> Result<Roots, String> {
        let mut roots = self.roots(r)?;
        let mut at = 0;
        while let Some((g, kind)) = self.objects.all().get(at).cloned() {
            self.read(r, &g)?;
            if kind_of(&g.borrow().kind) != kind {
                return Err("an object of another kind".into());
            }
            at += 1;
        }
        if !r.is_empty() {
            return Err("more than there should be".into());
        }
        self.check_classes()?;
        for (g, parked) in std::mem::take(&mut self.parked) {
            let thread = parked.thread(objects::frame_closure)?;
            lumen_vm::footprint::count(thread.bytes());
            let ObjKind::State(state) = &mut g.borrow_mut().kind else { unreachable!("it was read as one") };
            state.th = Some(Box::new(thread));
        }
        roots.dicts = objects::filling_order(std::mem::take(&mut self.dicts))?;
        roots.class_names = self.class_names.into_values().collect();
        Ok(roots)
    }

    /// Code walks from a class to its bases, which has to end, and finds variables by their numbers.
    fn check_classes(&self) -> Result<(), String> {
        for g in &self.instances {
            // SAFETY: nothing else refers to what was read, and it is not borrowed.
            let instance = unsafe { instance_ref(g) }.ok_or("an object of another kind")?;
            // SAFETY: as above.
            if instance.fields.len() != unsafe { class_ref(&instance.class) }.fields.len() {
                return Err("an object without its variables".into());
            }
        }
        let most = self.classes.len() + self.external.len() + 64;
        for class in &self.classes {
            for outer in [false, true] {
                let mut at = Some(class.clone());
                for _ in 0..most {
                    let Some(g) = at else { break };
                    // SAFETY: nothing else refers to what was read, and it is not borrowed.
                    let k = unsafe { class_ref(&g) };
                    if k.field_map.values().any(|i| *i as usize >= k.fields.len()) {
                        return Err("a class without its variables".into());
                    }
                    at = if outer { k.outer.clone() } else { k.base.clone() };
                }
                if at.is_some() {
                    return Err("a class that is its own base".into());
                }
            }
        }
        Ok(())
    }
}

impl Decode<Runtime> for Loader<'_> {
    fn decode_value(&mut self, r: &mut Reader<'_>) -> Result<Value, String> {
        self.value(r)
    }

    fn decode_data(&mut self, r: &mut Reader<'_>, _: usize) -> Result<GdProto, String> {
        read_proto_data(self, r)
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
    /// Have states refer to `value`, an object of the host, by `name`: whatever it holds is not in them. The
    /// runtime that loads such a state needs a permanent value of the same kind with that name. It is for what
    /// cannot be saved, such as an object that stands for something outside, and for what is the same in all
    /// runtimes.
    pub fn set_permanent(&mut self, name: &str, value: &Value) {
        assert!(value.as_obj().is_some(), "only an object can be permanent");
        self.permanent.set(name, value.clone());
    }

    /// Everything that the scripts have, for [`Runtime::restore_state`] in this or another process: the
    /// globals, the loaded scripts with their static variables, the objects, the functions that wait in an
    /// `await`, the deferred calls and the random number generator. With it go the values `held` that the host
    /// needs again, such as the instances it calls. Nothing changes for the scripts. This fails while one runs.
    ///
    /// What the host itself keeps is not in it: the loader, the hooks and outputs, what scripts may reach, its
    /// limits and tick budgets, and what is in the functions and types of its own. A host object needs
    /// [`lumen_bind::Stored`] or [`Runtime::set_permanent`], otherwise the state cannot be saved, and the
    /// error tells which one it is.
    pub fn save_state(&mut self, held: &[Value]) -> Result<Vec<u8>, StateError> {
        self.check_idle()?;
        let body = Saver::new(self).all(held)?;
        let saved = Saved { language: LANGUAGE, fingerprint: fingerprint(), lumen_version: crate::image::lumen_version(), body: &body };
        Ok(saved.encode()?)
    }

    /// Go on with a `state` of [`Runtime::save_state`]: the values that were held. This runtime has to be made
    /// like the one that was saved: the same functions, modules and classes of the host, by the same names.
    /// What its scripts had until now is gone, and values that the host took from it before belong to nothing
    /// any more; scripts that were loaded are had again from [`crate::compile::load_script`]. If this fails,
    /// nothing has changed.
    ///
    /// Only load what this host has saved itself. A state is checked for damage and for being of the same
    /// version of Lumen, but it holds code for the virtual machine, which one that somebody made up can break.
    pub fn restore_state(&mut self, state: &[u8]) -> Result<Vec<Value>, StateError> {
        self.check_idle()?;
        crate::bind::enter(self);
        let body = Saved::read(state, LANGUAGE, fingerprint(), crate::image::lumen_version())?;
        let mut r = Reader::new(body);
        let read = Loader::new(self, &mut r).and_then(|loader| {
            let objects = r.bytes()?;
            loader.all(&mut Reader::new(objects))
        });
        let roots = match read {
            Ok(roots) => roots,
            Err(why) => {
                crate::obj::collect_garbage();
                return Err(why.into());
            }
        };
        for (dict, entries) in roots.dicts {
            objects::fill(&dict, entries);
        }
        // Code of before that the host still has names its classes by these.
        if self.permanent.is_empty() {
            for (name, &i) in &self.global_map {
                if name.starts_with(CLASS_GLOBAL) {
                    self.globals[i as usize] = Value::Nil;
                }
            }
        }
        for (name, v) in roots.globals {
            self.set_global(&name, v);
        }
        for (name, class) in roots.class_names {
            self.set_global(&name, Value::Class(class));
        }
        self.global_scripts.extend(roots.global_scripts);
        self.scripts = roots.scripts;
        self.loading_classes = roots.loading_classes;
        self.deferred = roots.deferred;
        self.next_id = self.next_id.max(roots.next_id);
        self.rng = roots.rng;
        self.raw = roots.raw;
        crate::obj::collect_garbage();
        Ok(roots.held)
    }

    fn check_idle(&self) -> Result<(), StateError> {
        // SAFETY: the main thread is there as long as the runtime.
        let main = unsafe { &*self.main_th };
        let inside = self.th != self.main_th || self.callee.is_some() || !self.loading.is_empty();
        if inside || main.running() || main.depth() > 0 {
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
        let source = r#"
class_name Damaged
enum Kind { A, B }
class Item:
    extends RefCounted
    signal changed(v)
    var n := 0
    var next
    func _init(p = 0):
        n = p
static var count := 3
var items: Array[Item] = []
var table: Dictionary = {}
var packed := PackedInt32Array([1, 2, 3])
var names := PackedStringArray(["a", "b"])
var points := PackedVector2Array([Vector2(1, 2)])
var at := Vector3(1, 2, 3)
var waiting

func wait(item):
    for i in range(3):
        var v = await item.changed
        count += v

func setup():
    var a := Item.new(1)
    var b := Item.new(2)
    a.next = b
    b.next = a
    items = [a, b]
    var k := 10
    table = {"a": a, [1, {2: 3}]: func(x): return x + k, at: Kind.B}
    a.changed.connect(func(v): count += v + k)
    waiting = wait(a)
    a.changed.emit(1)
    call_deferred("setup_done")

func setup_done():
    pass
"#;
        let new = || {
            let mut rt = Runtime::new();
            crate::host::install(&mut rt);
            rt
        };
        let mut rt = new();
        rt.loader = Some(Box::new(move |p| (p == "t.gd").then(|| source.to_string())));
        crate::bind::enter(&mut rt);
        let class = crate::compile::load_script(&mut rt, "t.gd").unwrap_or_else(|e| panic!("{e}"));
        let Value::Class(g) = &class else { panic!("not a class") };
        let obj = crate::lang::instantiate(&mut rt, g, &[]).expect("instantiate");
        rt.call_method(&obj, "setup", &[]).unwrap_or_else(|e| panic!("{e:?}"));
        let state = rt.save_state(&[obj]).unwrap();
        let saved = Saved::parse(&state).unwrap();
        let mut other = new();
        other.restore_state(&state).unwrap();
        // One that was read is not run: only code that Lumen compiled is safe to run.
        saved.try_other_bytes(1_500, |state| other.restore_state(state));
    }
}
