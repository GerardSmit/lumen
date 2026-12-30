//! Reading a state. Everything is made new first and only put into the interpreter once all of it is there.

use std::any::{Any, TypeId};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use lumen_common::fasthash::{FastMap, FastSet};
use lumen_common::image::wire::Reader;
use lumen_vm::bytecode::image::Decode;
use lumen_vm::bytecode::saved::{closure_in, Parked};
use lumen_vm::bytecode::Closure;
use lumen_vm::saved::{Places, Seen};

use super::anchors::{self, Anchors};
use super::write::LAYOUTS;
use super::*;
use crate::bytecode::Code;
use crate::dict::PyDict;
use crate::image::Codes;
use crate::object::*;
use crate::shared::{PyProto, PyThread};
use crate::vm::{dict_del_str, dict_get_str, dict_set_str, Frame};

/// What a reference has to be to.
#[derive(Clone, Copy)]
pub(crate) enum Want {
    Str,
    Tuple,
    List,
    Dict,
    Set,
    Bytes,
    Cell,
    Type,
    Function,
    Exception,
    Opaque(TypeId),
}

/// A dict or set whose entries have yet to be put in.
struct Pending {
    dict: Obj,
    entries: Vec<(Value, Value)>,
    /// It is one that the interpreter has: the entries go in at the very end.
    anchored: bool,
    hashed: Vec<(i64, Value, Value)>,
    started: bool,
    /// A key has a `__hash__` of a script, which is called once everything is there.
    deferred: bool,
}

struct Thread {
    generator: Obj,
    thread: Parked<Interp>,
}

/// What the interpreter itself refers to.
#[derive(Default)]
struct Roots {
    next_id: usize,
    recursion_limit: usize,
    int_max_str_digits: usize,
    main_ident: u64,
    path_set: bool,
    script_dir: String,
    sources: Vec<(String, Vec<String>)>,
    held: Vec<Value>,
    main: Option<Obj>,
    context: Option<Value>,
    atexit: Vec<(Value, Vec<Value>, Vec<(Obj, Value)>)>,
    search_path: Vec<Value>,
    codec_cache: Vec<(String, Value)>,
    codec_errors: Vec<(String, Value)>,
    builtin_errors_ready: bool,
    encodings_imported: bool,
    field_limit: Option<i64>,
    collects: bool,
    thresholds: [usize; lumen_vm::collect::generations::GENERATIONS],
    fork_hooks: [Vec<Value>; 3],
    switch_interval_us: u64,
    default_timeout: Option<f64>,
    weak_zones: Option<Value>,
    strong_zones: Vec<(Value, Value)>,
}

pub(crate) struct Loader<'a> {
    pub(crate) it: &'a mut Interp,
    used: Vec<(Obj, Option<i64>)>,
    objects: Places<Obj>,
    /// The first of them, which are filled instead of new ones.
    filled: FastSet<usize>,
    names: Seen<Obj>,
    codes: Codes,
    checks: Vec<(Obj, Want)>,
    dicts: Vec<Pending>,
    /// The place in `dicts` of each frozenset, which has to be filled before its hash is taken.
    frozen: FastMap<usize, usize>,
    lists: Vec<(Obj, Vec<Value>)>,
    stores: Vec<(Obj, Vec<u8>)>,
    opaques: Vec<(Obj, Box<dyn Any>)>,
    threads: Vec<Thread>,
    /// The numbers that `id` told of the new objects.
    numbers: Vec<(Obj, i64)>,
    /// Those of objects that the interpreter has already.
    numbers_here: Vec<(Obj, i64)>,
    /// The numbers that those had, and what `id` added to them.
    numbers_before: Vec<(Obj, u32)>,
    shift_before: i64,
    /// The objects with a class and attributes.
    instances: Vec<Obj>,
    unfinalized: Vec<Obj>,
    weak: Vec<(Obj, Obj, u32)>,
    /// Whether the weak reference that is read has given its hash, and those that have.
    is_hashed: bool,
    hashed: Vec<Obj>,
    /// The identifier that the main thread had when the state was saved.
    main_ident: u64,
}

/// How many numbers there are for objects: far fewer than would fit, for all that come later.
const MOST_NUMBERS: i64 = 1 << 31;

fn address(o: &Obj) -> usize {
    Obj::as_ptr(o) as usize
}

/// An empty object for what is filled later. No finalizer runs for it if it is never finished.
fn placeholder() -> Obj {
    let o = Object::new(Kind::Instance);
    o.gc.slot.flags.set(o.gc.slot.flags.get() | GC_FINALIZED);
    o
}

fn set_kind(o: &Obj, kind: Kind) {
    // SAFETY: nothing has a borrow of an object that is being loaded.
    unsafe { (*o.gc_box().as_ptr()).kind = kind };
}

fn is_a(o: &Obj, want: Want) -> bool {
    match (want, &o.kind) {
        (Want::Str, Kind::Str(_))
        | (Want::Tuple, Kind::Tuple(_))
        | (Want::List, Kind::List(_))
        | (Want::Dict, Kind::Dict(_))
        | (Want::Set, Kind::Set(_) | Kind::FrozenSet(_))
        | (Want::Bytes, Kind::Bytes(_) | Kind::ByteArray(_))
        | (Want::Cell, Kind::Cell(_))
        | (Want::Type, Kind::Type(_))
        | (Want::Function, Kind::Function(_))
        | (Want::Exception, Kind::Exception(_)) => true,
        (Want::Opaque(id), Kind::Opaque(c)) => c.try_borrow().is_ok_and(|b| (**b).type_id() == id),
        _ => false,
    }
}

impl<'a> Loader<'a> {
    pub(super) fn load(it: &'a mut Interp, body: &[u8]) -> Result<Vec<Value>, String> {
        let mut r = Reader::new(body);
        for _ in 0..r.count()? {
            let name = r.str()?;
            if !anchors::module_names(it).iter().any(|m| m == name) && crate::builtins::modules::builtin_module(it, name).is_none() {
                return Err(format!("the state needs the module '{name}', which this interpreter does not have"));
            }
        }
        let used: Vec<(&str, Option<i64>)> = (0..r.count()?).map(|_| Ok((r.str()?, read_number(&mut r)?))).collect::<Result<_, String>>()?;
        let filled: Vec<&str> = (0..r.count()?).map(|_| r.str()).collect::<Result<_, _>>()?;
        for name in used.iter().map(|(name, _)| *name).chain(filled.iter().copied()) {
            anchors::make(it, name);
        }
        let anchors = Anchors::of(it);
        let missing = |name: &str| format!("the state needs {name}, which this interpreter does not have");
        let used = used
            .into_iter()
            .map(|(name, number)| match anchors.get(name) {
                Some(o) => Ok((o.clone(), number)),
                // Those are the same in all interpreters.
                None => anchors::service(name).map(|o| (o, None)).ok_or_else(|| missing(name)),
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut objects = Places::default();
        for (i, name) in filled.iter().enumerate() {
            let target = anchors.filled.iter().find(|(known, _)| known == name).map(|(_, o)| o);
            let target = target.or_else(|| anchors.get(name)).ok_or_else(|| missing(name))?.clone();
            objects.at(i as u32, || target)?;
        }
        let mut loader = Loader {
            filled: objects.all().iter().map(address).collect(),
            shift_before: it.id_shift,
            it,
            used,
            objects,
            names: Seen::default(),
            codes: Codes::default(),
            checks: Vec::new(),
            dicts: Vec::new(),
            frozen: FastMap::default(),
            lists: Vec::new(),
            stores: Vec::new(),
            opaques: Vec::new(),
            threads: Vec::new(),
            numbers: Vec::new(),
            numbers_here: Vec::new(),
            numbers_before: Vec::new(),
            instances: Vec::new(),
            unfinalized: Vec::new(),
            weak: Vec::new(),
            is_hashed: false,
            hashed: Vec::new(),
            main_ident: 0,
        };
        let mut body = Reader::new(r.bytes()?);
        let r = &mut body;
        let mut roots = loader.roots(r)?;
        let mut at = 0;
        while let Some(o) = loader.objects.get(at).cloned() {
            if (at as usize) < filled.len() {
                loader.contents(r, &o)?;
            } else {
                loader.object(r, &o)?;
            }
            at += 1;
        }
        if let Some(id) = r.u32()?.checked_sub(1) {
            let main = loader.objects.get(id).cloned().ok_or("a reference to nothing")?;
            loader.checks.push((main.clone(), Want::Dict));
            roots.main = Some(main);
        }
        let classes: Vec<Obj> = (0..r.count()?)
            .map(|_| {
                let id = r.u32()?;
                loader.objects.get(id).cloned().ok_or_else(|| "a reference to nothing".to_owned())
            })
            .collect::<Result<_, _>>()?;
        if !r.is_empty() {
            return Err("bytes after the state".into());
        }
        loader.checks.extend(classes.iter().map(|c| (c.clone(), Want::Type)));
        loader.check()?;
        loader.fill()?;
        loader.start()?;
        loader.forget_hashes();
        loader.number()?;
        if let Err(why) = loader.rehash() {
            loader.undo_numbers();
            return Err(why);
        }
        Ok(loader.commit(roots, classes, &anchors))
    }

    fn roots(&mut self, r: &mut Reader<'_>) -> Result<Roots, String> {
        let mut roots = Roots {
            next_id: r.usize()?,
            recursion_limit: r.usize()?.clamp(1, 200_000),
            int_max_str_digits: r.usize()?,
            main_ident: r.u64_le()?,
            path_set: r.bool()?,
            script_dir: r.str()?.to_owned(),
            ..Roots::default()
        };
        self.main_ident = roots.main_ident;
        for _ in 0..r.count()? {
            let name = r.str()?.to_owned();
            let lines = (0..r.count()?).map(|_| r.str().map(str::to_owned)).collect::<Result<_, _>>()?;
            roots.sources.push((name, lines));
        }
        roots.held = self.values(r)?;
        roots.context = self.opt(r)?;
        for _ in 0..r.count()? {
            let f = self.value(r)?;
            let args = self.values(r)?;
            let kw = self.pairs(r)?;
            roots.atexit.push((f, args, kw));
        }
        roots.search_path = self.values(r)?;
        for errors in [false, true] {
            for _ in 0..r.count()? {
                let name = r.str()?.to_owned();
                let v = self.value(r)?;
                if errors { &mut roots.codec_errors } else { &mut roots.codec_cache }.push((name, v));
            }
        }
        roots.builtin_errors_ready = r.bool()?;
        roots.encodings_imported = r.bool()?;
        roots.weak_zones = self.opt(r)?;
        for _ in 0..r.count()? {
            roots.strong_zones.push((self.value(r)?, self.value(r)?));
        }
        roots.field_limit = if r.bool()? { Some(r.iv()?) } else { None };
        roots.collects = r.bool()?;
        for n in &mut roots.thresholds {
            *n = r.usize()?;
        }
        for hooks in &mut roots.fork_hooks {
            *hooks = self.values(r)?;
        }
        roots.switch_interval_us = r.u64_le()?.max(1);
        roots.default_timeout = if r.bool()? { Some(r.f64()?) } else { None };
        Ok(roots)
    }

    fn place(&mut self, id: u32) -> Result<Obj, String> {
        self.objects.at(id, placeholder).cloned()
    }

    pub(crate) fn value(&mut self, r: &mut Reader<'_>) -> Result<Value, String> {
        Ok(match r.u8()? {
            V_UNBOUND => Value::Unbound,
            V_NONE => Value::None,
            V_NOT_IMPLEMENTED => Value::NotImplemented,
            V_ELLIPSIS => Value::Ellipsis,
            V_FALSE => Value::Bool(false),
            V_TRUE => Value::Bool(true),
            V_INT => Value::Int(r.iv()?),
            V_FLOAT => Value::Float(r.f64()?),
            V_OBJECT => {
                let id = r.u32()?;
                Value::Obj(self.place(id)?)
            }
            V_ANCHOR => Value::Obj(self.used.get(r.usize()?).ok_or("a reference to nothing")?.0.clone()),
            V_NAME => Value::Obj(match self.names.refer(r)? {
                Some(name) => name,
                None => {
                    let text = r.str()?;
                    let name = self.it.names.borrow_mut().get(text.as_bytes());
                    self.numbers_here.extend(read_number(r)?.map(|number| (name.clone(), number)));
                    self.names.add(name)
                }
            }),
            _ => return Err("an unknown kind of value".into()),
        })
    }

    pub(crate) fn values(&mut self, r: &mut Reader<'_>) -> Result<Vec<Value>, String> {
        (0..r.count()?).map(|_| self.value(r)).collect()
    }

    pub(crate) fn opt(&mut self, r: &mut Reader<'_>) -> Result<Option<Value>, String> {
        Ok(if r.bool()? { Some(self.value(r)?) } else { None })
    }

    /// Have `v` checked, once everything is there, to be what is wanted here.
    pub(crate) fn expect(&mut self, v: &Value, want: Want) -> Result<Obj, String> {
        let Value::Obj(o) = v else { return Err("a value where an object belongs".into()) };
        self.checks.push((o.clone(), want));
        Ok(o.clone())
    }

    pub(crate) fn obj(&mut self, r: &mut Reader<'_>, want: Want) -> Result<Obj, String> {
        let v = self.value(r)?;
        self.expect(&v, want)
    }

    pub(crate) fn opt_obj(&mut self, r: &mut Reader<'_>, want: Want) -> Result<Option<Obj>, String> {
        Ok(if r.bool()? { Some(self.obj(r, want)?) } else { None })
    }

    pub(crate) fn pairs(&mut self, r: &mut Reader<'_>) -> Result<Vec<(Obj, Value)>, String> {
        (0..r.count()?).map(|_| Ok((self.obj(r, Want::Str)?, self.value(r)?))).collect()
    }

    /// What the thread identifier `saved` is in this interpreter.
    pub(crate) fn thread_ident(&self, saved: u64) -> u64 {
        if saved == self.main_ident {
            self.it.threads.main_ident
        } else {
            saved
        }
    }

    pub(crate) fn code(&mut self, r: &mut Reader<'_>) -> Result<Rc<Code>, String> {
        self.codes.read(self.it, r)
    }

    /// A weak reference to `target`, the `order`th of those to it. The object that holds it takes its place.
    pub(crate) fn weak_at(&mut self, target: Obj, order: u32) {
        self.weak.push((target.clone(), target, order));
    }

    /// The weak reference that is read has given its hash.
    pub(crate) fn weak_is_hashed(&mut self) {
        self.is_hashed = true;
    }

    /// Have `dict` filled with the entries that follow.
    pub(crate) fn entries(&mut self, r: &mut Reader<'_>, dict: &Obj, set: bool, anchored: bool) -> Result<(), String> {
        let count = r.count()?;
        let mut entries = Vec::with_capacity(count);
        for _ in 0..count {
            let key = self.value(r)?;
            let val = if set { Value::None } else { self.value(r)? };
            entries.push((key, val));
        }
        self.dicts.push(Pending { dict: dict.clone(), entries, anchored, hashed: Vec::new(), started: false, deferred: false });
        Ok(())
    }

    fn contents(&mut self, r: &mut Reader<'_>, o: &Obj) -> Result<(), String> {
        self.numbers_here.extend(read_number(r)?.map(|number| (o.clone(), number)));
        let tag = r.u8()?;
        match (tag, &o.kind) {
            (K_DICT, Kind::Dict(_)) => self.entries(r, o, false, true)?,
            (K_SET, Kind::Set(_)) => self.entries(r, o, true, true)?,
            (K_LIST, Kind::List(_)) => {
                let items = self.values(r)?;
                self.lists.push((o.clone(), items));
            }
            (K_BYTEARRAY, Kind::ByteArray(_)) => self.stores.push((o.clone(), r.bytes()?.to_vec())),
            (K_OPAQUE, Kind::Opaque(_)) => {
                let payload = super::opaque::load(self, r)?;
                if !is_a(o, Want::Opaque((*payload).type_id())) {
                    return Err("an object of the interpreter is of another type".into());
                }
                self.opaques.push((o.clone(), payload));
            }
            _ => return Err("an object of the interpreter is of another kind".into()),
        }
        Ok(())
    }

    fn object(&mut self, r: &mut Reader<'_>, o: &Obj) -> Result<(), String> {
        let flags = r.u8()?;
        let cls = if flags & F_CLASS != 0 { Some(self.obj(r, Want::Type)?) } else { None };
        let dict = if flags & F_DICT != 0 { Some(self.obj(r, Want::Dict)?) } else { None };
        let number = read_number(r)?;
        if flags & F_FINALIZED == 0 {
            self.unfinalized.push(o.clone());
        }
        self.numbers.extend(number.map(|number| (o.clone(), number)));
        if cls.is_some() && dict.is_some() {
            self.instances.push(o.clone());
        }
        o.cls.replace(cls);
        *o.dict.borrow_mut() = dict;
        let tag = r.u8()?;
        let kind = match tag {
            K_INSTANCE => Kind::Instance,
            K_STR => Kind::Str(PyStr::new(r.str()?)),
            K_INT => Kind::Int(read_big(r)?),
            K_FLOAT => Kind::Float(r.f64()?),
            K_COMPLEX => Kind::Complex(r.f64()?, r.f64()?),
            K_TUPLE => Kind::Tuple(self.values(r)?),
            K_LIST => Kind::List(RefCell::new(self.values(r)?)),
            K_DICT => {
                self.entries(r, o, false, false)?;
                Kind::Dict(RefCell::new(PyDict::new()))
            }
            K_SET => {
                self.entries(r, o, true, false)?;
                Kind::Set(RefCell::new(PyDict::new_set()))
            }
            K_FROZENSET => {
                self.frozen.insert(address(o), self.dicts.len());
                self.entries(r, o, true, false)?;
                Kind::FrozenSet(RefCell::new(PyDict::new_set()))
            }
            K_BYTES => Kind::Bytes(r.bytes()?.to_vec()),
            K_BYTEARRAY => Kind::ByteArray(ba_store(r.bytes()?.to_vec())),
            K_TYPE => self.class(r)?,
            K_FUNCTION => self.function(r)?,
            K_METHOD => Kind::Method(self.value(r)?, self.value(r)?),
            K_MODULE => Kind::Module,
            K_CELL => Kind::Cell(RefCell::new(self.opt(r)?)),
            K_CODE => {
                let code = self.code(r)?;
                *code.pyobj.borrow_mut() = Obj::downgrade(o);
                Kind::Code(code)
            }
            K_GENERATOR => self.generator(r, o)?,
            K_EXCEPTION => self.exception(r)?,
            K_SLICE => Kind::Slice(self.value(r)?, self.value(r)?, self.value(r)?),
            K_RANGE => Kind::Range(RangeData { start: r.iv()?, stop: r.iv()?, step: r.iv()? }),
            K_BIG_RANGE => Kind::BigRange(Box::new([read_big(r)?, read_big(r)?, read_big(r)?])),
            K_ITER => Kind::Iter(RefCell::new(self.iterator(r)?)),
            K_PROPERTY => Kind::Property(PropData {
                fget: self.value(r)?,
                fset: self.value(r)?,
                fdel: self.value(r)?,
                doc: self.value(r)?,
                name: RefCell::new(self.opt(r)?),
            }),
            K_STATIC_METHOD => Kind::StaticMethod(self.value(r)?),
            K_CLASS_METHOD => Kind::ClassMethod(self.value(r)?),
            K_SUPER => Kind::Super(self.value(r)?, self.value(r)?, self.value(r)?),
            K_DICT_VIEW => {
                let dict = self.obj(r, Want::Dict)?;
                Kind::DictView(dict, view_kind(r.u8()?)?)
            }
            K_ASYNC_GEN_VALUE => Kind::AsyncGenValue(self.value(r)?),
            K_OPAQUE => {
                let at = self.weak.len();
                let payload = super::opaque::load(self, r)?;
                for entry in &mut self.weak[at..] {
                    entry.0 = o.clone();
                }
                if std::mem::take(&mut self.is_hashed) {
                    self.hashed.push(o.clone());
                }
                Kind::Opaque(RefCell::new(payload))
            }
            K_HOST => Kind::Opaque(RefCell::new(lumen_bind::read_stored(r)?.1)),
            _ => return Err("an unknown kind of object".into()),
        };
        set_kind(o, kind);
        Ok(())
    }

    fn class(&mut self, r: &mut Reader<'_>) -> Result<Kind, String> {
        let name: Rc<str> = r.str()?.into();
        let qualname: Option<Rc<str>> = if r.bool()? { Some(r.str()?.into()) } else { None };
        let mut lists = [Vec::new(), Vec::new()];
        for list in &mut lists {
            *list = (0..r.count()?).map(|_| self.obj(r, Want::Type)).collect::<Result<_, _>>()?;
        }
        let [bases, mro] = lists;
        let layout = *LAYOUTS.get(r.usize()?).ok_or("an unknown layout")?;
        let flags = r.u32()? | TF_HEAP;
        let slots: Option<Rc<[Rc<str>]>> = if r.bool()? {
            Some((0..r.count()?).map(|_| r.str().map(Rc::from)).collect::<Result<Vec<Rc<str>>, _>>()?.into())
        } else {
            None
        };
        Ok(Kind::Type(TypeData {
            name: RefCell::new(name),
            qualname: RefCell::new(qualname),
            bases: RefCell::new(bases),
            mro: RefCell::new(mro),
            layout: Cell::new(layout),
            flags: Cell::new(flags),
            hooks: Cell::new((u64::MAX, 0)),
            slots: RefCell::new(slots),
            version: Cell::new(0),
            watched: Cell::new(0),
            del_cache: Cell::new((u64::MAX, false)),
        }))
    }

    fn function(&mut self, r: &mut Reader<'_>) -> Result<Kind, String> {
        let code = self.code(r)?;
        let globals = self.obj(r, Want::Dict)?;
        let defaults = self.values(r)?;
        let kwdefaults = self.pairs(r)?;
        let closure = (0..r.count()?).map(|_| self.obj(r, Want::Cell)).collect::<Result<Vec<_>, _>>()?;
        if closure.len() != code.freevars.len() {
            return Err("a function whose closure does not fit its code".into());
        }
        let name: Rc<str> = r.str()?.into();
        let qualname: Rc<str> = r.str()?.into();
        let annotations = self.opt_obj(r, Want::Dict)?;
        let annotate = if r.bool()? {
            let v = self.value(r)?;
            let Value::Obj(o) = v else { return Err("a value where an object belongs".into()) };
            Some(o)
        } else {
            None
        };
        let type_params = self.opt(r)?;
        Ok(Kind::Function(Box::new(Function {
            code: RefCell::new(code),
            globals,
            defaults: RefCell::new(defaults),
            kwdefaults: RefCell::new(kwdefaults),
            closure,
            name: RefCell::new(name),
            qualname: RefCell::new(qualname),
            annotations: RefCell::new(annotations),
            annotate: RefCell::new(annotate),
            type_params: RefCell::new(type_params),
            shared: Default::default(),
        })))
    }

    fn generator(&mut self, r: &mut Reader<'_>, o: &Obj) -> Result<Kind, String> {
        let kind = match r.u8()? {
            0 => GenKind::Generator,
            1 => GenKind::Coroutine,
            2 => GenKind::AsyncGen,
            _ => return Err("an unknown kind of generator".into()),
        };
        let name: RefCell<Rc<str>> = RefCell::new(r.str()?.into());
        let qualname: RefCell<Rc<str>> = RefCell::new(r.str()?.into());
        let running_async = r.bool()?;
        let hooks_inited = r.bool()?;
        let status = r.u8()?;
        let state = match status {
            G_DONE => GenState::finished(),
            G_CREATED | G_SUSPENDED => {
                let code = self.code(r)?;
                let globals = self.obj(r, Want::Dict)?;
                let func = self.obj(r, Want::Function)?;
                let pc = r.usize()?;
                let handled = self.opt_obj(r, Want::Exception)?;
                let thread = Parked::read(r, self)?;
                self.threads.push(Thread { generator: o.clone(), thread });
                let frame = Box::new(Frame {
                    locals: vec![None; code.varnames.len()],
                    pc,
                    code,
                    cells: Vec::new(),
                    globals,
                    names: None,
                    func: Some(func),
                    trace: None,
                    trace_lines: true,
                    trace_opcodes: false,
                    sh: None,
                    handled,
                });
                let mut state = GenState::new(frame);
                if status == G_SUSPENDED {
                    if let Some((frame, _)) = state.begin() {
                        state.park(frame);
                    }
                }
                state
            }
            _ => return Err("an unknown state of a generator".into()),
        };
        Ok(Kind::Generator(Box::new(GenData {
            state: RefCell::new(state),
            kind,
            name,
            qualname,
            running_async: Cell::new(running_async),
            hooks_inited: Cell::new(hooks_inited),
        })))
    }

    fn exception(&mut self, r: &mut Reader<'_>) -> Result<Kind, String> {
        let args = self.value(r)?;
        self.expect(&args, Want::Tuple)?;
        let cause = self.opt_obj(r, Want::Exception)?;
        let context = self.opt_obj(r, Want::Exception)?;
        let suppress_context = r.bool()?;
        let ctx_set = r.bool()?;
        let tb = (0..r.count()?)
            .map(|_| {
                Ok(TbEntry {
                    file: r.str()?.into(),
                    line: r.u32()?,
                    lasti: r.u32()?,
                    name: r.str()?.into(),
                    code: self.code(r)?,
                    globals: self.obj(r, Want::Dict)?,
                    frame: None,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(Kind::Exception(RefCell::new(ExcData { args, cause, context, suppress_context, ctx_set, tb, tb_cache: None })))
    }

    fn iterator(&mut self, r: &mut Reader<'_>) -> Result<IterState, String> {
        Ok(match r.u8()? {
            I_LIST => IterState::List { list: self.obj(r, Want::List)?, idx: r.usize()? },
            I_TUPLE => IterState::Tuple { tup: self.obj(r, Want::Tuple)?, idx: r.usize()? },
            I_STR => IterState::Str { s: self.obj(r, Want::Str)?, pos: r.usize()? },
            I_BYTES => IterState::Bytes { b: self.obj(r, Want::Bytes)?, idx: r.usize()? },
            I_RANGE => IterState::Range { cur: r.iv()?, stop: r.iv()?, step: r.iv()? },
            I_DICT => {
                let dict = self.obj(r, Want::Dict)?;
                let pos = r.usize()?;
                IterState::Dict { dict, pos, len: r.usize()?, kind: view_kind(r.u8()?)? }
            }
            I_SET => {
                let mut set = self.obj(r, Want::Set)?;
                let mut len = r.usize()?;
                if r.bool()? {
                    set = placeholder();
                    set_kind(&set, Kind::Set(RefCell::new(PyDict::new_set())));
                    let at = self.dicts.len();
                    self.entries(r, &set, true, false)?;
                    len = self.dicts[at].entries.len();
                }
                IterState::Set { set, pos: 0, len }
            }
            I_SEQ => IterState::Seq { obj: self.value(r)?, idx: r.iv()? },
            I_CALL => IterState::CallIter { f: self.value(r)?, sentinel: self.value(r)?, done: r.bool()? },
            I_REVERSED => IterState::Reversed { seq: self.value(r)?, idx: r.iv()? },
            I_ENUMERATE => IterState::Enumerate { it: self.value(r)?, idx: r.iv()? },
            I_ZIP => IterState::Zip { its: self.values(r)?, strict: r.bool()? },
            I_MAP => IterState::Map { f: self.value(r)?, its: self.values(r)?, strict: r.bool()? },
            I_FILTER => IterState::Filter { f: self.value(r)?, it: self.value(r)? },
            I_EMPTY => IterState::Empty,
            _ => return Err("an unknown kind of iterator".into()),
        })
    }

    fn check(&mut self) -> Result<(), String> {
        for (o, want) in &self.checks {
            if !is_a(o, *want) {
                return Err("a reference to an object of the wrong kind".into());
            }
        }
        Ok(())
    }

    /// Put the entries into the dicts and sets whose keys no script has to hash: first those whose keys are all text,
    /// which attributes of types and objects are, so that hashes can be found with them.
    fn fill(&mut self) -> Result<(), String> {
        let text = |p: &Pending| p.entries.iter().all(|(key, _)| matches!(key, Value::Obj(k) if matches!(k.kind, Kind::Str(_)) && k.cls.is_none()));
        let (first, then): (Vec<usize>, Vec<usize>) = (0..self.dicts.len()).partition(|&i| text(&self.dicts[i]));
        for i in first.into_iter().chain(then) {
            self.fill_one(i, 0)?;
        }
        Ok(())
    }

    fn fill_one(&mut self, i: usize, depth: usize) -> Result<(), String> {
        if std::mem::replace(&mut self.dicts[i].started, true) {
            return Ok(());
        }
        let entries = std::mem::take(&mut self.dicts[i].entries);
        let mut deferred = false;
        for (key, _) in &entries {
            deferred |= self.settle(key, depth)?;
        }
        if deferred {
            self.dicts[i].entries = entries;
            self.dicts[i].deferred = true;
            return Ok(());
        }
        self.put(i, entries)
    }

    /// Fill the frozensets that the hash of `v` is made of, and tell whether it takes a script.
    fn settle(&mut self, v: &Value, depth: usize) -> Result<bool, String> {
        let Value::Obj(o) = v else { return Ok(false) };
        if depth > MOST_NESTED {
            return Err(NESTED.into());
        }
        if super::opaque::has_script_hash(self.it, v) {
            return Ok(true);
        }
        let parts = match &o.kind {
            Kind::FrozenSet(_) => {
                let Some(&i) = self.frozen.get(&address(o)) else { return Ok(false) };
                self.fill_one(i, depth + 1)?;
                return Ok(self.dicts[i].deferred);
            }
            Kind::Tuple(items) => items.clone(),
            Kind::Opaque(_) => super::opaque::parts(o),
            _ => return Ok(false),
        };
        let mut script = false;
        for part in &parts {
            script |= self.settle(part, depth + 1)?;
        }
        Ok(script)
    }

    /// Hash the keys of the `i`th dict or set and put the entries in.
    fn put(&mut self, i: usize, entries: Vec<(Value, Value)>) -> Result<(), String> {
        let mut hashed = Vec::with_capacity(entries.len());
        for (key, val) in entries {
            let hash = self.it.hash_value(&key).map_err(|error| {
                let of = self.it.tp_name_of(&key);
                let kind = self.it.tp_name_of(&Value::Obj(error.clone()));
                let message = self.it.exc_message(&error);
                format!("__hash__ of a '{of}' object failed: {kind}: {message}")
            })?;
            hashed.push((hash, key, val));
        }
        let pending = &mut self.dicts[i];
        if pending.anchored {
            pending.hashed = hashed;
        } else if let Kind::Dict(d) | Kind::Set(d) | Kind::FrozenSet(d) = &pending.dict.kind {
            let mut d = d.borrow_mut();
            for (hash, key, val) in hashed {
                d.insert_new(hash, key, val);
            }
        }
        Ok(())
    }

    /// Drop the hashes that objects of the standard library keep in attributes, as pickling them would.
    fn forget_hashes(&mut self) {
        for o in &self.instances {
            let Some(Kind::Type(td)) = o.cls.as_ref().map(|c| &c.kind) else { continue };
            let Some(dict) = o.dict.borrow().clone() else { continue };
            for class in td.mro.borrow().iter() {
                let Kind::Type(base) = &class.kind else { continue };
                let module = class.dict.borrow().as_ref().and_then(|d| dict_get_str(d, "__module__"));
                let module = module.as_ref().and_then(Value::as_str).unwrap_or_default();
                match (module, &**base.name.borrow()) {
                    ("_pydatetime" | "datetime", "date" | "time" | "timedelta") => {
                        if dict_get_str(&dict, "_hashcode").is_some() {
                            dict_set_str(&dict, "_hashcode", Value::Int(-1));
                        }
                    }
                    (module, "PurePath") if module.starts_with("pathlib") => {
                        dict_del_str(&dict, "_hash");
                    }
                    _ => {}
                }
            }
        }
    }

    /// Give all objects numbers with which `id` tells the same as before. Others of the thread keep theirs, so what
    /// `id` adds to them is chosen for this to work out.
    fn number(&mut self) -> Result<(), String> {
        self.numbers_here.extend(self.used.iter().filter_map(|(o, number)| Some((o.clone(), (*number)?))));
        let ours: FastSet<usize> = self.numbers.iter().chain(&self.numbers_here).map(|(o, _)| address(o)).collect();
        let mut others = FastSet::default();
        crate::heap::PyHeap::with(|s| {
            s.heap.for_each_live_gc(|g| {
                let o = Obj::from_gc(g.clone());
                if o.id.get() != 0 && !ours.contains(&address(&o)) {
                    others.insert(o.id.get());
                }
            });
        });
        let mut shown: Vec<i64> = self.numbers.iter().chain(&self.numbers_here).map(|(_, number)| *number).collect();
        shown.sort_unstable();
        if shown.windows(2).any(|two| two[0] == two[1]) {
            return Err("two objects with one number".into());
        }
        let number = |shown: i64, shift: i64| shown.checked_sub(shift).filter(|n| (1..MOST_NUMBERS).contains(n)).map(|n| n as u32);
        let fits = |shift: &i64| shown.iter().all(|n| number(*n, *shift).is_some_and(|n| !others.contains(&n)));
        let after_others = i64::from(others.iter().max().copied().unwrap_or(0)) + 1;
        let shifts = [self.it.id_shift, 0, shown.first().map_or(0, |first| first.saturating_sub(after_others))];
        let shift = shifts.into_iter().find(fits).ok_or("objects with numbers that are too far apart")?;
        self.shift_before = std::mem::replace(&mut self.it.id_shift, shift);
        crate::object::claim_ids(&shown.iter().filter_map(|n| number(*n, shift)).collect());
        for (o, shown) in &self.numbers {
            o.id.set(number(*shown, shift).unwrap_or(0));
        }
        let mut moved = Vec::new();
        for (o, shown) in &self.numbers_here {
            let now = number(*shown, shift).unwrap_or(0);
            let before = o.id.replace(now);
            self.numbers_before.push((o.clone(), before));
            if before != 0 && before != now {
                moved.push((before, now));
            }
        }
        crate::weak::renumber(&moved);
        Ok(())
    }

    /// Have the objects that the interpreter had already be as before [`Loader::number`].
    fn undo_numbers(&mut self) {
        let numbers: Vec<_> = self.numbers_before.iter().map(|(o, before)| (o.id.replace(*before), *before)).collect();
        let moved: Vec<_> = numbers.iter().copied().filter(|(now, before)| *before != 0 && before != now).collect();
        crate::weak::renumber(&moved);
        crate::object::release_ids(numbers.iter().filter(|(now, before)| before != now).map(|(now, _)| *now));
        self.it.id_shift = self.shift_before;
    }

    /// Fill the dicts and sets whose keys a script hashes.
    fn rehash(&mut self) -> Result<(), String> {
        if self.dicts.iter().any(|p| p.deferred) || !self.hashed.is_empty() {
            self.it.bump_type_epoch();
        }
        self.rehash_deferred()?;
        for weakref in std::mem::take(&mut self.hashed) {
            // One whose object cannot be hashed any more tells so when it is asked.
            let _ = self.it.hash_value(&Value::Obj(weakref));
        }
        Ok(())
    }

    /// The frozensets that a hash is made of are filled before it is taken.
    fn rehash_deferred(&mut self) -> Result<(), String> {
        let deferred: Vec<usize> = (0..self.dicts.len()).filter(|&i| self.dicts[i].deferred).collect();
        let keys = deferred.iter().flat_map(|&i| self.dicts[i].entries.iter());
        let mut stack: Vec<(Value, bool)> = keys.map(|(key, _)| (key.clone(), false)).collect();
        stack.reverse();
        let mut seen = FastSet::default();
        while let Some((v, parts_done)) = stack.pop() {
            let Value::Obj(o) = &v else { continue };
            if parts_done {
                if let Some(&i) = self.frozen.get(&address(o)) {
                    self.fill_deferred(i)?;
                }
                continue;
            }
            if !seen.insert(address(o)) {
                continue;
            }
            let mut parts = match &o.kind {
                Kind::Tuple(items) => items.clone(),
                Kind::Opaque(_) => super::opaque::parts(o),
                Kind::FrozenSet(_) => self
                    .frozen
                    .get(&address(o))
                    .map_or_else(Vec::new, |&i| self.dicts[i].entries.iter().map(|(key, _)| key.clone()).collect()),
                _ => Vec::new(),
            };
            if super::opaque::has_script_hash(self.it, &v) {
                if let Some(Kind::Dict(d)) = o.dict.borrow().as_ref().map(|d| &d.kind) {
                    parts.extend(d.borrow().iter().map(|e| e.val.clone()));
                }
            }
            stack.push((v.clone(), true));
            stack.extend(parts.into_iter().rev().map(|part| (part, false)));
        }
        deferred.into_iter().try_for_each(|i| self.fill_deferred(i))
    }

    fn fill_deferred(&mut self, i: usize) -> Result<(), String> {
        if !std::mem::replace(&mut self.dicts[i].deferred, false) {
            return Ok(());
        }
        let entries = std::mem::take(&mut self.dicts[i].entries);
        self.put(i, entries)
    }

    /// Give each suspended generator its thread.
    fn start(&mut self) -> Result<(), String> {
        for Thread { generator, thread } in std::mem::take(&mut self.threads) {
            let Kind::Generator(g) = &generator.kind else { return Err("a thread of no generator".into()) };
            let mut state = g.state.borrow_mut();
            let frame = state.frame_mut().ok_or("a thread of a generator that has ended")?;
            let Some(func) = frame.func.clone() else { return Err("a generator without a function".into()) };
            let Kind::Function(f) = &func.kind else { return Err("a generator without a function".into()) };
            if !Rc::ptr_eq(&f.code.borrow(), &frame.code) {
                return Err("a generator whose function has other code".into());
            }
            let thread: PyThread = thread.thread(|v| match v {
                Value::Unbound => f.shared.closure(f).map(|c| std::ptr::NonNull::<Closure<Interp>>::from(c)),
                v => closure_in::<Interp>(v),
            })?;
            frame.sh = Some(Box::new(thread));
        }
        Ok(())
    }

    /// Put what was read into the interpreter. Nothing here can fail.
    fn commit(mut self, roots: Roots, classes: Vec<Obj>, anchors: &Anchors) -> Vec<Value> {
        let taken: FastSet<u32> = self.numbers.iter().chain(&self.numbers_here).map(|(o, _)| o.id.get()).collect();
        crate::object::release_ids(self.numbers_before.iter().map(|(_, id)| *id).filter(|id| *id != 0 && !taken.contains(id)));
        let it = self.it;
        let kept: Vec<WeakObj> = it
            .subclass_registry
            .iter()
            .filter(|weak| {
                let class = weak.upgrade();
                class.is_some_and(|c| anchors.name_of(&c).is_some() || matches!(&c.kind, Kind::Type(td) if td.flags.get() & TF_HEAP == 0))
            })
            .cloned()
            .collect();
        for p in std::mem::take(&mut self.dicts) {
            if !p.anchored {
                continue;
            }
            if let Kind::Dict(d) | Kind::Set(d) = &p.dict.kind {
                let old = d.borrow().iter().map(|e| (e.key.clone(), e.val.clone())).collect::<Vec<_>>();
                let mut d = d.borrow_mut();
                d.clear();
                for (hash, key, val) in p.hashed {
                    d.insert_new(hash, key, val);
                }
                drop(d);
                drop(old);
            }
        }
        for (dict, entries) in &anchors.changed {
            if !self.filled.contains(&address(dict)) {
                refill(dict, entries.clone());
            }
        }
        for (list, items) in self.lists {
            if let Kind::List(l) = &list.kind {
                let old = std::mem::replace(&mut *l.borrow_mut(), items);
                drop(old);
            }
        }
        for (array, bytes) in self.stores {
            if let Kind::ByteArray(store) = &array.kind {
                if store.resize(bytes.len()).is_ok() {
                    store.write_at(0, &bytes);
                }
            }
        }
        for (object, payload) in self.opaques {
            if let Kind::Opaque(c) = &object.kind {
                let old = std::mem::replace(&mut *c.borrow_mut(), payload);
                drop(old);
            }
        }
        self.weak.sort_by_key(|(_, _, order)| *order);
        for (weakref, target, _) in &self.weak {
            crate::weak::register(target, weakref);
        }
        for o in &self.unfinalized {
            o.gc.slot.flags.set(o.gc.slot.flags.get() & !GC_FINALIZED);
        }
        it.next_id = it.next_id.max(roots.next_id);
        it.recursion_limit = roots.recursion_limit;
        it.int_max_str_digits = roots.int_max_str_digits;
        it.path_set = roots.path_set;
        it.script_dir = roots.script_dir;
        it.sources = roots.sources.into_iter().collect();
        it.main_globals = roots.main;
        it.context = roots.context;
        it.atexit = roots.atexit;
        it.codecs.search_path = roots.search_path;
        it.codecs.cache = roots.codec_cache.into_iter().collect();
        it.codecs.errors = roots.codec_errors.into_iter().collect();
        it.codecs.builtin_errors_ready = roots.builtin_errors_ready;
        it.codecs.encodings_imported = roots.encodings_imported;
        if let Some(limit) = roots.field_limit {
            crate::builtins::csvm::set_field_limit(it, limit);
        }
        crate::collect::set_enabled(roots.collects);
        crate::collect::set_thresholds(roots.thresholds.map(Some));
        for (hooks, loaded) in crate::builtins::posixm::posix::fork_hooks(it).into_iter().zip(roots.fork_hooks) {
            *hooks = loaded;
        }
        it.set_switch_interval_us(roots.switch_interval_us);
        *crate::builtins::socketm::_socket::default_timeout(it) = roots.default_timeout;
        it.subclass_registry = kept;
        it.subclass_registry.extend(classes.iter().map(Obj::downgrade));
        it.bump_type_epoch();
        crate::builtins::threadm::_thread::main_thread_moved(it, roots.main_ident);
        crate::builtins::zoneinfom::_zoneinfo::after_load(it, roots.weak_zones, roots.strong_zones);
        roots.held
    }
}

fn read_number(r: &mut Reader<'_>) -> Result<Option<i64>, String> {
    Ok(if r.bool()? { Some(r.iv()?) } else { None })
}

fn read_big(r: &mut Reader<'_>) -> Result<crate::pyint::BigInt, String> {
    let negative = r.bool()?;
    let words = (0..r.count()?).map(|_| r.u64_le()).collect::<Result<Vec<_>, _>>()?;
    Ok(crate::pyint::BigInt::from_words(negative, words))
}

fn view_kind(tag: u8) -> Result<ViewKind, String> {
    Ok(match tag {
        0 => ViewKind::Keys,
        1 => ViewKind::Values,
        2 => ViewKind::Items,
        _ => return Err("an unknown kind of view".into()),
    })
}

impl Decode<Interp> for Loader<'_> {
    fn decode_value(&mut self, r: &mut Reader<'_>) -> Result<Value, String> {
        self.value(r)
    }

    fn decode_data(&mut self, _: &mut Reader<'_>, _: usize) -> Result<PyProto, String> {
        Err("a thread holds no prototypes".into())
    }
}
