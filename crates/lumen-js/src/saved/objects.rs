//! Objects and scopes in a saved state: what each has beside its properties.

use std::rc::Rc;

use lumen_common::buffer::ByteStore;

use super::builtins::{shown_key, Baseline};
use super::{what, Contents, Kind, Loader, Reader, Saver, Thing, Writer};
use crate::ast::Function;
use crate::builtins::collection_data::{CollectionData, CollectionKind, Entries};
use crate::builtins::collections::Cursor;
use crate::builtins::from_async::FromAsync;
use crate::builtins::weakrefs::WeakParts;
use crate::bytecode::ctor_plan::PlanState;
use crate::coroutine::{Coroutine, Resume, StepCoro, Suspended};
use crate::eval::promise_fast::{Combinator, PromiseSlot, Reaction, ResolverCell};
use crate::interpreter::{Binding, ClassInfo, Env, FieldInit, Interp};
use crate::ir::suspend::ParkedCoro;
use crate::modules::NsBinding;
use crate::temporal::{IsoDate, IsoDuration, IsoTime, Temporal};
use crate::value::{Callable, Exotic, Gc, NativeFn, Object, PackedValue, Property, TaInfo, TaKind, Value};

/// How an object behaves when it is called, or what it holds.
mod call {
    pub const NONE: u8 = 0;
    pub const NATIVE: u8 = 1;
    pub const USER: u8 = 2;
    pub const BOUND: u8 = 3;
    pub const ACCESSOR_GET: u8 = 4;
    pub const ACCESSOR_SET: u8 = 5;
    pub const PROP_GET: u8 = 6;
    pub const PROP_SET: u8 = 7;
    pub const PROMISE: u8 = 8;
    pub const RESOLVER: u8 = 9;
    pub const CELL: u8 = 10;
    pub const ITERATOR: u8 = 11;
    pub const ENTRIES: u8 = 12;
    pub const CURSOR: u8 = 13;
    pub const SLOT: u8 = 14;
    pub const PATTERN: u8 = 15;
    pub const GENERATOR: u8 = 16;
}

/// What the interpreter keeps for an object. The last one is followed by [`more::NONE`].
mod more {
    pub const NONE: u8 = 0;
    pub const CLASS: u8 = 1;
    pub const ARGUMENTS: u8 = 2;
    pub const ARGUMENT_CELLS: u8 = 3;
    pub const VIEW: u8 = 4;
    pub const BUFFER: u8 = 5;
    pub const DATA_VIEW: u8 = 6;
    pub const PROXY: u8 = 7;
    pub const TEMPORAL: u8 = 8;
    pub const WEAK_REF: u8 = 9;
    pub const REGISTRY: u8 = 10;
    pub const ASYNC_GENERATOR: u8 = 11;
    pub const INSTANCE: u8 = 12;
    pub const NAMESPACE: u8 = 13;
}

const EXTENSIBLE: u8 = 1;
const PLAIN: u8 = 2;
const CONSTRUCTOR: u8 = 4;
const ELEMENTS: u8 = 8;

const WRITABLE: u8 = 1;
const ENUMERABLE: u8 = 2;
const CONFIGURABLE: u8 = 4;
const ACCESSOR: u8 = 8;
const GETTER: u8 = 16;
const SETTER: u8 = 32;

const EXOTICS: [Exotic; 10] = {
    use Exotic::*;
    [None, Arguments, Error, Date, BoolWrap, NumWrap, SymWrap, BigIntWrap, StrWrap, Array]
};

const VIEWS: [TaKind; 12] = {
    use TaKind::*;
    [I8, U8, U8Clamped, I16, U16, I32, U32, F16, F32, F64, I64, U64]
};

const COLLECTIONS: [CollectionKind; 4] = [CollectionKind::Map, CollectionKind::Set, CollectionKind::WeakMap, CollectionKind::WeakSet];

pub(super) enum Waiting {
    Body(ParkedCoro),
    Steps(FromAsync),
}

/// What a suspended body belongs to.
pub(crate) enum Holder {
    Generator(Gc),
    AsyncGenerator(Gc),
    Promise(Gc),
}

/// An error unless there is something to read.
fn one<T: Copy>(all: &[T], n: u8) -> Result<T, String> {
    all.get(usize::from(n)).copied().ok_or_else(|| "something of an unknown kind".to_owned())
}

/// A function that has nothing but `fields`, to write their expressions with.
fn code_of(fields: &[FieldInit]) -> Rc<Function> {
    let fields = fields.iter().map(|field| (Rc::from(""), field.init.clone())).collect();
    Rc::new(Function { fields: Some(fields), ..Function::synthetic(None, Vec::new(), true, false) })
}

impl Saver<'_> {
    pub(super) fn object_whole(&mut self, w: &mut Writer, g: &Gc, kind: Kind) -> Result<(), String> {
        match kind {
            Kind::Permanent(_) => return Ok(()),
            Kind::Builtin(node) => {
                let changed = self.pairs.changed(self.i, node);
                w.bool(changed);
                if changed {
                    self.contents(w, &g.borrow(), false);
                }
                return Ok(());
            }
            Kind::Host(_) => {
                self.i.materialize(g);
                self.contents(w, &g.borrow(), false);
                return Ok(());
            }
            Kind::Ordinary | Kind::Array => {}
        }
        self.i.materialize(g);
        let object = g.borrow();
        self.contents(w, &object, true);
        let exotic = EXOTICS.iter().position(|kind| *kind == object.exotic).ok_or("it is an object of an unknown kind")?;
        w.u8(exotic as u8);
        self.call(w, &object)?;
        self.more(w, g, &object)?;
        w.u8(more::NONE);
        Ok(())
    }

    /// With `apart`, the elements that are next to each other are not among the properties.
    fn contents(&mut self, w: &mut Writer, object: &Object, apart: bool) {
        self.maybe(w, object.proto.as_ref());
        let elements = if apart { object.props.packed() } else { &[] };
        let flag = |on: bool, flag: u8| if on { flag } else { 0 };
        w.u8(flag(object.extensible, EXTENSIBLE)
            | flag(object.ic_plain.get(), PLAIN)
            | flag(object.is_constructor, CONSTRUCTOR)
            | flag(!elements.is_empty(), ELEMENTS));
        let props: Vec<_> = if apart { object.props.iter_unpacked().collect() } else { object.props.iter().collect() };
        w.usize(props.len());
        for (key, p) in props {
            self.key(w, &key);
            self.property(w, &p);
        }
        if !elements.is_empty() {
            w.usize(elements.len());
            elements.iter().for_each(|v| self.value(w, &v.unpack()));
        }
    }

    fn property(&mut self, w: &mut Writer, p: &Property) {
        let flag = |on: bool, flag: u8| if on { flag } else { 0 };
        let flags = flag(p.writable(), WRITABLE) | flag(p.enumerable(), ENUMERABLE) | flag(p.configurable(), CONFIGURABLE);
        if !p.accessor() {
            w.u8(flags);
            return self.value(w, &p.value());
        }
        w.u8(flags | ACCESSOR | flag(p.getter().is_some(), GETTER) | flag(p.setter().is_some(), SETTER));
        p.getter().into_iter().chain(p.setter()).for_each(|v| self.value(w, v));
    }

    pub(crate) fn some_value(&mut self, w: &mut Writer, v: Option<&Value>) {
        w.bool(v.is_some());
        v.iter().for_each(|v| self.value(w, v));
    }

    fn native(&mut self, w: &mut Writer, f: NativeFn, object: &Object) -> Result<(), String> {
        if let Some(name) = Baseline::get().internal.name(f) {
            w.u8(0);
            w.str(name);
            return Ok(());
        }
        if let Some(node) = self.pairs.with_code(f) {
            w.u8(1);
            w.uv(node.into());
            return Ok(());
        }
        let name = object.props.get("name").filter(|p| !p.accessor()).map(|p| p.value());
        let name = match &name {
            Some(Value::Str(name)) if !name.is_empty() => format!("the function '{name}'"),
            _ => "a function".to_owned(),
        };
        Err(format!("it is {name} of the host, which `Engine::name_host_objects` or `Engine::set_permanent` can give a name"))
    }

    fn call(&mut self, w: &mut Writer, object: &Object) -> Result<(), String> {
        match &object.call {
            // A view finds its elements again.
            Callable::None | Callable::View(_) => w.u8(call::NONE),
            Callable::Native(f) => {
                w.u8(call::NATIVE);
                self.native(w, *f, object)?;
            }
            Callable::NativeData(_) => return Err("it is a function of the host, which `Engine::name_host_objects` or `Engine::set_permanent` can give a name".into()),
            Callable::User(user) => {
                w.u8(call::USER);
                self.function(w, &user.func);
                self.env(w, Some(&user.env));
                w.bool(user.body.is_some());
                user.body.iter().try_for_each(|body| self.closure(w, body))?;
            }
            Callable::Bound(bound) => {
                w.u8(call::BOUND);
                self.object(w, &bound.target);
                self.value(w, &bound.this);
                self.values(w, &bound.args);
            }
            Callable::WrappedShadow(_) | Callable::WrappedCross(_) => return Err("it is a function of another realm".into()),
            Callable::AccessorGet(name) => self.about(w, call::ACCESSOR_GET, name),
            Callable::AccessorSet(name) => self.about(w, call::ACCESSOR_SET, name),
            Callable::PropGet(name) => self.about(w, call::PROP_GET, name),
            Callable::PropSet(name) => self.about(w, call::PROP_SET, name),
            Callable::Promise(slot) => {
                w.u8(call::PROMISE);
                self.promise(w, slot)?;
            }
            Callable::Resolver(resolves, cell) => {
                w.u8(call::RESOLVER);
                w.bool(*resolves);
                let at = Rc::as_ptr(cell) as usize;
                if !self.resolvers.refer(w, at) {
                    self.value(w, &cell.promise);
                    w.bool(cell.already.get());
                    self.resolvers.add(at);
                }
            }
            Callable::SplitView(_) => return Err("it is a list that is not made yet".into()),
            Callable::Cell(v) => {
                w.u8(call::CELL);
                self.value(w, &v.unpack());
            }
            Callable::Iterator(parts) => {
                w.u8(call::ITERATOR);
                parts.iter().for_each(|v| self.value(w, v));
            }
            Callable::Entries(at) => {
                w.u8(call::ENTRIES);
                // SAFETY: the interpreter keeps the entries while the object is there.
                self.entries(w, unsafe { at.as_ref() });
            }
            Callable::Cursor(cursor) => {
                w.u8(call::CURSOR);
                self.maybe(w, cursor.over.as_ref());
                let (at, gives) = cursor.parts();
                w.uv(at);
                w.u8(gives);
            }
            Callable::Slot(v) => {
                w.u8(call::SLOT);
                self.value(w, &v.unpack());
            }
            Callable::Pattern(pattern) => {
                w.u8(call::PATTERN);
                w.str(&pattern.source);
                w.str(&pattern.flags);
            }
            Callable::Generator(body) => {
                w.u8(call::GENERATOR);
                body.with(|body| self.coroutine(w, body)).ok_or("it is a generator that runs")??;
            }
        }
        Ok(())
    }

    fn about(&mut self, w: &mut Writer, kind: u8, name: &Rc<str>) {
        w.u8(kind);
        self.key(w, name);
    }

    fn coroutine(&mut self, w: &mut Writer, body: &Coroutine) -> Result<(), String> {
        match body {
            Coroutine::Ir(body) => {
                w.bool(false);
                body.save(self, w)
            }
            Coroutine::Steps(body) => {
                w.bool(true);
                body.save(self, w)
            }
            _ => Err("it is suspended in code that cannot be saved".into()),
        }
    }

    fn promise(&mut self, w: &mut Writer, slot: &PromiseSlot) -> Result<(), String> {
        w.u8(slot.status);
        for flag in [slot.realm_key != 0, slot.tracked, slot.handled] {
            w.bool(flag);
        }
        self.value(w, &slot.value);
        let reactions: Vec<_> = slot.first.iter().chain(slot.rest.iter().flat_map(|rest| rest.iter())).collect();
        w.usize(reactions.len());
        for r in reactions {
            for v in [&r.on_f, &r.on_r, &r.result, &r.context.unpack()] {
                self.value(w, v);
            }
            w.u8(r.kind);
            w.uv(r.idx.into());
        }
        w.bool(slot.comb.is_some());
        if let Some(comb) = &slot.comb {
            self.values(w, &comb.values);
            w.usize(comb.remaining);
            w.bool(comb.already);
        }
        w.bool(slot.coro.is_some());
        slot.coro.as_ref().map_or(Ok(()), |body| self.coroutine(w, body))
    }

    fn entries(&mut self, w: &mut Writer, entries: &CollectionData) {
        w.u8(COLLECTIONS.iter().position(|kind| *kind == entries.kind()).expect("all of them") as u8);
        w.usize(entries.len());
        let mut cursor = 0;
        while let Some((key, value)) = entries.next(&mut cursor) {
            w.uv(cursor - 1);
            self.value(w, &key.unpack());
            if entries.has_values() {
                self.value(w, &value.unpack());
            }
        }
        w.uv(entries.next_number());
    }

    fn more(&mut self, w: &mut Writer, g: &Gc, object: &Object) -> Result<(), String> {
        let (i, at) = (self.i, Gc::as_ptr(g) as usize);
        if let Some(class) = i.class_info.get(&at) {
            w.u8(more::CLASS);
            w.usize(class.fields.len());
            if !class.fields.is_empty() {
                let src = match &object.call {
                    Callable::User(user) => crate::interpreter::stack_trace::source_of(&user.func),
                    _ => None,
                };
                let src = src.unwrap_or_else(|| self.no_source.clone());
                self.source(w, &src);
                w.bytes(&crate::snapshot::encode_function(&code_of(&class.fields), &src));
                for field in &class.fields {
                    self.key(w, &Rc::from(&*field.key));
                    self.values(w, &field.transforms);
                }
            }
            self.env(w, Some(&class.field_env));
            w.bool(class.derived);
            self.values(w, &class.instance_initializers);
            w.usize(class.private_members.len());
            for (name, p) in &class.private_members {
                w.str(name);
                self.property(w, p);
            }
            w.bool(matches!(class.plan, PlanState::Off));
        }
        if let Some((env, names)) = i.mapped_arguments.get(&at) {
            w.u8(more::ARGUMENTS);
            self.env(w, Some(env));
            w.usize(names.len());
            for name in names {
                w.bool(name.is_some());
                name.iter().for_each(|name| w.str(name));
            }
        }
        if let Some(cells) = i.mapped_cells.get(&at) {
            w.u8(more::ARGUMENT_CELLS);
            w.usize(cells.len());
            cells.iter().for_each(|cell| self.maybe(w, cell.as_ref()));
        }
        if let Some(info) = i.typed_arrays.get(&at) {
            w.u8(more::VIEW);
            self.value(w, i.ta_buffer.get(&at).ok_or("it is a view without a buffer")?);
            w.usize(info.offset);
            w.usize(info.len);
            w.u8(VIEWS.iter().position(|kind| *kind == info.kind).expect("all of them") as u8);
            w.bool(info.track);
        }
        if i.shared_buffers.contains_key(&at) {
            return Err("it is memory that others can share".into());
        }
        if let Some(store) = i.array_buffers.get(&at) {
            if store.is_external() || store.is_metadata_only() || store.is_pinned() {
                return Err("its memory belongs to the host".into());
            }
            w.u8(more::BUFFER);
            w.bytes(&store.to_vec());
            w.bool(store.is_resizable());
            w.usize(store.max_len());
            w.bool(store.is_readonly());
        }
        if let Some((_, offset, len, track)) = i.data_views.get(&at) {
            w.u8(more::DATA_VIEW);
            self.value(w, &object.props.get("\u{0}dv_buffer").ok_or("it is a view without a buffer")?.value());
            w.usize(*offset);
            w.usize(*len);
            w.bool(*track);
        }
        if let Some((target, handler)) = i.proxies.get(&at) {
            w.u8(more::PROXY);
            self.value(w, target);
            self.value(w, handler);
        }
        if let Some(temporal) = i.temporal.get(&at) {
            w.u8(more::TEMPORAL);
            self.temporal(w, temporal);
            let calendar = i.temporal_cal.get(&at);
            w.bool(calendar.is_some());
            calendar.iter().for_each(|calendar| w.str(calendar));
        }
        match i.weak_parts(g) {
            Some(WeakParts::Ref(target)) => {
                w.u8(more::WEAK_REF);
                self.some_value(w, target.as_ref());
            }
            Some(WeakParts::Registry(cells)) => {
                w.u8(more::REGISTRY);
                w.usize(cells.len());
                for (target, held, token) in &cells {
                    self.value(w, target);
                    self.value(w, held);
                    self.some_value(w, token.as_ref());
                }
            }
            None => {}
        }
        if i.async_gens.contains(&at) {
            w.u8(more::ASYNC_GENERATOR);
            w.bool(i.async_gen_busy.contains(&at));
            let requests: Vec<_> = i.async_gen_queue.get(&at).into_iter().flatten().collect();
            w.usize(requests.len());
            for (promise, signal) in requests {
                self.value(w, promise);
                let (kind, v) = match signal {
                    Resume::Next(v) => (0, v),
                    Resume::Return(v) => (1, v),
                    Resume::Throw(v) => (2, v),
                };
                w.u8(kind);
                self.value(w, v);
            }
            self.coroutine(w, i.generators.get(&at).ok_or("it is a generator that runs")?)?;
        }
        let write = |data: &dyn std::any::Any| {
            w.u8(more::INSTANCE);
            lumen_bind::write_stored(w, data)
        };
        if let Some(written) = crate::embed_convert::stored_instance(i, g, write) {
            written??;
        }
        if let Some(exports) = i.module_ns.get(&at) {
            w.u8(more::NAMESPACE);
            w.usize(exports.len());
            for (name, export) in exports {
                w.str(name);
                match export {
                    NsBinding::Live(env, local) => {
                        self.env(w, Some(env));
                        w.str(local);
                    }
                    NsBinding::Static(v) => {
                        self.env(w, None);
                        self.value(w, v);
                    }
                }
            }
        }
        if i.shadow_realms.contains_key(&at) || i.deferred_ns.contains_key(&at) {
            return Err("it is a realm or a module that is not loaded yet".into());
        }
        Ok(())
    }

    fn temporal(&mut self, w: &mut Writer, temporal: &Temporal) {
        let date = |w: &mut Writer, d: &IsoDate| {
            w.iv(d.year);
            w.u8(d.month);
            w.u8(d.day);
        };
        let time = |w: &mut Writer, t: &IsoTime| {
            [t.hour, t.minute, t.second].into_iter().for_each(|n| w.u8(n));
            [t.ms, t.us, t.ns].into_iter().for_each(|n| w.uv(n.into()));
        };
        let wide = |w: &mut Writer, n: i128| {
            w.u64_le(n as u64);
            w.u64_le((n >> 64) as u64);
        };
        match temporal {
            Temporal::Date(d) => {
                w.u8(0);
                date(w, d);
            }
            Temporal::Time(t) => {
                w.u8(1);
                time(w, t);
            }
            Temporal::DateTime(d, t) => {
                w.u8(2);
                date(w, d);
                time(w, t);
            }
            Temporal::YearMonth(d) => {
                w.u8(3);
                date(w, d);
            }
            Temporal::MonthDay(d) => {
                w.u8(4);
                date(w, d);
            }
            Temporal::Duration(d) => {
                w.u8(5);
                [d.years, d.months, d.weeks, d.days, d.hours, d.minutes, d.seconds, d.ms, d.us, d.ns].into_iter().for_each(|n| w.f64(n));
            }
            Temporal::Instant(ns) => {
                w.u8(6);
                wide(w, *ns);
            }
            Temporal::Zoned { epoch_ns, offset_ns, tz } => {
                w.u8(7);
                wide(w, *epoch_ns);
                w.iv(*offset_ns);
                w.str(tz);
            }
        }
    }

    pub(super) fn scope(&mut self, w: &mut Writer, env: &Env) {
        let scope = env.borrow();
        self.env(w, scope.parent.as_ref());
        w.u8(scope.vars.scope_flags());
        self.some_value(w, scope.with_obj());
        w.usize(scope.lexical_names().len());
        scope.lexical_names().for_each(|name| self.key(w, name));
        w.usize(scope.imports().len());
        for (name, (from, local)) in scope.imports() {
            self.key(w, name);
            self.env(w, Some(from));
            w.str(local);
        }
        // Many of them are in the order of their hashes.
        let mut vars: Vec<_> = scope.vars.iter().collect();
        vars.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
        w.usize(vars.len());
        for (name, b) in vars {
            self.key(w, name);
            let flags = [b.mutable, b.initialized, b.import, b.deletable, b.strict_immutable];
            w.u8(flags.iter().rev().fold(0, |all, flag| all << 1 | u8::from(*flag)));
            self.value(w, &b.value);
        }
    }
}

/// A scope that was read.
pub(super) struct ScopeParts {
    pub parent: Option<Env>,
    pub flags: u8,
    pub with_obj: Option<Value>,
    pub lexical_names: Vec<Rc<str>>,
    pub imports: Vec<(Rc<str>, (Env, String))>,
    pub vars: Vec<(Rc<str>, Binding)>,
}

impl ScopeParts {
    pub fn give(self, env: &Env) {
        let mut scope = env.borrow_mut();
        scope.fill(self.parent, self.flags, self.with_obj, self.lexical_names, self.imports);
        for (name, binding) in self.vars {
            scope.vars.insert(name, binding);
        }
    }
}

impl Loader<'_> {
    pub(super) fn object_whole(&mut self, r: &mut Reader<'_>, g: &Gc, kind: Kind) -> Result<(), String> {
        match kind {
            Kind::Permanent(_) => return Ok(()),
            Kind::Builtin(node) => {
                if r.bool()? {
                    let contents = self.contents(r)?;
                    self.changed.insert(node, contents);
                }
                return Ok(());
            }
            Kind::Host(_) => {
                let contents = self.contents(r)?;
                self.pending.push((g.clone(), contents));
                return Ok(());
            }
            Kind::Ordinary | Kind::Array => {}
        }
        let contents = self.contents(r)?;
        let plain = contents.plain;
        let exotic = one(&EXOTICS, r.u8()?)?;
        if (exotic == Exotic::Array) != (kind == Kind::Array) {
            return Err("an object of another kind".into());
        }
        contents.give(g)?;
        let call = self.call(r, g)?;
        {
            let mut object = g.borrow_mut();
            match call {
                Callable::Slot(v) => object.set_exotic(exotic, Some(v.unpack())),
                call => {
                    if exotic != Exotic::Array {
                        object.set_exotic(exotic, None);
                    }
                    object.call = call;
                }
            }
        }
        loop {
            match r.u8()? {
                more::NONE => break,
                kind => self.more(r, g, kind)?,
            }
        }
        let object = g.borrow();
        if !plain && object.ic_plain.get() {
            object.unplain();
        }
        Ok(())
    }

    fn contents(&mut self, r: &mut Reader<'_>) -> Result<Contents, String> {
        let proto = self.maybe(r)?;
        let flags = r.u8()?;
        let mut props = Vec::new();
        for _ in 0..r.count()? {
            props.push((self.key(r)?, self.property(r)?));
        }
        let mut elements = Vec::new();
        if flags & ELEMENTS != 0 {
            for _ in 0..r.count()? {
                elements.push(PackedValue::pack(self.value(r)?));
            }
        }
        let [extensible, plain, constructor] = [EXTENSIBLE, PLAIN, CONSTRUCTOR].map(|flag| flags & flag != 0);
        Ok(Contents { proto, extensible, plain, constructor, props, elements })
    }

    fn property(&mut self, r: &mut Reader<'_>) -> Result<Property, String> {
        let flags = r.u8()?;
        let has = |flag: u8| flags & flag != 0;
        if !has(ACCESSOR) {
            return Ok(Property::data(self.value(r)?, has(WRITABLE), has(ENUMERABLE), has(CONFIGURABLE)));
        }
        let get = has(GETTER).then(|| self.value(r)).transpose()?;
        let set = has(SETTER).then(|| self.value(r)).transpose()?;
        Ok(Property::accessor_prop(get, set, has(ENUMERABLE), has(CONFIGURABLE)))
    }

    pub(crate) fn some_value(&mut self, r: &mut Reader<'_>) -> Result<Option<Value>, String> {
        r.bool()?.then(|| self.value(r)).transpose()
    }

    fn native(&mut self, r: &mut Reader<'_>) -> Result<NativeFn, String> {
        let found = if r.u8()? == 0 { Baseline::get().internal.code(r.str()?) } else { self.pairs.code(r.u32()?) };
        found.ok_or_else(|| "a function in Rust that there is not".to_owned())
    }

    fn call(&mut self, r: &mut Reader<'_>, g: &Gc) -> Result<Callable, String> {
        let name = |l: &mut Self, r: &mut Reader<'_>| Ok::<_, String>(Rc::new(l.key(r)?));
        Ok(match r.u8()? {
            call::NONE => Callable::None,
            call::NATIVE => Callable::Native(self.native(r)?),
            call::USER => {
                let func = self.function(r)?;
                let env = self.env(r)?.ok_or("a function without a scope")?;
                match r.bool()? {
                    true => Callable::closure(func, env, self.closure(r)?),
                    false => Callable::user(func, env),
                }
            }
            call::BOUND => {
                let (target, this) = (self.object(r)?, self.value(r)?);
                Callable::bound(target, this, self.values(r)?)
            }
            call::ACCESSOR_GET => Callable::AccessorGet(name(self, r)?),
            call::ACCESSOR_SET => Callable::AccessorSet(name(self, r)?),
            call::PROP_GET => Callable::PropGet(name(self, r)?),
            call::PROP_SET => Callable::PropSet(name(self, r)?),
            call::PROMISE => Callable::Promise(self.promise(r, g)?),
            call::RESOLVER => {
                let resolves = r.bool()?;
                let cell = match self.resolvers.refer(r)? {
                    Some(cell) => cell,
                    None => {
                        let cell = ResolverCell { promise: self.value(r)?, already: r.bool()?.into() };
                        self.resolvers.add(Rc::new(cell))
                    }
                };
                Callable::Resolver(resolves, cell)
            }
            call::CELL => Callable::Cell(PackedValue::pack(self.value(r)?)),
            call::ITERATOR => Callable::Iterator(Box::new([self.value(r)?, self.value(r)?, self.value(r)?])),
            call::ENTRIES => {
                let entries = self.entries(r)?;
                let g = g.clone();
                self.later.push(Box::new(move |i| i.give_entries(&g, Entries::from(entries))));
                Callable::None
            }
            call::CURSOR => {
                let over = self.maybe(r)?;
                Callable::Cursor(Box::new(Cursor::from_parts(over, (r.uv()?, r.u8()?))))
            }
            call::SLOT => Callable::Slot(PackedValue::pack(self.value(r)?)),
            call::PATTERN => {
                let (source, flags) = (r.str()?, r.str()?);
                Callable::Pattern(self.i.compiled_regexp(source, flags).map_err(|_| "a pattern that is none")?)
            }
            call::GENERATOR => {
                self.coroutine(r, Holder::Generator(g.clone()))?;
                Callable::None
            }
            _ => return Err("an unknown kind of function".into()),
        })
    }

    fn coroutine(&mut self, r: &mut Reader<'_>, holder: Holder) -> Result<(), String> {
        let parked = match r.bool()? {
            false => Waiting::Body(ParkedCoro::read(self, r)?),
            true => Waiting::Steps(FromAsync::load(self, r)?),
        };
        self.parked.push((holder, parked));
        Ok(())
    }

    fn promise(&mut self, r: &mut Reader<'_>, g: &Gc) -> Result<Box<PromiseSlot>, String> {
        let status = r.u8()?;
        if status > crate::eval::promise_fast::FORWARDED {
            return Err("a promise in an unknown state".into());
        }
        let realm = if r.bool()? { Gc::as_ptr(&self.i.global) as usize } else { 0 };
        let mut slot = PromiseSlot::boxed(realm);
        slot.status = status;
        slot.tracked = r.bool()?;
        slot.handled = r.bool()?;
        slot.value = self.value(r)?;
        for _ in 0..r.count()? {
            let (on_f, on_r, result) = (self.value(r)?, self.value(r)?, self.value(r)?);
            let context = PackedValue::pack(self.value(r)?);
            slot.push_reaction(Reaction { on_f, on_r, result, context, kind: r.u8()?, idx: r.u32()? });
        }
        if r.bool()? {
            slot.comb = Some(Box::new(Combinator { values: self.values(r)?, remaining: r.usize()?, already: r.bool()? }));
        }
        if r.bool()? {
            self.coroutine(r, Holder::Promise(g.clone()))?;
        }
        Ok(slot)
    }

    fn entries(&mut self, r: &mut Reader<'_>) -> Result<CollectionData, String> {
        let mut entries = CollectionData::new(one(&COLLECTIONS, r.u8()?)?);
        for _ in 0..r.count()? {
            entries.skip_to(r.uv()?);
            let key = self.value(r)?;
            let value = if entries.has_values() { self.value(r)? } else { Value::Undefined };
            entries.insert(key, value);
        }
        entries.skip_to(r.uv()?);
        Ok(entries)
    }

    /// An object that a value has to be.
    fn needed(&mut self, r: &mut Reader<'_>) -> Result<Gc, String> {
        match self.value(r)? {
            Value::Obj(g) => Ok(g),
            _ => Err("a value that is no object".into()),
        }
    }

    fn more(&mut self, r: &mut Reader<'_>, g: &Gc, kind: u8) -> Result<(), String> {
        let (g, at) = (g.clone(), Gc::as_ptr(g) as usize);
        match kind {
            more::CLASS => {
                let mut fields = Vec::new();
                let n = r.count()?;
                if n > 0 {
                    let src = self.source(r)?;
                    let code = crate::snapshot::decode_function(r.bytes()?, src)?;
                    let code = code.fields.as_deref().filter(|fields| fields.len() == n).ok_or("a class with other fields")?;
                    for (_, init) in code {
                        fields.push(FieldInit { key: self.key(r)?.to_string(), init: init.clone(), transforms: self.values(r)? });
                    }
                }
                let field_env = self.env(r)?.ok_or("a class without a scope")?;
                let derived = r.bool()?;
                let instance_initializers = self.values(r)?;
                let private_members = (0..r.count()?).map(|_| Ok((r.str()?.to_owned(), self.property(r)?))).collect::<Result<_, String>>()?;
                let plan = if r.bool()? { PlanState::Off } else { PlanState::Cold };
                let class = ClassInfo { fields, field_env, derived, instance_initializers, private_members, plan };
                self.later.push(Box::new(move |i| {
                    i.gc_pin(&g);
                    i.class_info.insert(at, class);
                }));
            }
            more::ARGUMENTS => {
                let env = self.env(r)?.ok_or("arguments without a scope")?;
                let count = r.count()?;
                let name = |_| Ok(r.bool()?.then(|| r.str().map(str::to_owned)).transpose()?);
                let names = (0..count).map(name).collect::<Result<_, String>>()?;
                self.later.push(Box::new(move |i| {
                    i.gc_pin(&g);
                    i.mapped_arguments.insert(at, (env, names));
                }));
            }
            more::ARGUMENT_CELLS => {
                let cells = (0..r.count()?).map(|_| self.maybe(r)).collect::<Result<Vec<_>, _>>()?;
                self.later.push(Box::new(move |i| {
                    i.gc_pin(&g);
                    i.mapped_cells.insert(at, cells);
                }));
            }
            more::VIEW => {
                let buffer = self.needed(r)?;
                let (offset, len, kind, track) = (r.usize()?, r.usize()?, one(&VIEWS, r.u8()?)?, r.bool()?);
                let bytes = len.checked_mul(kind.elsize());
                if offset % kind.elsize() != 0 || bytes.and_then(|n| n.checked_add(offset)).is_none() {
                    return Err("a view that is out of bounds".into());
                }
                let info = TaInfo { buffer: Gc::as_ptr(&buffer) as usize, offset, len, kind, track };
                {
                    let object = g.borrow();
                    object.unplain();
                    object.props.mark_view();
                }
                self.later.push(Box::new(move |i| {
                    i.gc_track(&g);
                    i.typed_arrays.insert(at, info);
                    i.ta_buffer.insert(at, Value::Obj(buffer));
                }));
            }
            more::BUFFER => {
                let bytes = r.bytes()?.to_vec();
                let (resizable, most, readonly) = (r.bool()?, r.usize()?, r.bool()?);
                if resizable && most < bytes.len() {
                    return Err("a buffer that is too long".into());
                }
                let mut store = ByteStore::new(bytes);
                if resizable {
                    store = store.with_max_len(most);
                }
                if readonly {
                    store = store.readonly();
                }
                self.later.push(Box::new(move |i| {
                    i.gc_track(&g);
                    i.array_buffers.insert(at, store.into());
                }));
            }
            more::DATA_VIEW => {
                let buffer = self.needed(r)?;
                let view = (Gc::as_ptr(&buffer) as usize, r.usize()?, r.usize()?, r.bool()?);
                self.later.push(Box::new(move |i| {
                    i.gc_track(&g);
                    i.data_views.insert(at, view);
                }));
            }
            more::PROXY => {
                let parts = (self.value(r)?, self.value(r)?);
                self.later.push(Box::new(move |i| {
                    i.gc_pin(&g);
                    i.inline_ic_safe.set(false);
                    i.proxies.insert(at, parts);
                }));
            }
            more::TEMPORAL => {
                let temporal = self.temporal(r)?;
                let calendar = r.bool()?.then(|| r.str().map(Rc::from)).transpose()?;
                self.later.push(Box::new(move |i| {
                    i.gc_pin(&g);
                    i.temporal.insert(at, temporal);
                    if let Some(calendar) = calendar {
                        i.temporal_cal.insert(at, calendar);
                    }
                }));
            }
            more::WEAK_REF => {
                let parts = WeakParts::Ref(self.some_value(r)?);
                self.later.push(Box::new(move |i| i.give_weak_parts(&g, parts)));
            }
            more::REGISTRY => {
                let count = r.count()?;
                let cell = |_| Ok((self.value(r)?, self.value(r)?, self.some_value(r)?));
                let parts = WeakParts::Registry((0..count).map(cell).collect::<Result<_, String>>()?);
                self.later.push(Box::new(move |i| i.give_weak_parts(&g, parts)));
            }
            more::ASYNC_GENERATOR => {
                let busy = r.bool()?;
                let mut requests = std::collections::VecDeque::new();
                for _ in 0..r.count()? {
                    let promise = self.value(r)?;
                    let signal = one(&[Resume::Next as fn(Value) -> Resume, Resume::Return, Resume::Throw], r.u8()?)?;
                    requests.push_back((promise, signal(self.value(r)?)));
                }
                self.coroutine(r, Holder::AsyncGenerator(g.clone()))?;
                self.later.push(Box::new(move |i| {
                    i.gc_pin(&g);
                    i.async_gens.insert(at);
                    if busy {
                        i.async_gen_busy.insert(at);
                    }
                    if !requests.is_empty() {
                        i.async_gen_queue.insert(at, requests);
                    }
                }));
            }
            more::INSTANCE => {
                let (name, made) = lumen_bind::read_stored(r)?;
                let instance = crate::embed_convert::instance_with(self.i, made)
                    .ok_or_else(|| format!("the state has a {name}, whose class this engine does not have"))?;
                self.later.push(Box::new(move |i| instance.give(i, &g)));
            }
            more::NAMESPACE => {
                let mut exports = lumen_common::fasthash::FastMap::default();
                for _ in 0..r.count()? {
                    let name = r.str()?.to_owned();
                    let export = match self.env(r)? {
                        Some(env) => NsBinding::Live(env, r.str()?.to_owned()),
                        None => NsBinding::Static(self.value(r)?),
                    };
                    exports.insert(name, export);
                }
                self.later.push(Box::new(move |i| {
                    i.gc_pin(&g);
                    i.module_ns.insert(at, exports);
                }));
            }
            _ => return Err("an unknown part of an object".into()),
        }
        Ok(())
    }

    fn temporal(&mut self, r: &mut Reader<'_>) -> Result<Temporal, String> {
        let date = |r: &mut Reader<'_>| Ok::<_, String>(IsoDate { year: r.iv()?, month: r.u8()?, day: r.u8()? });
        let small = |r: &mut Reader<'_>| u16::try_from(r.uv()?).map_err(|_| "a number out of range".to_owned());
        let time = |r: &mut Reader<'_>| {
            Ok::<_, String>(IsoTime { hour: r.u8()?, minute: r.u8()?, second: r.u8()?, ms: small(r)?, us: small(r)?, ns: small(r)? })
        };
        let wide = |r: &mut Reader<'_>| Ok::<_, String>(i128::from(r.u64_le()?) | i128::from(r.u64_le()?) << 64);
        Ok(match r.u8()? {
            0 => Temporal::Date(date(r)?),
            1 => Temporal::Time(time(r)?),
            2 => Temporal::DateTime(date(r)?, time(r)?),
            3 => Temporal::YearMonth(date(r)?),
            4 => Temporal::MonthDay(date(r)?),
            5 => Temporal::Duration(IsoDuration {
                years: r.f64()?,
                months: r.f64()?,
                weeks: r.f64()?,
                days: r.f64()?,
                hours: r.f64()?,
                minutes: r.f64()?,
                seconds: r.f64()?,
                ms: r.f64()?,
                us: r.f64()?,
                ns: r.f64()?,
            }),
            6 => Temporal::Instant(wide(r)?),
            7 => Temporal::Zoned { epoch_ns: wide(r)?, offset_ns: r.iv()?, tz: r.str()?.into() },
            _ => return Err("an unknown kind of date".into()),
        })
    }

    pub(super) fn scope(&mut self, r: &mut Reader<'_>) -> Result<ScopeParts, String> {
        let parent = self.env(r)?;
        let flags = r.u8()?;
        let with_obj = self.some_value(r)?;
        let lexical_names = (0..r.count()?).map(|_| self.key(r)).collect::<Result<_, _>>()?;
        let mut imports = Vec::new();
        for _ in 0..r.count()? {
            let name = self.key(r)?;
            let from = self.env(r)?.ok_or("an import from nowhere")?;
            imports.push((name, (from, r.str()?.to_owned())));
        }
        let mut vars = Vec::new();
        for _ in 0..r.count()? {
            let name = self.key(r)?;
            let flags = r.u8()?;
            let [mutable, initialized, import, deletable, strict_immutable] = [0, 1, 2, 3, 4].map(|n| flags >> n & 1 != 0);
            if import && !imports.iter().any(|(imported, _)| *imported == name) {
                return Err("an import from nowhere".into());
            }
            vars.push((name, Binding { value: self.value(r)?, mutable, initialized, import, deletable, strict_immutable }));
        }
        Ok(ScopeParts { parent, flags, with_obj, lexical_names, imports, vars })
    }

    /// Give the suspended bodies to what they belong to, now that their functions are there.
    pub(super) fn wake(&mut self) -> Result<(), String> {
        for (holder, parked) in std::mem::take(&mut self.parked) {
            let body = match parked {
                Waiting::Body(parked) => Coroutine::Ir(Box::new(parked.coroutine()?)),
                Waiting::Steps(steps) => Coroutine::Steps(StepCoro::waiting(steps)),
            };
            match holder {
                Holder::Generator(g) => g.borrow_mut().call = Callable::Generator(Suspended::new(body)),
                Holder::Promise(g) => match &mut g.borrow_mut().call {
                    Callable::Promise(slot) => slot.coro = Some(Box::new(body)),
                    _ => return Err("an object of another kind".into()),
                },
                Holder::AsyncGenerator(g) => self.later.push(Box::new(move |i: &mut Interp| {
                    i.generators.insert(Gc::as_ptr(&g) as usize, body);
                })),
            }
        }
        Ok(())
    }
}

impl Contents {
    /// Fill the new object `g`.
    fn give(self, g: &Gc) -> Result<(), String> {
        let mut object = g.borrow_mut();
        let same = match (&object.proto.as_ref(), &self.proto) {
            (Some(a), Some(b)) => Gc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if !same {
            object.set_proto(self.proto);
        }
        let packed = self.elements.len();
        object.props.adopt_packed_elements(self.elements);
        // An element within the length of its array gets a place with holes before it, and the length can be large.
        let mut length = None;
        for (key, p) in self.props {
            if object.exotic == Exotic::Array && &*key == "length" {
                length = Some(p);
                continue;
            }
            let within = packed != 0 && crate::value::canonical_index(&key).is_some_and(|at| (at as usize) < packed);
            if within && object.props.contains(&key) {
                return Err("an element that is there twice".into());
            }
            object.props.insert(&*key, p);
        }
        length.into_iter().for_each(|p| object.props.insert("length", p));
        object.is_constructor = self.constructor;
        if !self.extensible {
            object.prevent_extensions();
        }
        Ok(())
    }

    /// Have `g`, which others know already, be like this.
    pub(super) fn replace(self, g: &Gc) {
        // What was there goes when nothing has the object any more.
        let old: Vec<_>;
        let old_proto;
        {
            let mut object = g.borrow_mut();
            old = object.props.iter().map(|(key, p)| (key, (*p).clone())).collect();
            let kept = old.iter().zip(&self.props).take_while(|(old, new)| old.0 == new.0).count();
            for (key, _) in &old[kept..] {
                object.props.remove(key);
            }
            for (key, p) in self.props {
                object.props.insert(&*key, p);
            }
            old_proto = object.proto.as_ref().cloned();
            object.set_proto(self.proto);
            if self.extensible {
                object.extensible = true;
            } else {
                object.prevent_extensions();
            }
            if !self.plain && object.ic_plain.get() {
                object.unplain();
            }
        }
        drop((old, old_proto));
    }
}

/// Where `to` is, which `from` refers to and is at `way`.
pub(super) fn step(i: &Interp, way: String, from: &Thing, to: &Thing) -> String {
    let (g, to_env) = match to {
        Thing::Object(g, _) => (Some(g), None),
        Thing::Scope(env) => (None, Some(env)),
    };
    let is = |v: &Value| matches!((v, g), (Value::Obj(v), Some(g)) if Gc::ptr_eq(v, g));
    let from = match from {
        Thing::Scope(env) => {
            let scope = env.borrow();
            let variable = scope.vars.iter().find(|(_, b)| is(&b.value));
            return variable.map_or(way.clone(), |(name, _)| format!("the variable '{name}' of {way}"));
        }
        Thing::Object(from, _) => from.borrow(),
    };
    for (key, p) in from.props.iter() {
        if p.accessor() {
            for (part, name) in [(p.getter(), "getter"), (p.setter(), "setter")] {
                if part.is_some_and(is) {
                    return format!("the {name} of {}", shown_key(i, &way, &key));
                }
            }
        } else if is(&p.value()) {
            return shown_key(i, &way, &key);
        }
    }
    if from.proto.as_ref().is_some_and(|proto| is(&Value::Obj(proto.clone()))) {
        return format!("the prototype of {way}");
    }
    match &from.call {
        // What a variable or a scope holds is told by the function.
        Callable::Cell(_) => way,
        Callable::User(_) if to_env.is_some() => way,
        Callable::User(user) => {
            let held = user.body.iter().find_map(|body| Some((body, body.upvals.iter().position(is)?)));
            // Only code for a debugger has the names.
            held.map_or_else(|| format!("{} in {way}", what(to)), |(body, at)| match body.proto.debug.upvals.get(at) {
                Some(variable) => format!("the variable '{}' of {way}", variable.name),
                None => format!("a variable of {way}"),
            })
        }
        _ => format!("{} in {way}", what(to)),
    }
}
