//! Writing a state. An object that is met gets a number and is written later, so nothing here is recursive.

use std::ptr::NonNull;
use std::rc::Rc;

use lumen_common::fasthash::FastMap;
use lumen_common::image::wire::Writer;
use lumen_vm::bytecode::image::Encode;
use lumen_vm::bytecode::saved::closure_in;
use lumen_vm::bytecode::Closure;
use lumen_vm::exec::State;
use lumen_vm::saved::{Graph, Once};

use super::anchors::{self, Anchors};
use super::*;
use crate::bytecode::Code;
use crate::dict::PyDict;
use crate::image::Codes;
use crate::object::*;
use crate::shared::PyProto;
use crate::vm::dict_get_str;

pub(crate) struct Saver<'a> {
    pub(crate) it: &'a mut Interp,
    anchors: Anchors,
    /// The place of each anchor that the state refers to.
    used: FastMap<usize, usize>,
    used_names: Vec<(String, Option<i64>)>,
    objects: Graph<Obj>,
    names: Once,
    codes: Codes,
    /// How deep the frozensets in keys are nested.
    frozen: FastMap<usize, usize>,
    /// Dicts, lists and objects that are filled into those of the new interpreter come first in `objects`.
    filled: usize,
}

fn write_number(w: &mut Writer, number: Option<i64>) {
    w.bool(number.is_some());
    number.into_iter().for_each(|n| w.iv(n));
}

fn address(o: &Obj) -> usize {
    Obj::as_ptr(o) as usize
}

impl<'a> Saver<'a> {
    pub(super) fn new(it: &'a mut Interp) -> Saver<'a> {
        let anchors = Anchors::of(it);
        let mut objects = Graph::default();
        for (_, o) in &anchors.filled {
            objects.id(address(o), || o.clone());
        }
        let filled = objects.len();
        Saver {
            it,
            anchors,
            used: FastMap::default(),
            used_names: Vec::new(),
            objects,
            names: Once::default(),
            codes: Codes::default(),
            frozen: FastMap::default(),
            filled,
        }
    }

    fn anchor(&mut self, o: &Obj, name: String) -> usize {
        let new = self.used_names.len();
        let at = *self.used.entry(address(o)).or_insert(new);
        if at == new {
            self.used_names.push((name, self.number(o)));
        }
        at
    }

    /// The number that `id` tells of `o`, if it was asked.
    fn number(&self, o: &Obj) -> Option<i64> {
        let number = o.id.get();
        (number != 0).then(|| i64::from(number) + self.it.id_shift)
    }

    /// A reference to `o`.
    pub(crate) fn obj(&mut self, w: &mut Writer, o: &Obj) {
        if let Some(id) = self.objects.known(address(o)) {
            w.u8(V_OBJECT);
            return w.uv(id.into());
        }
        if let Some(name) = self.anchors.name_of(o).map(str::to_owned) {
            let at = self.anchor(o, name);
            w.u8(V_ANCHOR);
            return w.usize(at);
        }
        if let Some((name, like)) = self.anchors.like(o).map(|(n, l)| (n.to_owned(), l.clone())) {
            let at = self.anchor(&like, name);
            w.u8(V_ANCHOR);
            return w.usize(at);
        }
        if let Some(name) = anchors::service_name(o) {
            let at = self.anchor(o, name);
            w.u8(V_ANCHOR);
            return w.usize(at);
        }
        if self.is_name(o) {
            w.u8(V_NAME);
            if !self.names.refer(w, address(o)) {
                w.str(o.as_str_kind().unwrap_or_default());
                write_number(w, self.number(o));
                self.names.add(address(o));
            }
            return;
        }
        let id = self.objects.id(address(o), || o.clone());
        w.u8(V_OBJECT);
        w.uv(id.into());
    }

    fn is_name(&self, o: &Obj) -> bool {
        if o.cls.is_some() || o.dict.borrow().is_some() {
            return false;
        }
        let Some(text) = o.as_str_kind() else { return false };
        self.it.names.borrow().find(text.as_bytes()).is_some_and(|name| Obj::ptr_eq(name, o))
    }

    pub(crate) fn value(&mut self, w: &mut Writer, v: &Value) {
        match v {
            Value::Unbound => w.u8(V_UNBOUND),
            Value::None => w.u8(V_NONE),
            Value::NotImplemented => w.u8(V_NOT_IMPLEMENTED),
            Value::Ellipsis => w.u8(V_ELLIPSIS),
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
            Value::Obj(o) => self.obj(w, o),
        }
    }

    pub(crate) fn values<'v>(&mut self, w: &mut Writer, values: impl ExactSizeIterator<Item = &'v Value>) {
        w.usize(values.len());
        for v in values {
            self.value(w, v);
        }
    }

    pub(crate) fn opt(&mut self, w: &mut Writer, v: &Option<Value>) {
        w.bool(v.is_some());
        if let Some(v) = v {
            self.value(w, v);
        }
    }

    pub(crate) fn opt_obj(&mut self, w: &mut Writer, o: &Option<Obj>) {
        w.bool(o.is_some());
        if let Some(o) = o {
            self.obj(w, o);
        }
    }

    pub(crate) fn pairs(&mut self, w: &mut Writer, pairs: &[(Obj, Value)]) {
        w.usize(pairs.len());
        for (k, v) in pairs {
            self.obj(w, k);
            self.value(w, v);
        }
    }

    pub(crate) fn code(&mut self, w: &mut Writer, code: &Rc<Code>) -> Result<(), String> {
        self.codes.write(self.it, w, code)
    }

    /// The entries of a dict or set. Their hashes are taken again when they are loaded.
    pub(crate) fn entries(&mut self, w: &mut Writer, d: &PyDict, set: bool, from: usize) -> Result<(), String> {
        let entries: Vec<(Value, Value)> = d.iter().skip(from).map(|e| (e.key.clone(), e.val.clone())).collect();
        w.usize(entries.len());
        for (key, val) in entries {
            self.nested(&key, MOST_NESTED)?;
            self.value(w, &key);
            if !set {
                self.value(w, &val);
            }
        }
        Ok(())
    }

    /// How deep `key` is nested, which is hashed as a whole.
    fn nested(&mut self, key: &Value, most: usize) -> Result<usize, String> {
        let Value::Obj(o) = key else { return Ok(0) };
        let parts = match &o.kind {
            Kind::FrozenSet(d) => match self.frozen.get(&address(o)) {
                Some(depth) if *depth > most => return Err(NESTED.into()),
                Some(depth) => return Ok(*depth),
                None => d.borrow().iter().map(|e| e.key.clone()).collect(),
            },
            Kind::Tuple(items) => items.clone(),
            Kind::Opaque(_) => super::opaque::parts(o),
            _ => return Ok(0),
        };
        let most = most.checked_sub(1).ok_or(NESTED)?;
        let mut depth = 0;
        for part in &parts {
            depth = depth.max(self.nested(part, most)? + 1);
        }
        if matches!(o.kind, Kind::FrozenSet(_)) {
            self.frozen.insert(address(o), depth);
        }
        Ok(depth)
    }

    pub(super) fn all(mut self, held: &[Value]) -> Result<Vec<u8>, String> {
        let mut body = Writer::new();
        self.roots(&mut body, held)?;
        while let Some(o) = self.objects.next() {
            let filled = (self.objects.now().unwrap_or(0) as usize) < self.filled;
            let done = if filled { self.contents(&mut body, &o) } else { self.object(&mut body, &o) };
            done.map_err(|why| format!("cannot save {}: {why}", self.way()))?;
        }
        self.rest(&mut body);
        let mut all = Writer::new();
        let modules = anchors::module_names(self.it);
        all.usize(modules.len());
        modules.iter().for_each(|m| all.str(m));
        all.usize(self.used_names.len());
        for (name, id) in &self.used_names {
            all.str(name);
            write_number(&mut all, *id);
        }
        all.usize(self.filled);
        self.anchors.filled.iter().for_each(|(name, _)| all.str(name));
        all.bytes(&body.finish());
        Ok(all.finish())
    }

    /// What the interpreter itself refers to, and `held`.
    fn roots(&mut self, w: &mut Writer, held: &[Value]) -> Result<(), String> {
        w.usize(self.it.next_id);
        w.usize(self.it.recursion_limit);
        w.uv(self.it.int_max_str_digits as u64);
        w.u64_le(self.it.threads.main_ident);
        w.bool(self.it.path_set);
        w.str(&self.it.script_dir);
        w.usize(self.it.sources.len());
        for (name, lines) in &self.it.sources {
            w.str(name);
            w.usize(lines.len());
            lines.iter().for_each(|line| w.str(line));
        }
        self.values(w, held.iter());
        let context = self.it.context.clone();
        self.opt(w, &context);
        let atexit = self.it.atexit.clone();
        w.usize(atexit.len());
        for (f, args, kw) in &atexit {
            self.value(w, f);
            self.values(w, args.iter());
            self.pairs(w, kw);
        }
        let search = self.it.codecs.search_path.clone();
        self.values(w, search.iter());
        for errors in [false, true] {
            let map = if errors { &self.it.codecs.errors } else { &self.it.codecs.cache };
            let mut entries: Vec<(String, Value)> = map.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            w.usize(entries.len());
            for (name, v) in entries {
                w.str(&name);
                self.value(w, &v);
            }
        }
        w.bool(self.it.codecs.builtin_errors_ready);
        w.bool(self.it.codecs.encodings_imported);
        let (weak_zones, strong_zones) = crate::builtins::zoneinfom::_zoneinfo::caches(self.it);
        self.opt(w, &weak_zones);
        w.usize(strong_zones.len());
        for (key, zone) in &strong_zones {
            self.value(w, key);
            self.value(w, zone);
        }
        let limit = crate::builtins::csvm::field_limit(self.it);
        w.bool(limit.is_some());
        if let Some(limit) = limit {
            w.iv(limit);
        }
        w.bool(crate::collect::enabled());
        crate::collect::thresholds().into_iter().for_each(|n| w.usize(n));
        for hooks in crate::builtins::posixm::posix::fork_hooks(self.it).map(|hooks| hooks.clone()) {
            self.values(w, hooks.iter());
        }
        w.u64_le(self.it.threads.switch_interval_us);
        let timeout = *crate::builtins::socketm::_socket::default_timeout(self.it);
        w.bool(timeout.is_some());
        timeout.into_iter().for_each(|t| w.f64(t));
        Ok(())
    }

    /// What is only known once all objects are written.
    fn rest(&mut self, w: &mut Writer) {
        // Written here, so that the way to an object in `__main__` does not start at it.
        let main = self.it.main_globals.as_ref().and_then(|d| self.objects.known(address(d)));
        w.uv(main.map_or(0, |id| u64::from(id) + 1));
        let classes: Vec<u32> = self
            .it
            .subclass_registry
            .iter()
            .filter_map(|weak| weak.upgrade())
            .filter_map(|class| self.objects.known(address(&class)))
            .filter(|&id| id as usize >= self.filled)
            .collect();
        w.usize(classes.len());
        classes.into_iter().for_each(|id| w.uv(id.into()));
    }

    /// The way to the object that is written, as a script would write it.
    fn way(&self) -> String {
        let Some(now) = self.objects.now() else { return "a value".into() };
        let path = self.objects.path(now);
        let first = path[0];
        let root = self.anchors.filled.iter().find(|(_, o)| Obj::ptr_eq(o, first)).map(|(name, _)| name);
        let (mut way, mut attributes) = match root {
            Some(name) => match name.strip_suffix(".__dict__") {
                Some(module) => (module.to_owned(), true),
                None => (name.clone(), false),
            },
            None => (format!("a held {}", self.it.tp_name_of(&Value::Obj(first.clone()))), false),
        };
        for pair in path.windows(2) {
            let (parent, child) = (pair[0], pair[1]);
            if parent.dict.borrow().as_ref().is_some_and(|d| Obj::ptr_eq(d, child)) {
                attributes = true;
                continue;
            }
            way.push_str(&step(parent, child, attributes));
            attributes = false;
        }
        way
    }

    fn contents(&mut self, w: &mut Writer, o: &Obj) -> Result<(), String> {
        write_number(w, self.number(o));
        match &o.kind {
            Kind::Dict(d) => {
                w.u8(K_DICT);
                self.entries(w, &d.borrow(), false, 0)?;
            }
            Kind::Set(d) => {
                w.u8(K_SET);
                self.entries(w, &d.borrow(), true, 0)?;
            }
            Kind::List(items) => {
                w.u8(K_LIST);
                let items = items.borrow().clone();
                self.values(w, items.iter());
            }
            Kind::ByteArray(store) => {
                w.u8(K_BYTEARRAY);
                w.bytes(&store.to_vec());
            }
            Kind::Opaque(payload) => {
                w.u8(K_OPAQUE);
                let payload = payload.try_borrow().map_err(|_| "it is in use")?;
                super::opaque::save(&**payload, self, w)?;
            }
            _ => return Err("it cannot be filled".into()),
        }
        Ok(())
    }

    fn object(&mut self, w: &mut Writer, o: &Obj) -> Result<(), String> {
        let cls = (*o.cls).clone();
        let dict = o.dict.borrow().clone();
        let finalized = o.gc.slot.flags.get() & GC_FINALIZED != 0;
        let mut flags = if finalized { F_FINALIZED } else { 0 };
        flags |= if cls.is_some() { F_CLASS } else { 0 };
        flags |= if dict.is_some() { F_DICT } else { 0 };
        w.u8(flags);
        for part in [&cls, &dict].into_iter().flatten() {
            self.obj(w, part);
        }
        write_number(w, self.number(o));
        match &o.kind {
            Kind::Instance => w.u8(K_INSTANCE),
            Kind::Str(s) => {
                w.u8(K_STR);
                w.str(&s.s);
            }
            Kind::Int(n) => {
                w.u8(K_INT);
                write_big(w, n);
            }
            Kind::Float(f) => {
                w.u8(K_FLOAT);
                w.f64(*f);
            }
            Kind::Complex(re, im) => {
                w.u8(K_COMPLEX);
                w.f64(*re);
                w.f64(*im);
            }
            Kind::Tuple(items) => {
                w.u8(K_TUPLE);
                self.values(w, items.iter());
            }
            Kind::List(items) => {
                w.u8(K_LIST);
                let items = items.borrow().clone();
                self.values(w, items.iter());
            }
            Kind::Dict(d) => {
                w.u8(K_DICT);
                self.entries(w, &d.borrow(), false, 0)?;
            }
            Kind::Set(d) => {
                w.u8(K_SET);
                self.entries(w, &d.borrow(), true, 0)?;
            }
            Kind::FrozenSet(d) => {
                w.u8(K_FROZENSET);
                self.entries(w, &d.borrow(), true, 0)?;
            }
            Kind::Bytes(b) => {
                w.u8(K_BYTES);
                w.bytes(b);
            }
            Kind::ByteArray(store) => {
                w.u8(K_BYTEARRAY);
                w.bytes(&store.to_vec());
            }
            Kind::Type(td) => {
                if td.flags.get() & TF_HEAP == 0 {
                    return Err(format!("it is the type '{}' of the interpreter, which cannot be found again", td.name.borrow()));
                }
                w.u8(K_TYPE);
                self.class(w, td);
            }
            Kind::Function(f) => {
                w.u8(K_FUNCTION);
                self.function(w, f)?;
            }
            Kind::Method(f, this) => {
                w.u8(K_METHOD);
                self.value(w, f);
                self.value(w, this);
            }
            Kind::Native(n) => return Err(format!("it is the function '{}' of the interpreter or the host, which cannot be found again", n.name)),
            Kind::Module => w.u8(K_MODULE),
            Kind::Cell(cell) => {
                w.u8(K_CELL);
                let v = cell.borrow().clone();
                self.opt(w, &v);
            }
            Kind::Code(code) => {
                w.u8(K_CODE);
                self.code(w, code)?;
            }
            Kind::Generator(g) => {
                w.u8(K_GENERATOR);
                self.generator(w, g)?;
            }
            Kind::Exception(data) => {
                w.u8(K_EXCEPTION);
                self.exception(w, data)?;
            }
            Kind::Slice(a, b, c) => {
                w.u8(K_SLICE);
                for v in [a, b, c] {
                    self.value(w, v);
                }
            }
            Kind::Range(r) => {
                w.u8(K_RANGE);
                for n in [r.start, r.stop, r.step] {
                    w.iv(n);
                }
            }
            Kind::BigRange(r) => {
                w.u8(K_BIG_RANGE);
                r.iter().for_each(|n| write_big(w, n));
            }
            Kind::Iter(state) => {
                w.u8(K_ITER);
                let state = state.try_borrow().map_err(|_| "it is an iterator that runs")?;
                self.iterator(w, &state)?;
            }
            Kind::Property(p) => {
                w.u8(K_PROPERTY);
                for v in [&p.fget, &p.fset, &p.fdel, &p.doc] {
                    self.value(w, v);
                }
                let name = p.name.borrow().clone();
                self.opt(w, &name);
            }
            Kind::StaticMethod(f) => {
                w.u8(K_STATIC_METHOD);
                self.value(w, f);
            }
            Kind::ClassMethod(f) => {
                w.u8(K_CLASS_METHOD);
                self.value(w, f);
            }
            Kind::Super(a, b, c) => {
                w.u8(K_SUPER);
                for v in [a, b, c] {
                    self.value(w, v);
                }
            }
            Kind::DictView(dict, kind) => {
                w.u8(K_DICT_VIEW);
                self.obj(w, dict);
                w.u8(view_tag(*kind));
            }
            Kind::Frame => return Err("it is a frame, which cannot be saved".into()),
            Kind::AsyncGenValue(v) => {
                w.u8(K_ASYNC_GEN_VALUE);
                self.value(w, v);
            }
            Kind::Opaque(payload) => {
                let payload = payload.try_borrow().map_err(|_| "it is in use")?;
                if lumen_bind::stored_class_of(&**payload).is_some() {
                    w.u8(K_HOST);
                    lumen_bind::write_stored(w, &**payload).expect("its class is there")?;
                } else if super::opaque::is_kept(o) {
                    w.u8(K_OPAQUE);
                    super::opaque::save(&**payload, self, w)?;
                } else {
                    let name = self.it.tp_name_of(&Value::Obj(o.clone()));
                    return Err(format!("it is a '{name}' object, which has no way to be saved"));
                }
            }
        }
        Ok(())
    }

    fn class(&mut self, w: &mut Writer, td: &TypeData) {
        w.str(&td.name.borrow());
        let qualname = td.qualname.borrow().clone();
        w.bool(qualname.is_some());
        if let Some(q) = qualname {
            w.str(&q);
        }
        for list in [&td.bases, &td.mro] {
            let list = list.borrow().clone();
            w.usize(list.len());
            list.iter().for_each(|c| self.obj(w, c));
        }
        let layout = LAYOUTS.iter().position(|l| *l == td.layout.get()).unwrap_or(0);
        w.usize(layout);
        w.uv((td.flags.get() & !TF_WATCHED).into());
        let slots = td.slots.borrow().clone();
        w.bool(slots.is_some());
        if let Some(slots) = slots {
            w.usize(slots.len());
            slots.iter().for_each(|s| w.str(s));
        }
    }

    fn function(&mut self, w: &mut Writer, f: &Function) -> Result<(), String> {
        let code = f.code.borrow().clone();
        self.code(w, &code)?;
        self.obj(w, &f.globals);
        let defaults = f.defaults.borrow().clone();
        self.values(w, defaults.iter());
        let kwdefaults = f.kwdefaults.borrow().clone();
        self.pairs(w, &kwdefaults);
        w.usize(f.closure.len());
        f.closure.iter().for_each(|c| self.obj(w, c));
        w.str(&f.name.borrow());
        w.str(&f.qualname.borrow());
        let annotations = f.annotations.borrow().clone();
        self.opt_obj(w, &annotations);
        let annotate = f.annotate.borrow().clone();
        self.opt_obj(w, &annotate);
        let params = f.type_params.borrow().clone();
        self.opt(w, &params);
        Ok(())
    }

    fn generator(&mut self, w: &mut Writer, g: &GenData) -> Result<(), String> {
        let state = g.state.try_borrow().map_err(|_| "it is a generator that runs")?;
        w.u8(match g.kind {
            GenKind::Generator => 0,
            GenKind::Coroutine => 1,
            GenKind::AsyncGen => 2,
        });
        w.str(&g.name.borrow());
        w.str(&g.qualname.borrow());
        w.bool(g.running_async.get());
        w.bool(g.hooks_inited.get());
        let frame = match state.state() {
            State::Running => return Err("it is a generator that runs".into()),
            State::Done => return Ok(w.u8(G_DONE)),
            State::Created(f) => {
                w.u8(G_CREATED);
                f
            }
            State::Suspended(f) => {
                w.u8(G_SUSPENDED);
                f
            }
        };
        if frame.trace.is_some() {
            return Err("it is a generator that is traced".into());
        }
        let (Some(func), Some(thread)) = (&frame.func, &frame.sh) else {
            return Err("it is a generator without a function".into());
        };
        let Kind::Function(f) = &func.kind else { return Err("it is a generator without a function".into()) };
        if !Rc::ptr_eq(&f.code.borrow(), &frame.code) {
            return Err("the code of its function was replaced after it started".into());
        }
        self.code(w, &frame.code)?;
        self.obj(w, &frame.globals);
        self.obj(w, func);
        w.usize(frame.pc);
        self.opt_obj(w, &frame.handled);
        thread.save(w, self, |v| match v {
            Value::Unbound => f.shared.closure(f).map(|c| NonNull::<Closure<Interp>>::from(c)),
            v => closure_in::<Interp>(v),
        })
    }

    fn exception(&mut self, w: &mut Writer, data: &std::cell::RefCell<ExcData>) -> Result<(), String> {
        let d = data.try_borrow().map_err(|_| "it is in use")?;
        self.value(w, &d.args);
        self.opt_obj(w, &d.cause);
        self.opt_obj(w, &d.context);
        w.bool(d.suppress_context);
        w.bool(d.ctx_set);
        w.usize(d.tb.len());
        for entry in &d.tb {
            if entry.frame.is_some() {
                return Err("its traceback holds a frame, which cannot be saved (set `__traceback__` to None)".into());
            }
            w.str(&entry.file);
            w.uv(entry.line.into());
            w.uv(entry.lasti.into());
            w.str(&entry.name);
            self.code(w, &entry.code)?;
            self.obj(w, &entry.globals);
        }
        Ok(())
    }

    fn iterator(&mut self, w: &mut Writer, state: &IterState) -> Result<(), String> {
        match state {
            IterState::List { list, idx } => self.indexed(w, I_LIST, list, *idx),
            IterState::Tuple { tup, idx } => self.indexed(w, I_TUPLE, tup, *idx),
            IterState::Str { s, pos } => self.indexed(w, I_STR, s, *pos),
            IterState::Bytes { b, idx } => self.indexed(w, I_BYTES, b, *idx),
            IterState::Range { cur, stop, step } => {
                w.u8(I_RANGE);
                for n in [cur, stop, step] {
                    w.iv(*n);
                }
            }
            IterState::Dict { dict, pos, len, kind } => {
                let Kind::Dict(d) = &dict.kind else { return Err("it is an iterator over no dict".into()) };
                let before = live_before(&d.borrow(), *pos);
                self.indexed(w, I_DICT, dict, before);
                w.usize(*len);
                w.u8(view_tag(*kind));
            }
            IterState::Set { set, pos, len } => {
                let (Kind::Set(d) | Kind::FrozenSet(d)) = &set.kind else { return Err("it is an iterator over no set".into()) };
                let d = d.borrow();
                let before = live_before(&d, *pos);
                w.u8(I_SET);
                self.obj(w, set);
                w.usize(*len);
                // The order of a set is another in the new process: keep what was not given yet.
                let rest = before > 0 && *len == d.len();
                w.bool(rest);
                if rest {
                    self.entries(w, &d, true, before)?;
                }
            }
            IterState::Seq { obj, idx } => {
                w.u8(I_SEQ);
                self.value(w, obj);
                w.iv(*idx);
            }
            IterState::CallIter { f, sentinel, done } => {
                w.u8(I_CALL);
                self.value(w, f);
                self.value(w, sentinel);
                w.bool(*done);
            }
            IterState::Reversed { seq, idx } => {
                w.u8(I_REVERSED);
                self.value(w, seq);
                w.iv(*idx);
            }
            IterState::Enumerate { it, idx } => {
                w.u8(I_ENUMERATE);
                self.value(w, it);
                w.iv(*idx);
            }
            IterState::Zip { its, strict } => {
                w.u8(I_ZIP);
                self.values(w, its.iter());
                w.bool(*strict);
            }
            IterState::Map { f, its, strict } => {
                w.u8(I_MAP);
                self.value(w, f);
                self.values(w, its.iter());
                w.bool(*strict);
            }
            IterState::Filter { f, it } => {
                w.u8(I_FILTER);
                self.value(w, f);
                self.value(w, it);
            }
            IterState::Empty => w.u8(I_EMPTY),
            IterState::Native(_) => return Err("it is an iterator of native code, which has no way to be saved".into()),
            IterState::Running => return Err("it is an iterator that runs".into()),
        }
        Ok(())
    }

    fn indexed(&mut self, w: &mut Writer, tag: u8, of: &Obj, at: usize) {
        w.u8(tag);
        self.obj(w, of);
        w.usize(at);
    }
}

impl Encode<Interp> for Saver<'_> {
    fn encode_value(&mut self, w: &mut Writer, v: &Value) -> Result<(), String> {
        self.value(w, v);
        Ok(())
    }

    fn encode_data(&mut self, _: &mut Writer, _: &PyProto) -> Result<(), String> {
        Err("a thread holds no prototypes".into())
    }
}

fn write_big(w: &mut Writer, n: &crate::pyint::BigInt) {
    let (negative, words) = n.words();
    w.bool(negative);
    w.usize(words.len());
    words.iter().for_each(|&word| w.u64_le(word));
}

fn view_tag(kind: ViewKind) -> u8 {
    match kind {
        ViewKind::Keys => 0,
        ViewKind::Values => 1,
        ViewKind::Items => 2,
    }
}

pub(super) const LAYOUTS: [Layout; 17] = [
    Layout::Object,
    Layout::Int,
    Layout::Float,
    Layout::Complex,
    Layout::Str,
    Layout::Tuple,
    Layout::List,
    Layout::Dict,
    Layout::Set,
    Layout::FrozenSet,
    Layout::Bytes,
    Layout::ByteArray,
    Layout::Exception,
    Layout::Type,
    Layout::Module,
    Layout::Function,
    Layout::Other,
];

/// How many entries there are before the place `pos` of a dict or set.
fn live_before(d: &PyDict, pos: usize) -> usize {
    let (mut at, mut count) = (0, 0);
    while let Some(next) = d.next_live(at).filter(|&next| next < pos) {
        count += 1;
        at = next + 1;
    }
    count
}

/// How a script gets from `parent` to `child`.
fn step(parent: &Obj, child: &Obj, attributes: bool) -> String {
    let is = |v: &Value| matches!(v, Value::Obj(o) if Obj::ptr_eq(o, child));
    match &parent.kind {
        Kind::Dict(d) => {
            let d = d.borrow();
            let Some(e) = d.iter().find(|e| is(&e.val)) else { return " (a key)".into() };
            match e.key.as_str() {
                Some(name) if attributes => format!(".{name}"),
                Some(name) => format!("['{name}']"),
                None => match e.key {
                    Value::Int(i) => format!("[{i}]"),
                    _ => "[?]".into(),
                },
            }
        }
        Kind::List(items) => index_step(items.borrow().iter().position(is)),
        Kind::Tuple(items) => index_step(items.iter().position(is)),
        Kind::Cell(_) => ".cell_contents".into(),
        Kind::Function(f) => match f.closure.iter().position(|c| Obj::ptr_eq(c, child)) {
            Some(i) => format!(".__closure__[{i}]"),
            None => " (a part of the function)".into(),
        },
        Kind::Type(_) if parent.cls.as_ref().is_some_and(|c| Obj::ptr_eq(c, child)) => ".__class__".into(),
        _ => match &*parent.cls {
            Some(cls) if Obj::ptr_eq(cls, child) => ".__class__".into(),
            _ => {
                let name = parent.dict.borrow().as_ref().and_then(|d| dict_get_str(d, "__name__"));
                match name.as_ref().and_then(Value::as_str) {
                    Some(name) => format!(" (a part of {name})"),
                    None => " (a part of it)".into(),
                }
            }
        },
    }
}

fn index_step(i: Option<usize>) -> String {
    i.map_or_else(|| " (a part of it)".into(), |i| format!("[{i}]"))
}
