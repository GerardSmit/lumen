//! Native modules for compiled programs: what a `lumen_bind` `#[module]` declares, once for every
//! language. The embedder registers a module with [`register`] before programs run. A program asks
//! for it by name with [`Intrinsic::BoundModule`], naming the `lumen_bind` host whose names and
//! exposure lists it follows. Its functions are NATIVE words from [`abi::BOUND_NATIVE`] up, and
//! arguments and results convert by the rules of the operation that calls them.
//!
//! A `#[record]` of floating-point fields is read through a plan per shape and field list, kept in
//! a [`RecordCache`]: a table whose fields grew in the order of the last one read gives its slots
//! directly. A record result is born with the shape its names lead to, the one a literal of those
//! names makes, so the program's own field reads find it in place.
//!
//! A program whose records are tables of the value kind keeps their fields in declaration order,
//! as the elements of the table: records cross in that order, and a value without elements is read
//! by its field names.

use super::*;
use crate::table::RecordCache;
use alloc::{boxed::Box, format, rc::Rc, string::String, vec::Vec};
use core::any::Any;
use core::sync::atomic::{AtomicPtr, Ordering};
use lumen_bind::{
    BigInt, Class, ErrorKind, Field, FnDesc, FnItem, FromArg, Host, IntKind, IntoRet, Kind as Sort,
    Methods, Module, ModuleDesc, ModuleItems, Native, NativeError, NextRet, RecordDesc, RecordHost, Role, Slot,
};

/// The `lumen_bind` host of compiled programs.
pub struct Compiled;

struct Registered {
    desc: &'static ModuleDesc,
    items: fn(&mut ModuleItems<Compiled>),
    next: *mut Registered,
}

static MODULES: AtomicPtr<Registered> = AtomicPtr::new(core::ptr::null_mut());

/// Offer `M` to the programs that run after this. Register every module before the first program
/// runs, from one thread: targets without atomic exchange link the list with plain stores.
pub fn register<M: Module<Compiled>>() {
    let next = MODULES.load(Ordering::Acquire);
    let node = Box::into_raw(Box::new(Registered { desc: M::DESC, items: M::items, next }));
    MODULES.store(node, Ordering::Release);
}

fn registered(name: &[u8], host: &str) -> Option<&'static Registered> {
    let mut at = MODULES.load(Ordering::Acquire);
    // SAFETY: nodes are leaked when linked and never change after.
    while let Some(node) = unsafe { at.as_ref() } {
        if node.desc.name_for(host).as_bytes() == name { return Some(node); }
        at = node.next;
    }
    None
}

/// How the program that asked for a module names and builds what the module declares.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct View {
    host: [u8; 15],
    length: u8,
    /// The kind of the tables records come back as.
    records: u32,
    /// Members and record fields are spelled in camelCase.
    camel: bool,
    /// Integer results are doubles, and one that a double may not hold exactly is an error.
    exact_doubles: bool,
}

impl View {
    fn new(host: &[u8], records: u32, camel: bool, exact_doubles: bool) -> Option<Self> {
        let mut name = [0; 15];
        name.get_mut(..host.len())?.copy_from_slice(host);
        core::str::from_utf8(host).ok()?;
        Some(Self { host: name, length: host.len() as u8, records, camel, exact_doubles })
    }

    /// The `lumen_bind` host name whose `only`, `skip` and `rename` lists apply.
    pub fn host(&self) -> &str { core::str::from_utf8(&self.host[..usize::from(self.length)]).unwrap_or("") }

    fn spell(&self, f: Field) -> &'static str { if self.camel { f.camel } else { f.snake } }

    /// The name that the module has `f` under, if any.
    fn member(&self, f: &FnItem<Compiled>) -> Option<&'static str> {
        (f.desc.exposed_to(self.host()) && f.desc.role == Role::Function)
            .then(|| f.desc.fixed_name(self.host()).unwrap_or(f.desc.name))
    }

    /// Whether tables of `kind` are read as records: objects and values by their fields, and
    /// tables of the record kind by their names.
    fn reads(&self, kind: u32) -> bool { matches!(kind, abi::OBJECT | abi::VALUE) || kind == self.records }

    /// Whether records keep their fields as elements, in declaration order.
    fn positional(&self) -> bool { self.records == abi::VALUE }
}

/// Element `i` of a value-kind table that has elements.
fn element(v: &Value, i: usize) -> Option<Value> {
    v.read_table(|t| (t.kind == abi::VALUE).then(|| t.items.get(i).cloned()).flatten()).flatten()
}

/// What a context keeps of the native modules its program asked for.
#[derive(Default)]
pub struct Bound {
    /// The functions the program can call, by their NATIVE bits less [`abi::BOUND_NATIVE`].
    functions: RefCell<Vec<Option<(FnItem<Compiled>, View)>>>,
    /// The module objects made so far.
    modules: RefCell<Vec<(&'static Registered, View, Value)>>,
    /// Where records keep their fields, for each spelling of the field names.
    plans: [RecordCache; 2],
    /// Two static field lists can share a starting address but have different lengths.
    shapes: RefCell<Vec<(&'static [Field], View, Rc<table::Shape>)>>,
    /// Module constants never move to another index during a session.
    /// Keep a lookup result, including absence, but no owned record value.
    field_names: RefCell<Vec<(&'static str, Option<usize>)>>,
}

/// The most shapes of record results kept.
const SHAPES: usize = 16;
/// Bound the fallback cache even if many modules describe distinct records.
const FIELD_NAMES: usize = 32;

/// The engine context a native and its result conversions run with.
pub struct Session {
    context: *const Context,
    view: View,
}

impl Session {
    fn new(context: &Context, view: View) -> Self { Self { context, view } }

    /// The context of the running program.
    pub fn context(&self) -> &Context {
        // SAFETY: a session lives within a call on this context and only lends it shared.
        unsafe { &*self.context }
    }
}

/// The per-call context: the arguments, and what borrowed ones need to stay valid.
pub struct Cx<'s> {
    context: &'s Context,
    view: View,
    bits: u32,
    args: &'s [Value],
    this: &'s Value,
    named: &'s [(Value, Value)],
    desc: &'static FnDesc,
    /// The native can run the program, which can change the bytes of buffers.
    calls: bool,
    keep: RefCell<Vec<Box<dyn Any>>>,
    /// The address, length and writability of the buffer bytes lent to the native.
    #[cfg(feature = "aot-buffer")]
    lent: RefCell<Vec<(usize, usize, bool)>>,
}

static ABSENT: Value = Value::NIL;
static NOTHING: Value = Value::NIL;

impl Cx<'_> {
    fn keep<T: Any>(&self, value: T) -> &T {
        let b = Box::new(value);
        let p: *const T = &*b;
        self.keep.borrow_mut().push(b);
        // SAFETY: the box stays in `keep` until the context drops, after the call.
        unsafe { &*p }
    }

    /// Lend buffer bytes until the call returns: any number of readers, or one writer.
    #[cfg(feature = "aot-buffer")]
    fn lend(&self, (start, len): (*mut u8, usize), write: bool, at: Slot) -> Result<(*mut u8, usize), u32> {
        let mut lent = self.lent.borrow_mut();
        let from = start as usize;
        if lent.iter().any(|&(other, n, written)| (write || written) && from < other + n && other < from + len) {
            let why = "another argument of the call uses the same bytes";
            return status_of(self.context.argument_error::<()>(abi::DOMAIN, self.position(at), why));
        }
        lent.push((from, len, write));
        Ok((start, len))
    }

    fn callee(&self) -> Value { native_word(self.bits) }

    /// The one-based position of an argument in the call, counting a passed receiver.
    fn position(&self, at: Slot) -> usize {
        let receiver = usize::from(self.desc.role.has_receiver());
        at.index().map_or(1, |i| i as usize + 1 + receiver)
    }

    fn type_error(&self, v: &Value, at: Slot, expected: &str) -> u32 {
        let got = (!core::ptr::eq(v, &ABSENT)).then_some(v);
        status(self.context.bad_argument::<()>(self.position(at), expected, got))
    }

    fn arity(&self, bound: &[Option<&Value>]) -> Res<()> {
        let params = usize::from(self.desc.max_pos);
        if self.args.len() > params && !self.desc.has_varargs() {
            return self.context.too_many(&self.callee(), params, usize::from(self.desc.min_pos), self.args.len());
        }
        for by_name in [false, true] {
            let missing: Vec<&str> = self.desc.named().zip(bound).enumerate()
                .filter(|(i, (p, given))| given.is_none() && !p.optional() && (*i >= params) == by_name)
                .map(|(_, (p, _))| p.name)
                .collect();
            if !missing.is_empty() { return self.context.missing_named(&self.callee(), &missing, by_name); }
        }
        Ok(())
    }
}

fn status(r: Res<()>) -> u32 { r.err().unwrap_or(abi::TYPE) }

fn native_word(bits: u32) -> Value { Value::plain(Word { tag: abi::NATIVE, aux: 0, bits: u64::from(bits) }) }

fn same_text(ctx: &Context, v: &Value, s: &str) -> bool {
    // Field names often fit in the word. Compare their existing bytes
    // without first constructing a text buffer for the host lookup.
    if let Some(short) = Short::of(v.word()) { return short.bytes() == s.as_bytes(); }
    ctx.text_raw(v).is_some_and(|t| t.bytes() == s.as_bytes())
}

/// The module `name` as the host, record kind and spellings in `args` show it.
fn declared(ctx: &Context, name: &Value, args: &[Value]) -> Res<Option<(&'static Registered, View)>> {
    let (Some(name), Some(host)) = (ctx.text_of(name), ctx.text_of(&library::arg(args, 0))) else {
        return ctx.raise(abi::TYPE);
    };
    let records = match library::arg(args, 1).as_index() {
        Some(k) if [abi::MAP, abi::OBJECT, abi::VALUE].iter().any(|&kind| k == i64::from(kind)) => k as u32,
        _ => return ctx.raise(abi::TYPE),
    };
    let camel = library::arg(args, 2).as_bool() == Some(true);
    let exact_doubles = library::arg(args, 3).as_bool() == Some(true);
    let Some(view) = View::new(host.bytes(), records, camel, exact_doubles) else { return Ok(None) };
    Ok(registered(name.bytes(), view.host()).map(|module| (module, view)))
}

/// [`Intrinsic::BoundFunction`].
pub(super) fn function(ctx: &Context, args: &[Value]) -> Res<Value> {
    let text = |at| ctx.text_of(&library::arg(args, at));
    let (Some(index), Some(body), Some(member)) = (library::arg(args, 0).as_index(), text(1), text(3)) else { return ctx.raise(abi::TYPE) };
    let found = declared(ctx, &library::arg(args, 2), args.get(4..).unwrap_or(&[]))?.and_then(|(module, view)| {
        let mut items = ModuleItems::default();
        (module.items)(&mut items);
        // Signatures that another build of the module wrote can say something else.
        let same = |f: &FnItem<Compiled>| f.desc.body.is_some_and(|text| text.as_bytes() == body.bytes());
        let named = |f: &&FnItem<Compiled>| same(f) && view.member(f).is_some_and(|name| name.as_bytes() == member.bytes());
        items.functions.iter().find(named).map(|f| (*f, view))
    });
    let mut functions = ctx.state().bound.functions.borrow_mut();
    if functions.len() as i64 != index { return ctx.raise(abi::MALFORMED); }
    ctx.try_storage(|| functions.try_reserve(1).ok())?;
    functions.push(found);
    Ok(Value::NIL)
}

/// [`Intrinsic::BoundModule`].
pub(super) fn module(ctx: &Context, args: &[Value]) -> Res<Value> {
    let Some((module, view)) = declared(ctx, &library::arg(args, 0), args.get(1..).unwrap_or(&[]))? else { return Ok(Value::NIL) };
    let bound = &ctx.state().bound;
    let made = bound.modules.borrow().iter().find(|(m, v, _)| core::ptr::eq(*m, module) && *v == view).map(|(.., o)| o.clone());
    if let Some(object) = made { return Ok(object); }
    let mut items = ModuleItems::default();
    (module.items)(&mut items);
    let object = ctx.module_object(view, items)?;
    let mut modules = bound.modules.borrow_mut();
    ctx.try_storage(|| modules.try_reserve(1).ok())?;
    modules.push((module, view, object.clone()));
    Ok(object)
}

#[cfg(feature = "aot-buffer")]
impl Context {
    /// The class of byte arrays, in a program whose texts cannot hold any bytes.
    fn byte_class(&self) -> Option<Value> {
        if self.rules().units() != UTF16 { return None; }
        let name = self.new_text("Uint8Array").ok()?;
        self.raw_get(&self.state().globals, &name).ok()?
    }

    fn byte_array(&self, class: &Value, bytes: Vec<u8>) -> Res<Value> {
        let proto = self.field(class, &self.new_text("prototype")?)?;
        let len = bytes.len();
        self.typed_make(super::typed::Info {
            buffer: self.object(Object::Bytes(bytes.into()))?, offset: 0, len,
            kind: lumen_common::buffer::ElemKind::U8, flags: abi::TYPED_LENIENT, proto,
        })
    }
}

impl Context {
    /// An object holding the functions and constants of a module, named as `view` names them.
    fn module_object(&self, view: View, items: ModuleItems<Compiled>) -> Res<Value> {
        let object = self.new_table(Table::new(abi::OBJECT))?;
        for f in &items.functions {
            let Some(name) = view.member(f) else { continue };
            let word = self.bind_function(*f, view)?;
            self.raw_set(&object, self.new_text(name)?, word)?;
        }
        for k in &items.constants {
            let value = (k.value)(&mut Session::new(self, view))?;
            self.raw_set(&object, self.new_text(k.name)?, value)?;
        }
        if let Some(c) = items.classes.iter().find(|c| c.desc.exposed_to(view.host())) {
            return self.detail(abi::FAILED, &format!("class {} of a native module is not available to compiled programs", c.desc.name));
        }
        if let Some(init) = items.init { init(&mut Session::new(self, view), &object)?; }
        Ok(object)
    }

    /// The NATIVE word that calls `f`.
    fn bind_function(&self, f: FnItem<Compiled>, view: View) -> Res<Value> {
        let mut functions = self.state().bound.functions.borrow_mut();
        let index = match functions.iter().position(|held| held.is_some_and(|(g, v)| core::ptr::eq(g.desc, f.desc) && v == view)) {
            Some(i) => i,
            None => {
                if functions.len() >= (u32::MAX - abi::BOUND_NATIVE) as usize { return self.raise(abi::TYPE); }
                self.try_storage(|| functions.try_reserve(1).ok())?;
                functions.push(Some((f, view)));
                functions.len() - 1
            }
        };
        Ok(native_word(abi::BOUND_NATIVE + index as u32))
    }

    /// Run the native module function `bits` (see [`abi::BOUND_NATIVE`]) with these arguments,
    /// a receiver first for a method, and these named arguments.
    pub(super) fn call_bound(&self, bits: u32, args: &[Value], named: &[(Value, Value)]) -> Res<Value> {
        let index = bits.checked_sub(abi::BOUND_NATIVE).map_or(usize::MAX, |i| i as usize);
        let Some((item, view)) = self.state().bound.functions.borrow().get(index).copied().flatten() else {
            return self.raise(abi::NOT_CALLABLE);
        };
        self.state().native.set(bits);
        let (this, args) = match args.split_first() {
            Some((this, rest)) if item.desc.role.has_receiver() => (this, rest),
            _ if item.desc.role.has_receiver() => (&ABSENT, args),
            _ => (&NOTHING, args),
        };
        let cx = Cx { context: self, view, bits, args, this, named, desc: item.desc, calls: item.callbacks != 0, keep: RefCell::new(Vec::new()),
            #[cfg(feature = "aot-buffer")]
            lent: RefCell::new(Vec::new()),
        };
        (item.entry)(&cx)
    }

    /// The name of a native module function, when `bits` names one.
    pub(super) fn bound_name(&self, bits: u64) -> Option<&'static str> {
        let index = u32::try_from(bits).ok()?.checked_sub(abi::BOUND_NATIVE)? as usize;
        let (item, view) = (*self.state().bound.functions.borrow().get(index)?)?;
        Some(item.desc.fixed_name(view.host()).unwrap_or(item.desc.name))
    }

    /// A field name as a text: the program's own constant when it has one, so tables that get
    /// the field from the program and from a native share their shapes.
    /// Resolve against this module only. No guest allocation or property
    /// access is allowed while a record's storage is borrowed.
    fn field_index(&self, name: &'static str) -> Option<usize> {
        let state = self.state();
        let fields = &state.bound.field_names;
        // The entire spelled name identifies the lookup. A static prefix
        // can share the address of a longer field in another declaration.
        let cached = fields.borrow().iter()
            .find(|(prior, _)| core::ptr::eq(*prior, name)).map(|(_, index)| *index);
        cached.unwrap_or_else(|| {
            let at = state.module.constants.iter().position(|v|
                v.is_text() && !text::is_symbol(v) && same_text(self, v, name));
            let mut entries = fields.borrow_mut();
            if entries.len() == FIELD_NAMES { entries.remove(0); }
            if entries.try_reserve(1).is_ok() { entries.push((name, at)); }
            at
        })
    }

    fn field_name(&self, name: &'static str) -> Res<Value> {
        // No cache borrow survives a possible allocation or collection.
        match self.field_index(name) {
            Some(at) => Ok(self.state().module.constants[at].clone()),
            None => self.new_text(name),
        }
    }

    /// A dictionary has no reusable key-to-slot identity. Gather live
    /// positive own data properties while the same table stays borrowed.
    /// A miss, getter or conversion returns to the original binding in
    /// declaration order. Never guess a default for an inherited name.
    fn dictionary_floats<const N: usize>(
        &self, on: &Value, t: &Table, view: View, fields: &'static [Field], plans: &RecordCache,
    ) -> Option<[f64; N]> {
        if t.kind != abi::OBJECT || t.weak != 0 || !t.keys.is_nil() || t.flags & table::BOXED != 0
            || self.rules().has(Rules::FIELD_ROLES) || t.entries() < N { return None; }
        let me = on.handle()?;
        let source = crate::table::record::Source { shape: None, len: t.entries(), packed: false };
        plans.gather(source, fields, |field| {
            let at = self.field_index(view.spell(*field))?;
            let name = &self.state().module.constants[at];
            let (_, hint) = self.name_hint(name)?;
            let (_, slot) = self.t_hint_at(t, me, name, hint).ok()??;
            Some(slot)
        }, |at| t.plain_value(at, None)?.as_num(), |_| None).map(|r| r.values)
    }

    fn named_record(&self, kind: u32, fields: impl Iterator<Item = Res<(Value, Value)>>) -> Res<Value> {
        let record = self.new_table(Table::new(kind))?;
        for field in fields {
            let (key, value) = field?;
            self.raw_set(&record, key, value)?;
        }
        Ok(record)
    }

    fn named_floats(&self, names: &'static [Field], view: View, values: &[f64]) -> Res<Option<Value>> {
        let bound = &self.state().bound;
        let known = bound.shapes.borrow().iter().find(|(k, v, _)| core::ptr::eq(*k, names) && *v == view)
            .map(|(_, _, shape)| shape.clone());
        let shape = if let Some(shape) = known { shape } else {
            if self.t_root(view.records).is_none() || !Field::distinct_names(names, |f| view.spell(f)) {
                return Ok(None);
            }
            let mut spelled = Vec::new();
            if spelled.try_reserve_exact(names.len()).is_err() { return Ok(None); }
            // Preparing a key can allocate or collect. From here on, finish
            // this result exactly once, even if the shape tree is full.
            for f in names { spelled.push(self.field_name(view.spell(*f))?); }
            let Some(shape) = self.t_shape_of(view.records, &spelled) else {
                let fields = spelled.into_iter().zip(values).map(|(key, &x)| Ok((key, Value::num(x))));
                return self.named_record(view.records, fields).map(Some);
            };
            let mut shapes = bound.shapes.borrow_mut();
            if shapes.len() >= SHAPES { shapes.remove(0); }
            if shapes.try_reserve(1).is_ok() { shapes.push((names, view, shape.clone())); }
            shape
        };
        if values.len() != shape.names.len() { return self.exhausted(); }
        let mut table = self.fielded_table(view.records, &shape, values.len())?;
        table.fill(values.iter().map(|&x| Value::num(x)));
        Ok(Some(self.new_fielded(table)))
    }
}

impl lumen_bind::CallHost for Compiled {
    fn check_callable(cx: &Cx<'_>, v: &Value, at: Slot) -> Result<(), u32> {
        if cx.context.is_callable(v) { Ok(()) } else { Err(cx.type_error(v, at, "function")) }
    }
    fn call_value(s: &mut Session, f: &Value, args: Vec<Value>) -> Result<Value, u32> { s.context().call_free(f, args) }
    fn to_data(s: &mut Session, v: &Value) -> Result<lumen_bind::Data, u32> {
        use lumen_bind::Data;
        let ctx = s.context();
        Ok(match v.tag() {
            abi::NIL | abi::NULL | abi::HOLE => Data::None,
            abi::BOOL => Data::Bool(ctx.truthy(v)?),
            abi::INT => Data::Int(v.word().bits as i64),
            abi::NUM | abi::INT32 | abi::FLOAT32 => Data::Float(ctx.to_num(v)?),
            _ => match ctx.text_of(v) {
                Some(text) => match core::str::from_utf8(text.bytes()) {
                    Ok(s) => Data::Str(s.into()),
                    Err(_) => Data::Bytes(text.bytes().to_vec()),
                },
                None => return ctx.raise(abi::TYPE),
            },
        })
    }
    fn number(s: &mut Session, v: &Value) -> Result<f64, u32> { s.context().to_num(v) }
    fn truth(s: &mut Session, v: &Value) -> Result<bool, u32> { s.context().truthy(v) }
}

impl Host for Compiled {
    const NAME: &'static str = "compiled";
    type Tag = lumen_bind::hosts::Other;
    type Value = Value;
    type Error = u32;
    type Ctx = Session;
    type Cx<'s> = Cx<'s>;
    type Entry = fn(&Cx<'_>) -> Result<Value, u32>;

    fn entry<N: Native<Self>>() -> Self::Entry { N::call }

    /// A compiled program is the process: what it may do is up to whoever starts it.
    fn granted(_: &mut Session) -> lumen_bind::Caps { lumen_bind::Caps::ALL }

    fn bind<'c, const N: usize>(cx: &'c Cx<'_>) -> Result<[Option<&'c Value>; N], u32> {
        let positional = usize::from(cx.desc.max_pos);
        // The registered descriptor certifies a required positional prefix.
        // This only selects argument slots. Each generated conversion still
        // checks its input, including a record's current fields and layout.
        if cx.named.is_empty() && cx.args.len() == N && positional == N
            && usize::from(cx.desc.min_pos) == N && cx.desc.params.len() == N
        {
            return Ok(core::array::from_fn(|i| Some(&cx.args[i])));
        }
        let mut out = [None; N];
        let checked = cx.context.rules().has(Rules::CHECKED_ARITY);
        for (i, p) in cx.desc.named().enumerate().take(N) {
            out[i] = match cx.args.get(i).filter(|_| i < positional) {
                // Where an absent parameter is NIL, a NIL argument is absent too.
                Some(v) if !checked && v.is_nil() && p.optional() => None,
                given => given,
            };
        }
        for (key, value) in cx.named {
            match cx.desc.named().position(|p| same_text(cx.context, key, p.name)) {
                Some(i) if i >= N => {}
                Some(i) if out[i].is_some() => return cx.context.name_failure(abi::ARITY, abi::MSG_NAME_REPEATED, &cx.callee(), key),
                Some(i) => out[i] = Some(value),
                None if cx.desc.has_varkw() => {}
                None => return cx.context.name_failure(abi::TYPE, abi::MSG_NAME_UNKNOWN, &cx.callee(), key),
            }
        }
        if checked { cx.arity(&out)?; }
        Ok(out)
    }
    fn rest<'c>(cx: &'c Cx<'_>) -> &'c [Value] {
        cx.args.get(usize::from(cx.desc.max_pos)..).unwrap_or(&[])
    }
    fn varkw<'c>(cx: &'c Cx<'_>) -> Vec<(&'c str, &'c Value)> {
        let mut out = Vec::new();
        for (key, value) in cx.named {
            if cx.desc.named().any(|p| same_text(cx.context, key, p.name)) { continue; }
            let Some(text) = cx.context.text_of(key) else { continue };
            if let Some(name) = cx.keep(text).str() { out.push((name, value)); }
        }
        out
    }
    fn this<'c>(cx: &'c Cx<'_>) -> &'c Value { cx.this }
    fn absent() -> &'static Value { &ABSENT }
    fn with_ctx<R>(cx: &Cx<'_>, f: impl FnOnce(&mut Session) -> R) -> R {
        f(&mut Session::new(cx.context, cx.view))
    }
    fn ret<R: IntoRet<Self>>(cx: &Cx<'_>, r: R) -> Result<Value, u32> {
        Self::with_ctx(cx, |s| r.into_ret(s))
    }
    fn ret_next<R: NextRet<Self>>(cx: &Cx<'_>, r: R) -> Result<Value, u32> {
        Self::with_ctx(cx, |s| r.into_next(s))
    }
    fn construct<T: Class>(cx: &Cx<'_>, value: T) -> Result<Value, u32> {
        Self::with_ctx(cx, |s| Self::new_instance(s, value))
    }

    fn is_none(v: &Value) -> bool { matches!(v.tag(), abi::NIL | abi::NULL | abi::HOLE) }
    fn to_f64(cx: &Cx<'_>, v: &Value, _: Slot) -> Result<f64, u32> {
        if let Some(n) = v.as_num() { return Ok(n); }
        cx.context.to_num(v)
    }
    fn to_int(cx: &Cx<'_>, v: &Value, at: Slot, kind: IntKind) -> Result<i128, u32> {
        let n = match v.tag() {
            abi::INT | abi::INT32 => v.word().bits as i64,
            _ => cx.context.to_int(v)?,
        };
        let n = i128::from(n);
        if n < kind.min() || n > kind.max() {
            return status_of(cx.context.argument_error::<()>(abi::OVERFLOW, cx.position(at), "integer out of range"));
        }
        Ok(n)
    }
    fn to_bigint(cx: &Cx<'_>, v: &Value, _: Slot) -> Result<BigInt, u32> {
        #[cfg(feature = "aot-bigint")]
        if let Some(big) = cx.context.big_value(v) { return Ok(big); }
        cx.context.to_int(v).map(|n| BigInt::from_i128(i128::from(n)))
    }
    fn to_bool(cx: &Cx<'_>, v: &Value, _: Slot) -> Result<bool, u32> {
        match v.as_bool() {
            Some(b) => Ok(b),
            None => cx.context.truthy(v),
        }
    }
    fn is_true(v: &Value) -> bool { v.as_bool() == Some(true) }
    fn to_str<'c>(cx: &'c Cx<'_>, v: &'c Value, at: Slot) -> Result<&'c str, u32> {
        let Some(text) = cx.context.text_of(v) else { return Err(cx.type_error(v, at, "text")) };
        let text = cx.keep(text);
        match text.str() {
            Some(s) => Ok(s),
            None => core::str::from_utf8(text.bytes())
                .map_err(|_| status(cx.context.argument_error::<()>(abi::DOMAIN, cx.position(at), "text is not valid UTF-8"))),
        }
    }
    fn to_bytes<'c>(cx: &'c Cx<'_>, v: &'c Value, at: Slot) -> Result<&'c [u8], u32> {
        #[cfg(feature = "aot-buffer")]
        if let Some(window) = cx.context.byte_window(v) {
            let (start, len) = cx.lend(window, false, at)?;
            if cx.calls {
                let mut own = Vec::new();
                cx.context.try_storage(|| own.try_reserve_exact(len).ok())?;
                // SAFETY: the window lies in live bytes, and nothing runs while they are copied.
                own.extend_from_slice(unsafe { core::slice::from_raw_parts(start, len) });
                return Ok(&cx.keep(own)[..]);
            }
            // SAFETY: the window lies in the live bytes of a buffer the argument keeps alive. Nothing
            // resizes or writes it before the call returns: the conversions that can run the program
            // come before those of buffers, this native cannot call the program, and `lend` refuses
            // another argument that may write these bytes.
            return Ok(unsafe { core::slice::from_raw_parts(start, len) });
        }
        let Some(text) = cx.context.text_of(v) else { return Err(cx.type_error(v, at, "bytes")) };
        Ok(cx.keep(text).bytes())
    }
    fn to_bytes_mut<'c>(cx: &'c Cx<'_>, v: &'c Value, at: Slot) -> Result<&'c mut [u8], u32> {
        #[cfg(feature = "aot-buffer")]
        if let Some(window) = cx.context.byte_window(v).filter(|_| !cx.calls) {
            let (start, len) = cx.lend(window, true, at)?;
            // SAFETY: as in `to_bytes`, and `lend` refuses any other argument over these bytes.
            return Ok(unsafe { core::slice::from_raw_parts_mut(start, len) });
        }
        Err(cx.type_error(v, at, "a writable buffer"))
    }
    fn to_byte_vec(cx: &Cx<'_>, v: &Value, at: Slot) -> Result<Vec<u8>, u32> {
        let bytes = Self::to_bytes(cx, v, at)?;
        let mut out = Vec::new();
        cx.context.try_storage(|| out.try_reserve_exact(bytes.len()).ok())?;
        out.extend_from_slice(bytes);
        Ok(out)
    }
    fn to_seq<'c>(cx: &'c Cx<'_>, v: &'c Value, at: Slot) -> Result<&'c [Value], u32> {
        let items = v.read_table(|t| matches!(t.kind, abi::LIST | abi::TUPLE).then(|| library::cloned(cx.context, &t.items)));
        match items.flatten() {
            Some(items) => Ok(&cx.keep(items?)[..]),
            None => Err(cx.type_error(v, at, "list")),
        }
    }
    fn class_ref<'c, T: Class>(cx: &'c Cx<'_>, v: &'c Value, at: Slot) -> Result<&'c T, u32> {
        Err(cx.type_error(v, at, T::DESC.name))
    }
    fn class_mut<'c, T: Class>(cx: &'c Cx<'_>, v: &'c Value, at: Slot) -> Result<&'c mut T, u32> {
        Err(cx.type_error(v, at, T::DESC.name))
    }

    fn unit(_: &mut Session) -> Value { Value::NIL }
    fn none(_: &mut Session) -> Value { Value::NIL }
    fn from_bool(_: &mut Session, b: bool) -> Value { Value::bool(b) }
    fn from_f64(_: &mut Session, x: f64) -> Value { Value::num(x) }
    fn from_int(s: &mut Session, n: i128) -> Result<Value, u32> {
        if s.view.exact_doubles {
            return match lumen_bind::exact_double(n) {
                Some(x) => Ok(Value::num(x)),
                None => s.context().raise_with(abi::DOMAIN, abi::MSG_INEXACT_INTEGER, alloc::vec![alloc::format!("{n}")]),
            };
        }
        match i64::try_from(n) {
            Ok(n) => Ok(library::int_out(s.context(), n)),
            Err(_) => Self::from_bigint(s, BigInt::from_i128(n)),
        }
    }
    fn from_bigint(s: &mut Session, n: BigInt) -> Result<Value, u32> {
        // Even a small explicit BigInt must retain its distinct type.
        if s.context().rules().has(Rules::DISTINCT_BIGINTS) {
            #[cfg(feature = "aot-bigint")]
            return s.context().integer_value(n);
            #[cfg(not(feature = "aot-bigint"))]
            return s.context().detail(abi::DOMAIN, "BigInt results require aot-bigint");
        }
        if let Some(k) = n.to_i64() { return Ok(library::int_out(s.context(), k)); }
        #[cfg(feature = "aot-bigint")]
        if !s.context().rules().has(Rules::DOUBLE_NUMBERS) { return s.context().integer_value(n); }
        s.context().detail(abi::OVERFLOW, "integer result out of range")
    }
    fn from_str(s: &mut Session, text: &str) -> Value {
        s.context().new_text(text).unwrap_or(Value::NIL)
    }
    fn from_string(s: &mut Session, text: String) -> Value { Self::from_str(s, &text) }
    fn from_bytes(s: &mut Session, b: Vec<u8>) -> Value {
        let ctx = s.context();
        #[cfg(feature = "aot-buffer")]
        if let Some(class) = ctx.byte_class() { return ctx.byte_array(&class, b).unwrap_or(Value::NIL); }
        ctx.new_bytes(&b).unwrap_or(Value::NIL)
    }
    fn from_list(s: &mut Session, items: Vec<Value>) -> Value {
        s.context().new_list(abi::LIST, items).unwrap_or(Value::NIL)
    }
    fn from_tuple(s: &mut Session, items: Vec<Value>) -> Value {
        s.context().new_list(abi::TUPLE, items).unwrap_or(Value::NIL)
    }
    fn new_instance<T: Class>(s: &mut Session, _: T) -> Result<Value, u32> {
        s.context().detail(abi::FAILED, &format!("class {} of a native module is not available to compiled programs", T::DESC.name))
    }
    fn iter_step(_: &mut Session, item: Option<Value>) -> Result<Value, u32> { Ok(item.unwrap_or(Value::NIL)) }
    fn error(s: &mut Session, e: NativeError) -> u32 {
        let kind = match e.kind {
            ErrorKind::Type | ErrorKind::Buffer => abi::TYPE,
            ErrorKind::Value => abi::DOMAIN,
            ErrorKind::Overflow => abi::OVERFLOW,
            ErrorKind::Index => crate::aot_abi::BOUNDS,
            ErrorKind::Key => abi::MISSING_KEY,
            ErrorKind::ZeroDivision => abi::ZERO_DIVISION,
            ErrorKind::Memory => return status(s.context().exhausted()),
            ErrorKind::Runtime | ErrorKind::Os(_) | ErrorKind::NotImplemented | ErrorKind::Named(_) => abi::FAILED,
        };
        status(s.context().detail(kind, &e.message))
    }

    fn class_object<T: Methods<Self>>(s: &mut Session) -> Result<Value, u32> {
        s.context().detail(abi::FAILED, &format!("class {} of a native module is not available to compiled programs", T::DESC.name))
    }
    fn module_object<M: Module<Self>>(s: &mut Session) -> Result<Value, u32> {
        s.context().module_object(s.view, ModuleItems::of::<M>())
    }
}

fn status_of<T>(r: Res<()>) -> Result<T, u32> { Err(status(r)) }

impl RecordHost for Compiled {
    fn kind(cx: &Cx<'_>, v: &Value) -> Sort {
        match v.tag() {
            abi::NIL | abi::NULL | abi::HOLE => Sort::None,
            abi::BOOL => Sort::Bool,
            abi::NUM | abi::INT | abi::INT32 | abi::FLOAT32 => Sort::Number,
            _ if v.is_text() => Sort::Str,
            _ => match v.table_kind() {
                Some(abi::LIST | abi::TUPLE) => Sort::List,
                Some(kind) if cx.view.reads(kind) => Sort::Record,
                #[cfg(feature = "aot-bigint")]
                _ if cx.context.is_big(v) => Sort::BigInt,
                #[cfg(feature = "aot-buffer")]
                _ if cx.context.byte_window(v).is_some() => Sort::Bytes,
                _ => Sort::Other,
            },
        }
    }

    fn field(cx: &Cx<'_>, v: &Value, name: Field, _: Slot) -> Result<Option<Value>, u32> {
        let Some(kind) = v.table_kind().filter(|&k| cx.view.reads(k)) else { return Ok(None) };
        let key = cx.context.field_name(cx.view.spell(name))?;
        if kind == abi::MAP {
            return Ok(cx.context.raw_get(v, &key)?.filter(|v| v.tag() != abi::HOLE));
        }
        cx.context.t_field_opt(v, &key)
    }

    fn field_at(cx: &Cx<'_>, v: &Value, desc: &'static RecordDesc, i: usize, at: Slot) -> Result<Option<Value>, u32> {
        if cx.view.positional() {
            if let Some(item) = element(v, i) { return Ok(Some(item)); }
        }
        Self::field(cx, v, desc.fields[i].name, at)
    }

    fn record(s: &mut Session, names: &[Field], values: &[Value]) -> Result<Value, u32> {
        let ctx = s.context();
        if s.view.positional() { return ctx.new_list(abi::VALUE, library::cloned(ctx, values)?); }
        let fields = names.iter().zip(values).map(|(f, v)| Ok((ctx.field_name(s.view.spell(*f))?, v.clone())));
        ctx.named_record(s.view.records, fields)
    }

    #[inline]
    fn try_read_floats<const N: usize>(cx: &Cx<'_>, v: &Value, names: &'static [Field], _: Option<[f64; N]>) -> Option<[f64; N]> {
        if cx.view.positional() {
            let floats = v.read_table(|t| {
                if t.kind != abi::VALUE || t.items.len() != N || names.len() != N { return None; }
                let mut out = [0.0; N];
                for (slot, item) in out.iter_mut().zip(t.items.iter()) { *slot = item.as_num()?; }
                Some(out)
            })?;
            if floats.is_some() { return floats; }
        }
        // Role guards may refresh a prototype. Finish them before
        // borrowing storage. Otherwise one borrow covers both the
        // receiver kind and the live fields of the exact same object.
        let roles = cx.context.rules().has(Rules::FIELD_ROLES);
        if roles {
            let kind = v.table_kind().filter(|&k| cx.view.reads(k))?;
            if !cx.context.t_slots_answer(v, kind) { return None; }
        }
        let plans = &cx.context.state().bound.plans[usize::from(cx.view.camel)];
        v.read_table(|t| {
            if !cx.view.reads(t.kind) || (!roles && !cx.context.t_slots_answer(v, t.kind)) { return None; }
            let Some((shape, keys, slots)) = t.fixed_fields() else {
                return cx.context.dictionary_floats(v, t, cx.view, names, plans);
            };
            plans.read(
                shape,
                names,
                |f| keys.iter().position(|k| same_text(cx.context, k, cx.view.spell(*f))),
                |slot| slots.get(slot)?.as_num(),
                // An absent field may be inherited: only the field-by-field read can tell.
                |_| None,
            )
        })?
    }

    #[inline]
    fn try_write_floats_checked<const N: usize>(s: &mut Session, names: &'static [Field], values: [f64; N]) -> Res<Option<Value>> {
        let ctx = s.context();
        if names.len() != N { return Ok(None); }
        if s.view.positional() {
            let mut items = Vec::new();
            ctx.try_storage(|| items.try_reserve_exact(N).ok())?;
            items.extend(values.iter().map(|&x| Value::num(x)));
            return ctx.new_list(abi::VALUE, items).map(Some);
        }
        ctx.named_floats(names, s.view, &values)
    }
}

impl<'a> FromArg<'a, Compiled> for &'a Value {
    #[inline]
    fn from_arg(_: &'a Cx<'_>, v: &'a Value, _: Slot) -> Result<Self, u32> { Ok(v) }
}

impl<'a> FromArg<'a, Compiled> for Value {
    #[inline]
    fn from_arg(_: &'a Cx<'_>, v: &'a Value, _: Slot) -> Result<Self, u32> { Ok(v.clone()) }
}

impl IntoRet<Compiled> for Value {
    const MAY_RUN: bool = false;
    fn into_ret(self, _: &mut Session) -> Result<Value, u32> { Ok(self) }
}

impl lumen_bind::Elem for Value {}

#[cfg(test)]
mod tests {
    use super::*;

    use image::tests::{with_module, with_names};

    #[test]
    fn integer_results_are_exact_doubles_or_errors() {
        let rules = Rules::DOUBLE_NUMBERS.with(Rules::DISTINCT_BIGINTS);
        let view = View::new(b"some", abi::OBJECT, true, true).unwrap();
        let limit = (1i128 << 53) - 1;
        with_names(rules, &[], |ctx| {
            let mut session = Session::new(ctx, view);
            for n in [-limit, 0, limit] {
                let v = Compiled::from_int(&mut session, n).unwrap();
                assert_eq!(v.tag(), abi::NUM);
                assert_eq!(v.as_num(), Some(n as f64));
            }
        });
        for n in [-limit - 1, limit + 1, i128::MIN, i128::MAX] {
            with_names(rules, &[], |ctx| {
                let mut session = Session::new(ctx, view);
                assert!(Compiled::from_int(&mut session, n).is_err());
                assert_eq!(ctx.pending.get(), abi::DOMAIN);
            });
        }
    }

    #[lumen_bind::module(name = "numbered")]
    mod numbered {
        #[op(inline)]
        pub fn one() -> f64 { 1.0 }
        #[op(inline)]
        pub fn two() -> f64 { 2.0 }
    }

    #[test]
    fn functions_have_the_numbers_that_the_compiler_gave_them() {
        register::<numbered::Module>();
        with_names(Rules::DOUBLE_NUMBERS, &[], |ctx| {
            let text = |s: &str| ctx.new_text(s).unwrap();
            let view = || [text("some"), Value::int(i64::from(abi::OBJECT)), Value::bool(true), Value::bool(true)];
            let number = |index: i64, module: &str, member: &str| {
                // `three` stands for a `two` that did something else when its signature was written.
                let (member, body) = if member == "three" { ("two", "; f64 0 3.0; return 0") } else { (member, if member == "one" { "; f64 0 1.0; return 0" } else { "; f64 0 2.0; return 0" }) };
                let args: Vec<Value> = [Value::int(index), text(body), text(module), text(member)].into_iter().chain(view()).collect();
                function(ctx, &args).map(drop)
            };
            for (at, (module, member)) in [("numbered", "two"), ("numbered", "three"), ("missing", "one"), ("numbered", "one")].into_iter().enumerate() {
                number(at as i64, module, member).unwrap();
            }
            assert!(number(9, "numbered", "one").is_err());
            ctx.pending.set(0);
            // The module object then has these very functions, and a number without one calls nothing.
            let object = module(ctx, &[text("numbered")].into_iter().chain(view()).collect::<Vec<_>>()).unwrap();
            for (name, bits, gives) in [("two", 0, 2.0), ("one", 3, 1.0)] {
                let f = ctx.raw_get(&object, &text(name)).unwrap().unwrap();
                assert_eq!((f.tag(), f.word().bits), (abi::NATIVE, u64::from(abi::BOUND_NATIVE) + bits));
                assert_eq!(ctx.call_bound(abi::BOUND_NATIVE + bits as u32, &[], &[]).unwrap().as_num(), Some(gives));
            }
            assert_eq!(ctx.state().bound.functions.borrow().len(), 4);
            for none in [1, 2, 4] {
                assert!(ctx.call_bound(abi::BOUND_NATIVE + none, &[], &[]).is_err());
                assert_eq!(ctx.bound_name(u64::from(abi::BOUND_NATIVE + none)), None);
            }
        });
    }

    #[test]
    fn explicit_bigint_results_keep_their_type_or_fail_when_unavailable() {
        let rules = Rules::DOUBLE_NUMBERS.with(Rules::DISTINCT_BIGINTS);
        with_names(rules, &[], |ctx| {
            let mut session = Session::new(ctx, View::new(b"some", abi::OBJECT, true, true).unwrap());
            #[cfg(feature = "aot-bigint")]
            for n in [0, 7, -7, 1i128 << 53, i128::MIN, i128::MAX] {
                let value = Compiled::from_bigint(&mut session, BigInt::from_i128(n)).unwrap();
                assert_eq!(ctx.big_value(&value).and_then(|b| b.to_i128()), Some(n));
            }
            #[cfg(not(feature = "aot-bigint"))]
            assert!(Compiled::from_bigint(&mut session, BigInt::from_i128(7)).is_err());
        });
    }

    #[cfg(feature = "aot-buffer")]
    #[test]
    fn typed_views_lend_their_live_bytes_to_one_writer_or_many_readers() {
        use lumen_common::buffer::ElemKind;
        static DESC: FnDesc = FnDesc {
            name: "fill", explicit: None, renames: &[], only: &[], skip: &[], hints: &[], owner: lumen_bind::Owner::None,
            role: Role::Function, doc: None, params: &[], max_pos: 0, min_pos: 0,
            flags: 0, needs: lumen_bind::Caps::NONE, rust_signature: "", scalar: None, raw: None, ret: || lumen_bind::Ty::Any, body: None,
        };
        with_names(Rules(0), &[], |ctx| {
            let call = || Cx {
                context: ctx, view: View::new(b"some", abi::OBJECT, true, true).unwrap(), bits: abi::BOUND_NATIVE,
                args: &[], this: &NOTHING, named: &[], desc: &DESC, calls: false, keep: RefCell::new(Vec::new()), lent: RefCell::new(Vec::new()),
            };
            let buffer = ctx.object(Object::Bytes((0..12).collect::<Vec<u8>>().into())).unwrap();
            let view = |offset, len| ctx.typed_make(super::super::typed::Info {
                buffer: buffer.clone(), offset, len, kind: ElemKind::U16, flags: 0, proto: Value::NIL,
            }).unwrap();
            let (middle, end, all) = (view(4, 2), view(8, 2), view(0, 6));
            let at = Slot::arg(0);

            let cx = call();
            assert_eq!(Compiled::to_bytes(&cx, &middle, at).unwrap(), [4, 5, 6, 7]);
            assert_eq!(Compiled::to_bytes(&cx, &buffer, at).unwrap().len(), 12);
            assert!(Compiled::kind(&cx, &middle) == Sort::Bytes && Compiled::kind(&cx, &buffer) == Sort::Bytes);
            assert!(Compiled::to_bytes_mut(&cx, &end, at).is_err(), "readers hold these bytes");

            let cx = call();
            Compiled::to_bytes_mut(&cx, &middle, at).unwrap().fill(9);
            assert_eq!(Compiled::to_bytes(&cx, &end, at).unwrap(), [8, 9, 10, 11]);
            assert!(Compiled::to_bytes(&cx, &all, at).is_err(), "a writer holds some of these bytes");

            let cx = call();
            assert_eq!(Compiled::to_bytes(&cx, &all, at).unwrap()[3..9], [3, 9, 9, 9, 9, 8]);
            assert!(Compiled::to_bytes(&cx, &view(12, 1), at).is_err() || Compiled::to_bytes(&cx, &view(12, 1), at).unwrap().is_empty());
        });
    }

    #[cfg(feature = "aot-buffer")]
    #[test]
    fn byte_results_are_views_where_the_program_has_byte_arrays() {
        let font = [0u8, 1, 0, 0xff, 0xfe];
        with_names(Rules(u128::from(UTF16) << 4), &[], |ctx| {
            let mut session = Session::new(ctx, View::new(b"it", abi::OBJECT, true, true).unwrap());
            Compiled::from_bytes(&mut session, font.to_vec());
            assert_eq!(ctx.pending.replace(0), crate::aot_abi::ENCODING, "a program without the class gets text");
            let (class, proto) = (ctx.new_table(Table::new(abi::OBJECT)).unwrap(), ctx.new_table(Table::new(abi::OBJECT)).unwrap());
            ctx.raw_set(&class, ctx.new_text("prototype").unwrap(), proto.clone()).unwrap();
            ctx.raw_set(&ctx.state().globals, ctx.new_text("Uint8Array").unwrap(), class).unwrap();
            let bytes = Compiled::from_bytes(&mut session, font.to_vec());
            let info = ctx.typed_info(&bytes).unwrap();
            assert_eq!((info.offset, info.len, info.kind.size(), info.flags), (0, 5, 1, abi::TYPED_LENIENT));
            assert!(info.proto.word() == proto.word());
            assert_eq!(ctx.buffer_size(&info.buffer), Some((5, None)));
        });
    }

    #[test]
    fn record_results_binding_preserves_required_nil_defaulted_and_named_arguments() {
        use lumen_bind::{Mode, Owner, Param, ParamKind, Ty};
        const X: Param = Param {
            name: "x", kind: ParamKind::PosOrKw, default: None, pass_undefined: false,
            mode: Mode::Value, ty: || Ty::Any,
        };
        const Y: Param = Param { name: "y", ..X };
        const REQUIRED: FnDesc = FnDesc {
            name: "pair", explicit: None, renames: &[], only: &[], skip: &[], hints: &[], owner: Owner::None,
            role: Role::Function, doc: None, params: &[X, Y], max_pos: 2, min_pos: 2,
            flags: 0, needs: lumen_bind::Caps::NONE, rust_signature: "", scalar: None, raw: None, ret: || Ty::Any, body: None,
        };
        static OPTIONAL: FnDesc = FnDesc { min_pos: 1, params: &[X, Param { default: Some("0"), ..Y }], ..REQUIRED };
        with_names(Rules(0), &["y"], |ctx| {
            let args = [Value::int(9), Value::NIL];
            let mut cx = Cx {
                context: ctx, view: View::new(b"some", abi::OBJECT, true, true).unwrap(), bits: abi::BOUND_NATIVE,
                args: &args, this: &NOTHING, named: &[], desc: &REQUIRED, calls: false, keep: RefCell::new(Vec::new()),
                #[cfg(feature = "aot-buffer")]
                lent: RefCell::new(Vec::new()),
            };
            let full = Compiled::bind::<2>(&cx).unwrap();
            assert!(core::ptr::eq(full[0].unwrap(), &args[0]) && core::ptr::eq(full[1].unwrap(), &args[1]));
            cx.desc = &OPTIONAL;
            assert!(Compiled::bind::<2>(&cx).unwrap()[1].is_none());
            cx.desc = &REQUIRED;
            cx.args = &args[..1];
            assert!(Compiled::bind::<2>(&cx).unwrap()[1].is_none());
            let named = [(ctx.constant(0).clone(), Value::int(7))];
            cx.named = &named;
            let fields = Compiled::bind::<2>(&cx).unwrap();
            assert_eq!(fields[1].unwrap().as_index(), Some(7));
        });
    }

    #[test]
    fn record_results_finish_prepared_fields_when_a_shape_cannot_grow() {
        static FIELDS: [Field; 2] = [Field::new("x", "x"), Field::new("last", "last")];
        with_module(|ctx| {
            // The tree now limits total field names, not the number of siblings.
            // Grow long paths to exhaust that budget without a huge fan-out.
            let mut path = (0..64).map(|i| ctx.new_text(&format!("f{i}")).unwrap()).collect::<Vec<_>>();
            path[0] = ctx.field_name("x").unwrap();
            for i in 0..=u8::MAX {
                path[1] = ctx.new_text(&format!("other{i}")).unwrap();
                if ctx.t_shape_of(abi::OBJECT, &path[..2]).is_none() { break; }
                let _ = ctx.t_shape_of(abi::OBJECT, &path);
            }
            path[1] = ctx.field_name("last").unwrap();
            assert!(ctx.t_shape_of(abi::OBJECT, &path[..2]).is_none());
            let mut session = Session::new(ctx, View::new(b"test", abi::OBJECT, false, false).unwrap());
            let record = Compiled::try_write_floats_checked(&mut session, &FIELDS, [1., 2.]).unwrap().unwrap();
            assert!(ctx.state().bound.shapes.borrow().is_empty());
            for (field, expected) in FIELDS.iter().zip([1., 2.]) {
                let key = ctx.field_name(field.snake).unwrap();
                assert_eq!(ctx.raw_get(&record, &key).unwrap().unwrap().as_num(), Some(expected));
            }
            assert_eq!(ctx.pending.get(), 0);
        });
    }

    #[test]
    fn record_results_revalidate_unshaped_fields_with_each_host_spelling() {
        static FIELDS: [Field; 2] = [Field::new("x_part", "xPart"), Field::new("y", "y")];
        let rules = Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS).with(Rules::PROTOTYPE_FIELD);
        with_names(rules, &["x_part", "xPart", "y"], |ctx| {
            let record = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let proto = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            for i in [2, 0, 1] {
                ctx.raw_set(&record, ctx.constant(i).clone(), Value::num(i as f64 + 1.)).unwrap();
            }
            assert_eq!(record.with_table(|t| t.dictionary()), Some(true));
            let read = |camel: bool| {
                let view = View::new(b"test", abi::OBJECT, camel, false).unwrap();
                let plans = &ctx.state().bound.plans[usize::from(camel)];
                record.read_table(|t| ctx.dictionary_floats::<2>(&record, t, view, &FIELDS, plans)).flatten()
            };
            assert_eq!(read(false), Some([1., 3.]));
            assert_eq!(read(true), Some([2., 3.]));
            let y = ctx.constant(2);
            assert!(ctx.t_remove_own(&record, y).unwrap());
            ctx.raw_set(&proto, y.clone(), Value::num(8.)).unwrap();
            ctx.t_set_prototype(&record, proto).unwrap();
            assert!(read(true).is_none());
            assert_eq!(ctx.field(&record, y).unwrap().as_num(), Some(8.));
            ctx.raw_set(&record, y.clone(), Value::num(9.)).unwrap();
            assert_eq!(read(true), Some([2., 9.]));
            ctx.raw_set(&record, y.clone(), ctx.new_text("11").unwrap()).unwrap();
            assert!(read(false).is_none());
            assert_eq!(ctx.pending.get(), 0);
        });
    }

    #[test]
    fn record_results_cache_the_complete_spelling_and_the_current_module_only() {
        const NAME: &str = "range";
        let prefix: &'static str = &NAME[..1];
        for names in [["range", "r"], ["r", "range"]] {
            with_names(Rules::default(), &names, |ctx| {
                assert!(ctx.state().bound.field_names.borrow().is_empty());
                for _ in 0..3 {
                    for name in [prefix, NAME, "missing"] {
                        let value = ctx.field_name(name).unwrap();
                        assert!(same_text(ctx, &value, name));
                        let at = names.iter().position(|&s| s == name);
                        if let Some(i) = at {
                            assert_eq!(ctx.state().module.constants[i].word(), value.word());
                        }
                        assert!(ctx.state().bound.field_names.borrow().iter()
                            .any(|&(n, remembered)| n == name && remembered == at));
                    }
                }
                assert_eq!(ctx.state().bound.field_names.borrow().len(), 3);
            });
        }
    }

    #[test]
    fn record_results_match_the_whole_field_name() {
        with_module(|ctx| {
            for name in ["x", "x\0y", "xy", "radiusX", "diameter", "very_long_label"] {
                let value = ctx.field_name(name).unwrap();
                assert!(same_text(ctx, &value, name));
                assert!(!same_text(ctx, &value, &name[1..]));
                assert!(!same_text(ctx, &value, &format!("{name}_")));
            }
            assert!(!same_text(ctx, &Value::num(3.0), "3"));
        });
    }

    #[test]
    fn record_results_propagate_exhaustion_for_named_and_positional_records() {
        static FIELDS: [Field; 2] = [Field::new("x", "x"), Field::new("y", "y")];
        for kind in [abi::OBJECT, abi::VALUE] {
            with_module(|ctx| {
                let mut session = Session::new(ctx, View::new(b"test", kind, false, false).unwrap());
                // Keep every remaining heap object rooted across the allocation poll.
                let mut roots = Vec::new();
                for _ in ctx.heap.live_objects()..i64::from(ctx.limits.0) {
                    roots.push(ctx.new_table(Table::new(abi::OBJECT)).unwrap());
                }
                let result = Compiled::try_write_floats_checked(&mut session, &FIELDS, [1., 2.]);
                assert!(matches!(result, Err(RESOURCE)));
                assert_eq!(ctx.pending.get(), ALLOCATION);
                drop(roots);
            });
        }
    }

    #[test]
    fn record_results_decline_before_allocating_fields() {
        static FIELDS: [Field; 1] = [Field::new("a_long_uninterned_key", "aLongUninternedKey")];
        with_module(|ctx| {
            let mut session = Session::new(ctx, View::new(b"test", abi::OBJECT, false, false).unwrap());
            let before = (ctx.heap.live_objects(), ctx.pace.get());
            // The old hook has no error channel. Unsupported layouts and
            // mismatched widths must also leave the fallback free to run.
            assert!(Compiled::try_write_floats(&mut session, &FIELDS, [1.]).is_none());
            assert!(Compiled::try_write_floats_checked(&mut session, &FIELDS, [1., 2.]).unwrap().is_none());
            session.view.records = abi::CLASS;
            assert!(Compiled::try_write_floats_checked(&mut session, &FIELDS, [1.]).unwrap().is_none());
            assert_eq!(ctx.pending.get(), 0);
            assert_eq!((ctx.heap.live_objects(), ctx.pace.get()), before);
        });
    }

    #[test]
    fn record_results_distinguish_shared_prefixes() {
        static AXES: [Field; 3] = [Field::new("x", "x"), Field::new("y", "y"), Field::new("z_axis", "zAxis")];
        with_module(|ctx| {
            for camel in [true, false] {
                let view = View::new(b"test", abi::OBJECT, camel, false).unwrap();
                let mut session = Session::new(ctx, view);
                for short in [camel, !camel, camel] {
                    let value = if short {
                        Compiled::try_write_floats_checked(&mut session, &AXES[..2], [1., 2.])
                    } else {
                        Compiled::try_write_floats_checked(&mut session, &AXES, [1., 2., 3.])
                    }.unwrap().unwrap();
                    for (i, &field) in AXES.iter().enumerate() {
                        let key = ctx.field_name(view.spell(field)).unwrap();
                        let got = ctx.raw_get(&value, &key).unwrap();
                        assert_eq!(got.and_then(|v| v.as_num()), (!short || i < 2).then_some((i + 1) as f64));
                    }
                }
            }
        });
    }

    #[test]
    fn record_results_decline_colliding_spellings() {
        static FIELDS: [Field; 2] = [Field::new("a_b", "aB"), Field::new("aB", "aB")];
        with_module(|ctx| {
            let mut session = Session::new(ctx, View::new(b"test", abi::OBJECT, false, false).unwrap());
            assert!(Compiled::try_write_floats_checked(&mut session, &FIELDS, [1., 2.]).unwrap().is_some());
            session.view.camel = true;
            assert!(Compiled::try_write_floats_checked(&mut session, &FIELDS, [1., 2.]).unwrap().is_none());
            assert_eq!(ctx.pending.get(), 0);
            let record = Compiled::record(&mut session, &FIELDS, &[Value::num(1.), Value::num(2.)]).unwrap();
            let key = ctx.field_name("aB").unwrap();
            assert_eq!(ctx.raw_get(&record, &key).unwrap().unwrap().as_num(), Some(2.));
        });
    }
}
