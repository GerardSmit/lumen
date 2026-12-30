//! Saving all that the scripts of an engine have, to go on with it in another process
//! ([`Engine::save_state`](crate::Engine::save_state), [`Engine::restore_state`](crate::Engine::restore_state)):
//! objects, functions, classes, promises and what is suspended.
//!
//! A state holds everything that can be reached from the globals, the jobs that wait and what the host names.
//! The built-ins are in it by number, with what a script changed about them ([`builtins`]). Functions in Rust are
//! in it by name only: the new engine has them, as its host prepares it like the one before.

use std::collections::VecDeque;
use std::rc::Rc;

use lumen_common::fasthash::{FastMap, FastSet};
use lumen_common::image::saved::{Saved, StateError};
pub(crate) use lumen_common::image::wire::{Reader, Writer};
use lumen_vm::saved::{Graph, Once, Permanent, Places, Seen};

use crate::bigint::JsBigInt;
use crate::bytecode::shared::Template;
use crate::bytecode::shared::JsLang;
use crate::interpreter::{new_scope, Env, Interp, Job};
use crate::lstr::LStr;
use crate::srctext::Src;
use crate::modules::saved::Modules;
use crate::value::{Callable, Exotic, Gc, Object, PackedValue, Property, SymbolData, Value};

mod builtins;
mod functions;
mod natives;
mod objects;

use builtins::{shown_key, Baseline, Pairs};
use objects::{Holder, ScopeParts, Waiting};

const LANGUAGE: &str = "js";

/// Bumped when what is written here changes.
const FORMAT: u64 = 1;

/// The first byte of a value.
const UNDEFINED: u8 = 0;
/// The hole of an array, and a variable that has no value yet.
const EMPTY: u8 = 1;
const NULL: u8 = 2;
const FALSE: u8 = 3;
const TRUE: u8 = 4;
/// A whole number of not too many digits, which most are.
const WHOLE: u8 = 5;
const NUMBER: u8 = 6;
const BIGINT: u8 = 7;
const SYMBOL: u8 = 8;
const TEXT: u8 = 9;
const OBJECT: u8 = 10;

/// What a symbol is.
const WELL_KNOWN: u8 = 0;
/// One of `Symbol.for`.
const REGISTERED: u8 = 1;
const DESCRIBED: u8 = 2;
const PLAIN: u8 = 3;

/// What a state needs to be read by: the encodings of functions, and this one.
fn fingerprint() -> u64 {
    lumen_vm::bytecode::image::fingerprint(u64::from(crate::snapshot::VERSION) | FORMAT << 48)
}

fn lumen_version() -> [u8; 16] {
    lumen_common::aot::version_bytes(crate::precompiled::LUMEN_VERSION)
}

/// What an object is, which follows the first reference to it.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Ordinary,
    Array,
    /// One of the host's, by the number of its name in the state. The engine that loads has it, too.
    Host(u32),
    /// By its number in the [`builtins::Baseline`].
    Builtin(u32),
    /// By the number of its name in the state.
    Permanent(u32),
}

impl Kind {
    fn write(self, w: &mut Writer) {
        let (kind, n) = match self {
            Kind::Ordinary => (0, 0),
            Kind::Array => (1, 0),
            Kind::Host(n) => (2, n),
            Kind::Builtin(n) => (3, n),
            Kind::Permanent(n) => (4, n),
        };
        w.uv(u64::from(n) << 3 | kind);
    }

    fn read(r: &mut Reader<'_>) -> Result<Kind, String> {
        let word = r.uv()?;
        let n = u32::try_from(word >> 3).map_err(|_| "a number out of range")?;
        Ok(match word & 7 {
            0 => Kind::Ordinary,
            1 => Kind::Array,
            2 => Kind::Host(n),
            3 => Kind::Builtin(n),
            4 => Kind::Permanent(n),
            _ => return Err("an unknown kind of object".into()),
        })
    }
}

/// What gets a number in a state.
#[derive(Clone)]
enum Thing {
    Object(Gc, Kind),
    Scope(Env),
}

/// What an object has whatever it is.
pub(crate) struct Contents {
    proto: Option<Gc>,
    extensible: bool,
    /// [`Object::ic_plain`].
    plain: bool,
    constructor: bool,
    props: Vec<(Rc<str>, Property)>,
    elements: Vec<PackedValue>,
}

/// The objects that states refer to by name, which the engine that loads one has, too.
#[derive(Default)]
pub(crate) struct Names {
    /// Those that the host registered with [`crate::Engine::set_permanent`].
    permanent: Permanent<Gc>,
    /// What stands for something in Rust ([`name_host_objects`]).
    host: Vec<(String, Gc)>,
}

impl Names {
    fn of(&self, permanent: bool) -> &[(String, Gc)] {
        if permanent { &self.permanent } else { &self.host }
    }

    pub fn set_permanent(&mut self, name: &str, g: &Gc) {
        self.permanent.set(name, g.clone());
    }
}

/// Give a name to each object that scripts can reach by properties, and that stands for something in Rust: the
/// functions of the host, its classes with their prototypes, objects with data in Rust, and those that have such
/// functions.
pub(crate) fn name_host_objects(i: &mut Interp) -> Result<(), String> {
    let pairs = Pairs::of(i)?;
    let classes = crate::embed_convert::registered_classes(i);
    let prototypes: FastSet<usize> = classes.iter().map(|(_, _, proto)| Gc::as_ptr(proto) as usize).collect();
    let foreign = |g: &Gc| match g.borrow().call {
        Callable::NativeData(_) => true,
        Callable::Native(f) => Baseline::get().internal.name(f).is_none() && pairs.with_code(f).is_none(),
        _ => false,
    };
    let own = pairs.live.iter().enumerate().filter_map(|(n, g)| Some((pairs.name(n as u32).to_owned(), g.clone()?)));
    let mut found: Vec<(String, Gc)> = own.collect();
    let first = found.len();
    let mut seen: FastSet<usize> = found.iter().map(|(_, g)| Gc::as_ptr(g) as usize).collect();
    let mut meet = |found: &mut Vec<_>, name: String, g: &Gc| {
        if seen.insert(Gc::as_ptr(g) as usize) {
            found.push((name, g.clone()));
        }
    };
    let mut host = Vec::new();
    for at in 0.. {
        if at == first {
            for (name, class, proto) in &classes {
                class.as_obj().iter().for_each(|class| meet(&mut found, format!("the class {name}"), class));
                meet(&mut found, format!("the prototype of the class {name}"), proto);
            }
        }
        let Some((name, g)) = found.get(at).cloned() else { break };
        i.materialize(&g);
        let object = g.borrow();
        let mut has_foreign = false;
        for (key, p) in object.props.iter() {
            let parts = if p.accessor() {
                [(p.getter().cloned(), "the getter of "), (p.setter().cloned(), "the setter of ")]
            } else {
                [(Some(p.value()), ""), (None, "")]
            };
            for (v, part) in parts {
                if let Some(Value::Obj(g)) = v {
                    has_foreign |= foreign(&g);
                    meet(&mut found, format!("{part}{}", shown_key(i, &name, &key)), &g);
                }
            }
        }
        if let Some(proto) = &*object.proto {
            meet(&mut found, format!("the prototype of {name}"), proto);
        }
        let has_functions = has_foreign && matches!(object.call, Callable::None) && object.exotic == Exotic::None;
        let of_rust = || prototypes.contains(&(Gc::as_ptr(&g) as usize)) || foreign(&g) || crate::embed_convert::is_unstored(i, &g);
        if at >= first && (has_functions || of_rust()) {
            host.push((name, g.clone()));
        }
    }
    i.names.host = host;
    Ok(())
}

/// Writes a state. An object or a scope that is met gets a number and is written later, so nothing here is
/// recursive but the functions in functions and the literals in literals.
pub(crate) struct Saver<'a> {
    pub i: &'a Interp,
    things: Graph<Thing>,
    pairs: Pairs,
    /// The objects with a name: whether it is a permanent one, and which.
    named: FastMap<usize, (bool, u32)>,
    /// The names that are in the state, and the number there of each.
    names: Vec<(bool, u32)>,
    used: FastMap<(bool, u32), u32>,
    keys: FastMap<Rc<str>, u32>,
    texts: Once,
    symbols: Once,
    sources: Once,
    functions: Once,
    protos: Once,
    templates: Once,
    resolvers: Once,
    /// What has a number by its address only stays where it is as long as somebody has it.
    kept: Vec<Src>,
    kept_texts: Vec<LStr>,
    no_source: Src,
}

impl<'a> Saver<'a> {
    fn new(i: &'a mut Interp) -> Result<Saver<'a>, String> {
        let pairs = Pairs::of(i)?;
        let i = &*i;
        let named = [false, true].into_iter().flat_map(|permanent| {
            let names = i.names.of(permanent).iter().enumerate();
            names.map(move |(n, (_, g))| (Gc::as_ptr(g) as usize, (permanent, n as u32)))
        });
        Ok(Saver {
            i,
            things: Graph::default(),
            pairs,
            named: named.collect(),
            names: Vec::new(),
            used: FastMap::default(),
            keys: FastMap::default(),
            texts: Once::default(),
            symbols: Once::default(),
            sources: Once::default(),
            functions: Once::default(),
            protos: Once::default(),
            templates: Once::default(),
            resolvers: Once::default(),
            kept: Vec::new(),
            kept_texts: Vec::new(),
            no_source: Src::from(Rc::from("")),
        })
    }

    fn kind(&mut self, g: &Gc) -> Kind {
        if let Some(&name) = self.named.get(&(Gc::as_ptr(g) as usize)) {
            let next = self.names.len() as u32;
            let n = *self.used.entry(name).or_insert(next);
            if n == next {
                self.names.push(name);
            }
            return if name.0 { Kind::Permanent(n) } else { Kind::Host(n) };
        }
        match self.pairs.number(g).or_else(|| self.pairs.claim(g)) {
            Some(node) => Kind::Builtin(node),
            None if g.borrow().exotic == Exotic::Array => Kind::Array,
            None => Kind::Ordinary,
        }
    }

    /// A reference to the object `g`: its number and `past`, and what it is if this is the first one.
    fn refer(&mut self, w: &mut Writer, g: &Gc, past: u64) {
        let at = Gc::as_ptr(g) as usize;
        if let Some(id) = self.things.known(at) {
            return w.uv(u64::from(id) + past);
        }
        let kind = self.kind(g);
        w.uv(u64::from(self.things.id(at, || Thing::Object(g.clone(), kind))) + past);
        kind.write(w);
    }

    pub fn object(&mut self, w: &mut Writer, g: &Gc) {
        self.refer(w, g, 0);
    }

    pub fn maybe(&mut self, w: &mut Writer, g: Option<&Gc>) {
        match g {
            Some(g) => self.refer(w, g, 1),
            None => w.uv(0),
        }
    }

    /// A reference to a scope, or to none.
    pub fn env(&mut self, w: &mut Writer, env: Option<&Env>) {
        w.uv(match env {
            None => 0,
            Some(env) if Rc::ptr_eq(env, &self.i.global_env) => 1,
            Some(env) => u64::from(self.things.id(Rc::as_ptr(env) as usize, || Thing::Scope(env.clone()))) + 2,
        });
    }

    /// The key of a property, or another name of the program.
    pub fn key(&mut self, w: &mut Writer, key: &Rc<str>) {
        if let Some(Value::Sym(symbol)) = Interp::is_sym_key(key).then(|| self.i.sym_from_key(key)).flatten() {
            w.uv(1);
            return self.symbol(w, &symbol);
        }
        let next = self.keys.len() as u32;
        match self.keys.get(key) {
            Some(n) => w.uv(u64::from(*n) + 2),
            None => {
                w.uv(0);
                w.str(key);
                self.keys.insert(key.clone(), next);
            }
        }
    }

    fn symbol(&mut self, w: &mut Writer, symbol: &Rc<SymbolData>) {
        let at = Rc::as_ptr(symbol) as usize;
        if self.symbols.refer(w, at) {
            return;
        }
        self.symbols.add(at);
        let known = self.i.wk_syms.iter().position(|(_, v, _)| matches!(v, Value::Sym(known) if Rc::ptr_eq(known, symbol)));
        if let Some(n) = known {
            w.u8(WELL_KNOWN);
            w.usize(n);
        } else if let Some(key) = crate::interpreter::sym_for_key_of(symbol) {
            w.u8(REGISTERED);
            w.str(&key);
        } else {
            w.u8(if symbol.description.is_some() { DESCRIBED } else { PLAIN });
            symbol.description.iter().for_each(|description| w.str(description));
        }
    }

    pub fn value(&mut self, w: &mut Writer, v: &Value) {
        match v {
            Value::Undefined => w.u8(UNDEFINED),
            Value::Empty => w.u8(EMPTY),
            Value::Null => w.u8(NULL),
            Value::Bool(b) => w.u8(if *b { TRUE } else { FALSE }),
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
            Value::BigInt(_) => {
                let (negative, words) = v.bigint_words().expect("it is a big number");
                w.u8(BIGINT);
                w.bool(negative);
                w.usize(words.len());
                words.iter().for_each(|word| w.u64_le(*word));
            }
            Value::Sym(symbol) => {
                w.u8(SYMBOL);
                self.symbol(w, symbol);
            }
            Value::Str(text) => {
                w.u8(TEXT);
                let at = text.core().address();
                if !self.texts.refer(w, at) {
                    w.str(text.as_str());
                    self.kept_texts.push(text.clone());
                    self.texts.add(at);
                }
            }
            Value::Obj(g) => {
                w.u8(OBJECT);
                self.object(w, g);
            }
        }
    }

    pub fn values(&mut self, w: &mut Writer, values: &[Value]) {
        w.usize(values.len());
        values.iter().for_each(|v| self.value(w, v));
    }

    /// What the interpreter itself refers to, and `held`.
    fn roots(&mut self, w: &mut Writer, held: &[Value]) {
        let i = self.i;
        self.scope(w, &i.global_env);
        let changed: Vec<_> = (0..self.pairs.len() as u32).filter(|node| self.pairs.changed(i, *node)).collect();
        w.usize(changed.len());
        for node in changed {
            let g = self.pairs.live[node as usize].clone().expect("one that is changed");
            self.object(w, &g);
        }
        self.values(w, held);
        w.usize(i.microtasks.len());
        for job in &i.microtasks {
            for v in [&job.handler, &job.result, &job.value, &job.context.unpack()] {
                self.value(w, v);
            }
            w.bool(job.fulfilled);
            w.u8(job.kind);
            w.uv(job.idx.into());
        }
        let mut rejections: Vec<_> = i.unhandled_rejections.values().collect();
        rejections.sort_by_key(|(_, _, number, _)| *number);
        w.usize(rejections.len());
        for (promise, reason, ..) in rejections {
            self.value(w, promise);
            self.value(w, reason);
        }
        self.values(w, i.late_handled_rejections.as_deref().unwrap_or_default());
        let errors: Vec<_> = i.task_errors.iter().flatten().map(|(error, _)| error.clone()).collect();
        self.values(w, &errors);
        self.value(w, &i.async_context);
        let mut names: Vec<_> = i.global_var_names.iter().collect();
        names.sort();
        w.usize(names.len());
        names.iter().for_each(|name| w.str(name));
        w.uv(i.accessor_seq);
        w.uv(crate::ir::compilations().into());
        w.uv(i.module_async_seq);
        crate::modules::saved::save(self, w);
    }

    fn all(mut self, held: &[Value]) -> Result<Vec<u8>, String> {
        let mut w = Writer::new();
        self.roots(&mut w, held);
        while let Some(thing) = self.things.next() {
            match thing {
                Thing::Object(g, kind) => {
                    self.object_whole(&mut w, &g, kind).map_err(|why| format!("cannot save {}: {why}", self.way()))?;
                }
                Thing::Scope(env) => self.scope(&mut w, &env),
            }
        }
        let mut all = Writer::new();
        all.u64_le(Baseline::get().hash);
        all.usize(self.names.len());
        for &(permanent, n) in &self.names {
            all.bool(permanent);
            all.str(&self.i.names.of(permanent)[n as usize].0);
        }
        all.bytes(&w.finish());
        Ok(all.finish())
    }

    /// How scripts reach what is written now.
    fn way(&self) -> String {
        let Some(now) = self.things.now() else { return "a value".into() };
        let path = self.things.path(now);
        let first = match path[0] {
            Thing::Scope(_) => "a scope".to_owned(),
            thing @ Thing::Object(g, kind) => self.name_of(*kind).unwrap_or_else(|| {
                let global = self.i.global_env.borrow();
                let variable = global.vars.iter().find(|(_, b)| matches!(&b.value, Value::Obj(v) if Gc::ptr_eq(v, g)));
                variable.map_or_else(|| format!("{} of the host", what(thing)), |(name, _)| name.to_string())
            }),
        };
        path.windows(2).fold(first, |way, step| match step[1] {
            Thing::Object(_, kind) => self.name_of(*kind).unwrap_or_else(|| objects::step(self.i, way, step[0], step[1])),
            Thing::Scope(_) => objects::step(self.i, way, step[0], step[1]),
        })
    }

    fn name_of(&self, kind: Kind) -> Option<String> {
        match kind {
            Kind::Builtin(node) => Some(self.pairs.name(node).to_owned()),
            Kind::Host(n) | Kind::Permanent(n) => {
                let (permanent, n) = self.names[n as usize];
                Some(self.i.names.of(permanent)[n as usize].0.clone())
            }
            Kind::Ordinary | Kind::Array => None,
        }
    }
}

/// What a thing is, for messages.
fn what(thing: &Thing) -> &'static str {
    match thing {
        Thing::Object(_, Kind::Array) => "an array",
        Thing::Object(g, _) if g.borrow().call.is_fn() => "a function",
        Thing::Object(..) => "an object",
        Thing::Scope(_) => "a scope",
    }
}

/// What the interpreter itself refers to in a state that was read.
struct Roots {
    global: ScopeParts,
    held: Vec<Value>,
    microtasks: VecDeque<Job>,
    rejections: Vec<(Value, Value)>,
    late_handled: Vec<Value>,
    task_errors: Vec<Value>,
    async_context: Value,
    global_var_names: Vec<String>,
    accessor_seq: u64,
    compilations: u32,
    module_async_seq: u64,
    modules: Modules,
}

/// What is done to the interpreter once a whole state was read.
type Later = Box<dyn FnOnce(&mut Interp)>;

/// Reads a state, into objects that nothing else refers to yet.
pub(crate) struct Loader<'a> {
    pub i: &'a mut Interp,
    things: Places<Thing>,
    pairs: Pairs,
    /// The built-ins that this realm did not have any more.
    made: Vec<u32>,
    /// What the built-ins and the objects of the host are to be like.
    changed: FastMap<u32, Contents>,
    pending: Vec<(Gc, Contents)>,
    /// The objects with a name that the state refers to, and whether it is a permanent one.
    names: Vec<(bool, Gc)>,
    keys: Vec<Rc<str>>,
    texts: Seen<Value>,
    symbols: Seen<Rc<SymbolData>>,
    sources: Seen<Src>,
    functions: Seen<Rc<crate::ast::Function>>,
    protos: Seen<Rc<lumen_vm::bytecode::Proto<JsLang>>>,
    templates: Seen<Rc<Template>>,
    resolvers: Seen<Rc<crate::eval::promise_fast::ResolverCell>>,
    /// The suspended bodies, whose functions are only there at the end.
    parked: Vec<(Holder, Waiting)>,
    later: Vec<Later>,
    no_source: Src,
}

impl<'a> Loader<'a> {
    fn new(i: &'a mut Interp, r: &mut Reader<'_>) -> Result<Loader<'a>, String> {
        let pairs = Pairs::of(i)?;
        if r.u64_le()? != Baseline::get().hash {
            return Err("the state was saved by another build of Lumen".into());
        }
        let host: FastMap<_, _> = i.names.host.iter().map(|(name, g)| (&**name, g)).collect();
        let mut names = Vec::new();
        for _ in 0..r.count()? {
            let (permanent, name) = (r.bool()?, r.str()?);
            let g = match permanent {
                true => i.names.permanent.needed(name)?,
                false => *host.get(name).ok_or_else(|| format!("the state needs {name} of the host, which this engine does not have or `Engine::name_host_objects` did not find"))?,
            };
            names.push((permanent, g.clone()));
        }
        Ok(Loader {
            i,
            things: Places::default(),
            pairs,
            made: Vec::new(),
            changed: FastMap::default(),
            pending: Vec::new(),
            names,
            keys: Vec::new(),
            texts: Seen::default(),
            symbols: Seen::default(),
            sources: Seen::default(),
            functions: Seen::default(),
            protos: Seen::default(),
            templates: Seen::default(),
            resolvers: Seen::default(),
            parked: Vec::new(),
            later: Vec::new(),
            no_source: Src::from(Rc::from("")),
        })
    }

    fn thing(&mut self, r: &mut Reader<'_>, id: u64) -> Result<Gc, String> {
        let id = u32::try_from(id).map_err(|_| "a reference to nothing")?;
        if id as usize == self.things.all().len() {
            let kind = Kind::read(r)?;
            let named = |n: u32, permanent| self.names.get(n as usize).filter(|name| name.0 == permanent).map(|name| name.1.clone());
            let g = match kind {
                Kind::Ordinary => Object::new(None),
                Kind::Array => Object::new_array_from_vec(Some(self.i.array_proto.clone()), Vec::new()),
                Kind::Host(n) => named(n, false).ok_or("a name that there is none of")?,
                Kind::Permanent(n) => named(n, true).ok_or("a name that there is none of")?,
                Kind::Builtin(node) => self.pairs.partner(node, &mut self.made)?,
            };
            self.things.at(id, || Thing::Object(g.clone(), kind))?;
            return Ok(g);
        }
        match self.things.get(id) {
            Some(Thing::Object(g, _)) => Ok(g.clone()),
            _ => Err("a reference to nothing".into()),
        }
    }

    pub fn object(&mut self, r: &mut Reader<'_>) -> Result<Gc, String> {
        let id = r.uv()?;
        self.thing(r, id)
    }

    pub fn maybe(&mut self, r: &mut Reader<'_>) -> Result<Option<Gc>, String> {
        match r.uv()? {
            0 => Ok(None),
            id => self.thing(r, id - 1).map(Some),
        }
    }

    pub fn env(&mut self, r: &mut Reader<'_>) -> Result<Option<Env>, String> {
        let id = match r.uv()? {
            0 => return Ok(None),
            1 => return Ok(Some(self.i.global_env.clone())),
            id => u32::try_from(id - 2).map_err(|_| "a reference to nothing")?,
        };
        match self.things.at(id, || Thing::Scope(new_scope(None)))? {
            Thing::Scope(env) => Ok(Some(env.clone())),
            Thing::Object(..) => Err("a reference to something else".into()),
        }
    }

    pub fn key(&mut self, r: &mut Reader<'_>) -> Result<Rc<str>, String> {
        match r.usize()? {
            0 => {
                let key = Rc::<str>::from(r.str()?);
                self.keys.push(key.clone());
                Ok(key)
            }
            1 => Ok(Rc::from(self.symbol(r)?.key.as_str())),
            n => self.keys.get(n - 2).cloned().ok_or_else(|| "a reference to nothing".into()),
        }
    }

    fn symbol(&mut self, r: &mut Reader<'_>) -> Result<Rc<SymbolData>, String> {
        if let Some(symbol) = self.symbols.refer(r)? {
            return Ok(symbol);
        }
        let symbol = match r.u8()? {
            WELL_KNOWN => match self.i.wk_syms.get(r.usize()?) {
                Some((_, Value::Sym(symbol), _)) => symbol.clone(),
                _ => return Err("a symbol that there is none of".into()),
            },
            REGISTERED => {
                let key = r.str()?;
                match crate::interpreter::sym_for_get(key) {
                    Some(symbol) => symbol,
                    None => {
                        let symbol = self.new_symbol(Some(key));
                        let entry = (key.to_owned(), symbol.clone());
                        self.later.push(Box::new(move |_| crate::interpreter::sym_for_insert(entry.0, entry.1)));
                        symbol
                    }
                }
            }
            DESCRIBED => self.new_symbol(Some(r.str()?)),
            PLAIN => self.new_symbol(None),
            _ => return Err("an unknown kind of symbol".into()),
        };
        Ok(self.symbols.add(symbol))
    }

    fn new_symbol(&mut self, description: Option<&str>) -> Rc<SymbolData> {
        match self.i.new_symbol(description.map(Rc::from)) {
            Value::Sym(symbol) => symbol,
            _ => unreachable!("a new symbol"),
        }
    }

    pub fn value(&mut self, r: &mut Reader<'_>) -> Result<Value, String> {
        Ok(match r.u8()? {
            UNDEFINED => Value::Undefined,
            EMPTY => Value::Empty,
            NULL => Value::Null,
            FALSE => Value::Bool(false),
            TRUE => Value::Bool(true),
            WHOLE => Value::Num(r.iv()? as f64),
            // The bits of some others mean something else in the engine.
            NUMBER => Value::Num(Some(r.f64()?).filter(|n| !n.is_nan()).unwrap_or(f64::NAN)),
            BIGINT => {
                let negative = r.bool()?;
                let words = (0..r.count()?).map(|_| r.u64_le()).collect::<Result<Vec<_>, _>>()?;
                Value::BigInt(JsBigInt::from_words(negative, words))
            }
            SYMBOL => Value::Sym(self.symbol(r)?),
            TEXT => match self.texts.refer(r)? {
                Some(text) => text,
                None => self.texts.add(Value::str(r.str()?)),
            },
            OBJECT => Value::Obj(self.object(r)?),
            _ => return Err("an unknown kind of value".into()),
        })
    }

    pub fn values(&mut self, r: &mut Reader<'_>) -> Result<Vec<Value>, String> {
        (0..r.count()?).map(|_| self.value(r)).collect()
    }

    fn roots(&mut self, r: &mut Reader<'_>) -> Result<Roots, String> {
        let global = self.scope(r)?;
        for _ in 0..r.count()? {
            self.object(r)?;
        }
        let held = self.values(r)?;
        let mut microtasks = VecDeque::new();
        for _ in 0..r.count()? {
            let (handler, result, value) = (self.value(r)?, self.value(r)?, self.value(r)?);
            let context = PackedValue::pack(self.value(r)?);
            microtasks.push_back(Job { handler, result, value, context, fulfilled: r.bool()?, kind: r.u8()?, idx: r.u32()? });
        }
        let rejections = (0..r.count()?).map(|_| Ok((self.value(r)?, self.value(r)?))).collect::<Result<_, String>>()?;
        Ok(Roots {
            global,
            held,
            microtasks,
            rejections,
            late_handled: self.values(r)?,
            task_errors: self.values(r)?,
            async_context: self.value(r)?,
            global_var_names: (0..r.count()?).map(|_| r.str().map(str::to_owned)).collect::<Result<_, _>>()?,
            accessor_seq: r.uv()?,
            compilations: r.u32()?,
            module_async_seq: r.uv()?,
            modules: Modules::read(self, r)?,
        })
    }

    /// Read everything, and only then change the interpreter.
    fn all(mut self, r: &mut Reader<'_>) -> Result<Vec<Value>, String> {
        let roots = self.roots(r)?;
        let mut at = 0;
        while let Some(thing) = self.things.get(at).cloned() {
            match thing {
                Thing::Object(g, kind) => self.object_whole(r, &g, kind)?,
                Thing::Scope(env) => self.scope(r)?.give(&env),
            }
            at += 1;
        }
        if !r.is_empty() {
            return Err("more than there should be".into());
        }
        self.wake()?;
        // What the scripts of the state did not change is like in a new realm.
        let i = &*self.i;
        let mut todo: Vec<_> = (0..self.pairs.len() as u32).filter(|node| self.pairs.changed(i, *node)).collect();
        loop {
            todo.append(&mut self.made);
            let Some(node) = todo.pop() else { break };
            if !self.changed.contains_key(&node) {
                let contents = self.pairs.first_contents(i, node, &mut self.made)?;
                self.changed.insert(node, contents);
            }
        }
        for (node, contents) in std::mem::take(&mut self.changed) {
            contents.replace(self.pairs.live[node as usize].as_ref().expect("one of the realm"));
        }
        self.pending.drain(..).for_each(|(g, contents)| contents.replace(&g));
        let i = &mut *self.i;
        // Each namespace that is left gets its exports again.
        i.module_ns.clear();
        for change in self.later {
            change(i);
        }
        Ok(roots.give(i))
    }
}

impl Roots {
    fn give(self, i: &mut Interp) -> Vec<Value> {
        // What goes only does so when nothing is borrowed any more.
        let old = std::mem::take(&mut i.global_env.borrow_mut().vars);
        self.global.give(&i.global_env.clone());
        let old = (old, std::mem::replace(&mut i.microtasks, self.microtasks), std::mem::take(&mut i.unhandled_rejections));
        let realm = Gc::as_ptr(&i.global) as usize;
        for (promise, reason) in self.rejections {
            if let Value::Obj(g) = &promise {
                let at = Gc::as_ptr(g) as usize;
                i.unhandled_rejections.insert(at, (promise, reason, crate::eval::next_rejection(), realm));
            }
        }
        if let Some(handled) = &mut i.late_handled_rejections {
            *handled = self.late_handled;
        }
        let global = Value::Obj(i.global.clone());
        if let Some(errors) = &mut i.task_errors {
            *errors = self.task_errors.into_iter().map(|error| (error, global.clone())).collect();
        }
        i.async_context = self.async_context;
        i.global_var_names = self.global_var_names.into_iter().collect();
        i.accessor_seq = i.accessor_seq.max(self.accessor_seq);
        i.module_async_seq = i.module_async_seq.max(self.module_async_seq);
        self.modules.give(i);
        crate::ir::skip_compilations(self.compilations);
        i.template_cache.clear();
        i.last_script.clear();
        i.ta_cache_clear();
        crate::value::bump_proto_epoch();
        drop(old);
        self.held
    }
}

/// An error where the state of `i` is not all in its objects, or belongs to something outside.
fn check(i: &Interp) -> Result<(), String> {
    if i.depth != 0 || !i.fn_frames.is_empty() || i.pending_tail.is_some() || !i.using_stack.is_empty() {
        return Err("a script is running".into());
    }
    let waits = !i.pending_timers.is_empty() || !i.pending_async_waits.is_empty() || !i.pending_async_module_imports.is_empty();
    let reasons = [
        (i.multi_realm() || !i.shadow_realms.is_empty() || i.global_proxy.is_some(), "an engine with more than one realm cannot be saved"),
        (waits, "a timer or an import of the engine is not done yet"),
        (i.promise_hooks.is_some() || i.multiple_resolves_hook.is_some(), "an engine with hooks on promises cannot be saved"),
        (i.deferred_microtask_queue.as_ref().is_some_and(|queue| !queue.borrow().is_empty()), "the host has not run all jobs yet"),
    ];
    let reason = reasons.into_iter().find(|(found, _)| *found).map(|(_, why)| why);
    reason.or_else(|| crate::modules::saved::unsaved(i)).map_or(Ok(()), |why| Err(why.into()))
}

pub(crate) fn save(i: &mut Interp, held: &[Value]) -> Result<Vec<u8>, StateError> {
    check(i)?;
    i.gc_collect_cycles();
    // What a registry has to tell of the objects that are gone is among the jobs from here on.
    i.weak_checkpoint();
    let body = Saver::new(i)?.all(held)?;
    let saved = Saved { language: LANGUAGE, fingerprint: fingerprint(), lumen_version: lumen_version(), body: &body };
    Ok(saved.encode()?)
}

pub(crate) fn restore(i: &mut Interp, state: &[u8]) -> Result<Vec<Value>, StateError> {
    check(i)?;
    let body = Saved::read(state, LANGUAGE, fingerprint(), lumen_version())?;
    let symbols = i.sym_counter;
    let mut r = Reader::new(body);
    let read = Loader::new(i, &mut r).and_then(|loader| loader.all(&mut Reader::new(r.bytes()?)));
    if read.is_err() {
        i.sym_registry.retain(|id, _| *id <= symbols);
        i.sym_counter = symbols;
    }
    i.gc_collect_cycles();
    Ok(read?)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whatever is in a state, reading it ends with an engine or an error.
    #[test]
    fn a_state_with_other_bytes_is_read_or_refused() {
        let source = r"
            class A { #p = 1; static s = [1, , 3]; x = 5; get p() { return this.#p } static { this.q = Symbol('q') } }
            class B extends A { constructor() { super(); this.m = new Map([[this, 1], ['k', { v: [1.5, 2n] }]]) } }
            const b = new B(), set = new Set([1, 2]), walk = set.values(); walk.next(); Array.prototype.more = x => x;
            function* g(n) { try { for (const x of [1, 2, 3]) yield* [x, n] } finally { n++ } } const it = g(b); it.next(); it.next();
            let open; async function wait() { const v = await new Promise(r => { open = r }); return v + n } let n = 1; const p = wait().then(v => { n = v });
            async function* ag() { yield 1; await p; yield 2 } const steps = ag(); steps.next(); steps.next();
            const args = (function (a, b) { return arguments })(1, 2), date = new Date(0), re = /a(?<b>c)/g, bytes = new Uint8Array([1, 2, 3]), view = new DataView(bytes.buffer, 1);
            const proxy = new Proxy({}, { get: () => 1 }), ref = new WeakRef(b), weak = new WeakMap([[b, args]]), bound = g.bind(null, 1), tag = (s => s)`a${1}b`;
            const day = globalThis.Temporal && Temporal.PlainDate.from('2026-02-28'), error = new Error('e', { cause: b }), helper = [1, 2, 3].values().map(x => x); helper.next();";
        let test = std::thread::Builder::new().stack_size(64 << 20).spawn(move || {
            let mut engine = crate::Engine::new();
            assert!(engine.eval_value(source).unwrap().is_ok());
            let state = engine.save_state(&[]).unwrap();
            let saved = Saved::parse(&state).unwrap();
            engine.restore_state(&state).unwrap();
            // One that was read is not run: only code that Lumen compiled is safe to run.
            saved.try_other_bytes(3_000, |state| engine.restore_state(state));
        });
        test.unwrap().join().unwrap();
    }

    #[test]
    fn saving_is_no_collection_that_a_program_hears_of() {
        let mut engine = crate::Engine::new();
        engine.interp.host_state.put(crate::gc_log::GcObserver::new(Value::Undefined));
        let state = engine.save_state(&[]).unwrap();
        engine.restore_state(&state).unwrap();
        assert!(engine.interp.microtasks.is_empty());
        let observer = engine.interp.host_state.get::<crate::gc_log::GcObserver>().unwrap();
        assert!(observer.events.is_empty() && !observer.queued);
    }

    /// A source of which only the lines are known tells where its code is as before.
    #[test]
    fn a_line_table_of_its_own_stays() {
        use crate::interpreter::stack_trace::LineTable;
        let i = Interp::new();
        let (bare, whole) = (Src::from(Rc::<str>::from("    ")), Src::from(Rc::<str>::from("a\nb")));
        i.register_source(&bare, Some("bare.js"), Some(0), 0, Some(Rc::new(LineTable::build("a\nb\nc"))));
        i.register_source(&whole, Some("whole.js"), Some(0), 0, Some(Rc::new(LineTable::build("a\nb"))));
        assert!(i.source_facts(&whole).table.is_none());
        let facts = i.source_facts(&bare);
        assert!(facts.table.is_some());
        let other = Interp::new();
        let copy = Src::from(Rc::<str>::from("    "));
        other.set_source_facts(&copy, facts);
        assert_eq!(other.source_facts(&copy).table, i.source_facts(&bare).table);
    }

    #[test]
    fn a_registry_of_symbols_is_kept() {
        let mut engine = crate::Engine::new();
        assert!(engine.eval_value("var s = Symbol.for('mine')").unwrap().is_ok());
        crate::interpreter::sym_for_apart(|| drop(crate::Engine::new()));
        assert!(matches!(engine.eval_value("s === Symbol.for('mine')"), Ok(Ok(Value::Bool(true)))));
    }
}
