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
}

impl View {
    fn new(host: &[u8], records: u32, camel: bool) -> Option<Self> {
        let mut name = [0; 15];
        name.get_mut(..host.len())?.copy_from_slice(host);
        core::str::from_utf8(host).ok()?;
        Some(Self { host: name, length: host.len() as u8, records, camel })
    }

    /// The `lumen_bind` host name whose `only`, `skip` and `rename` lists apply.
    pub fn host(&self) -> &str { core::str::from_utf8(&self.host[..usize::from(self.length)]).unwrap_or("") }

    fn spell(&self, f: Field) -> &'static str { if self.camel { f.camel } else { f.snake } }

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
    functions: RefCell<Vec<(FnItem<Compiled>, View)>>,
    /// The module objects made so far.
    modules: RefCell<Vec<(&'static Registered, View, Value)>>,
    /// Where records keep their fields, for each spelling of the field names.
    plans: [RecordCache; 2],
    /// The shape a record result of a field list is born with, by the list's address.
    shapes: RefCell<Vec<(usize, View, Rc<table::Shape>)>>,
}

/// The most shapes of record results kept.
const SHAPES: usize = 16;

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
    keep: RefCell<Vec<Box<dyn Any>>>,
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
    ctx.text_raw(v).is_some_and(|t| t.bytes() == s.as_bytes())
}

/// [`Intrinsic::BoundModule`].
pub(super) fn module(ctx: &Context, args: &[Value]) -> Res<Value> {
    let (Some(name), Some(host)) = (ctx.text_of(&library::arg(args, 0)), ctx.text_of(&library::arg(args, 1))) else {
        return ctx.raise(abi::TYPE);
    };
    let records = match library::arg(args, 2).as_index() {
        Some(k) if [abi::MAP, abi::OBJECT, abi::VALUE].iter().any(|&kind| k == i64::from(kind)) => k as u32,
        _ => return ctx.raise(abi::TYPE),
    };
    let camel = library::arg(args, 3).as_bool() == Some(true);
    let Some(view) = View::new(host.bytes(), records, camel) else { return Ok(Value::NIL) };
    let Some(module) = registered(name.bytes(), view.host()) else { return Ok(Value::NIL) };
    let bound = &ctx.state().bound;
    let made = bound.modules.borrow().iter().find(|(m, v, _)| core::ptr::eq(*m, module) && *v == view).map(|(.., o)| o.clone());
    if let Some(object) = made { return Ok(object); }
    let mut items = ModuleItems::default();
    (module.items)(&mut items);
    let object = ctx.module_object(view, items)?;
    let mut modules = bound.modules.borrow_mut();
    if modules.try_reserve(1).is_err() { return ctx.exhausted(); }
    modules.push((module, view, object.clone()));
    Ok(object)
}

impl Context {
    /// An object holding the functions and constants of a module, named as `view` names them.
    fn module_object(&self, view: View, items: ModuleItems<Compiled>) -> Res<Value> {
        let object = self.new_table(Table::new(abi::OBJECT))?;
        for f in items.functions.iter().filter(|f| f.desc.exposed_to(view.host()) && f.desc.role == Role::Function) {
            let word = self.bind_function(*f, view)?;
            let name = f.desc.fixed_name(view.host()).unwrap_or(f.desc.name);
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
        let index = match functions.iter().position(|(g, v)| core::ptr::eq(g.desc, f.desc) && *v == view) {
            Some(i) => i,
            None => {
                if functions.len() >= (u32::MAX - abi::BOUND_NATIVE) as usize { return self.raise(abi::TYPE); }
                if functions.try_reserve(1).is_err() { return self.exhausted(); }
                functions.push((f, view));
                functions.len() - 1
            }
        };
        Ok(native_word(abi::BOUND_NATIVE + index as u32))
    }

    /// Run the native module function `bits` (see [`abi::BOUND_NATIVE`]) with these arguments,
    /// a receiver first for a method, and these named arguments.
    pub(super) fn call_bound(&self, bits: u32, args: &[Value], named: &[(Value, Value)]) -> Res<Value> {
        let index = bits.checked_sub(abi::BOUND_NATIVE).map_or(usize::MAX, |i| i as usize);
        let Some((item, view)) = self.state().bound.functions.borrow().get(index).copied() else {
            return self.raise(abi::NOT_CALLABLE);
        };
        self.state().native.set(bits);
        let (this, args) = match args.split_first() {
            Some((this, rest)) if item.desc.role.has_receiver() => (this, rest),
            _ if item.desc.role.has_receiver() => (&ABSENT, args),
            _ => (&NOTHING, args),
        };
        let cx = Cx { context: self, view, bits, args, this, named, desc: item.desc, keep: RefCell::new(Vec::new()) };
        (item.entry)(&cx)
    }

    /// The name of a native module function, when `bits` names one.
    pub(super) fn bound_name(&self, bits: u64) -> Option<&'static str> {
        let index = u32::try_from(bits).ok()?.checked_sub(abi::BOUND_NATIVE)? as usize;
        let (item, view) = *self.state().bound.functions.borrow().get(index)?;
        Some(item.desc.fixed_name(view.host()).unwrap_or(item.desc.name))
    }

    /// A field name as a text: the program's own constant when it has one, so tables that get
    /// the field from the program and from a native share their shapes.
    fn field_name(&self, name: &str) -> Res<Value> {
        let found = self.state().module.constants.iter().find(|c| c.is_text() && same_text(self, c, name));
        match found {
            Some(c) => Ok(c.clone()),
            None => self.new_text(name),
        }
    }

    /// The shape of a record of `names` as `view` spells and builds them.
    fn record_shape(&self, names: &'static [Field], view: View) -> Option<Rc<table::Shape>> {
        let key = names.as_ptr() as usize;
        let bound = &self.state().bound;
        if let Some((.., shape)) = bound.shapes.borrow().iter().find(|(k, v, _)| *k == key && *v == view) {
            return Some(shape.clone());
        }
        let mut spelled = Vec::new();
        spelled.try_reserve_exact(names.len()).ok()?;
        for f in names { spelled.push(self.field_name(view.spell(*f)).ok()?); }
        let shape = self.t_shape_of(view.records, &spelled)?;
        let mut shapes = bound.shapes.borrow_mut();
        if shapes.len() >= SHAPES { shapes.remove(0); }
        if shapes.try_reserve(1).is_ok() { shapes.push((key, view, shape.clone())); }
        Some(shape)
    }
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

    fn bind<'c, const N: usize>(cx: &'c Cx<'_>) -> Result<[Option<&'c Value>; N], u32> {
        let mut out = [None; N];
        let checked = cx.context.rules().has(Rules::CHECKED_ARITY);
        let positional = usize::from(cx.desc.max_pos);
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
        let Some(text) = cx.context.text_of(v) else { return Err(cx.type_error(v, at, "bytes")) };
        Ok(cx.keep(text).bytes())
    }
    fn to_bytes_mut<'c>(cx: &'c Cx<'_>, v: &'c Value, at: Slot) -> Result<&'c mut [u8], u32> {
        Err(cx.type_error(v, at, "a writable buffer"))
    }
    fn to_byte_vec(cx: &Cx<'_>, v: &Value, at: Slot) -> Result<Vec<u8>, u32> {
        let bytes = Self::to_bytes(cx, v, at)?;
        let mut out = Vec::new();
        if out.try_reserve_exact(bytes.len()).is_err() { return cx.context.exhausted(); }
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
        match i64::try_from(n) {
            Ok(n) => Ok(library::int_out(s.context(), n)),
            Err(_) => Self::from_bigint(s, BigInt::from_i128(n)),
        }
    }
    fn from_bigint(s: &mut Session, n: BigInt) -> Result<Value, u32> {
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
        s.context().new_bytes(&b).unwrap_or(Value::NIL)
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
                _ if cx.context.big_value(v).is_some() => Sort::BigInt,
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
        let record = ctx.new_table(Table::new(s.view.records))?;
        for (f, v) in names.iter().zip(values) {
            ctx.raw_set(&record, ctx.field_name(s.view.spell(*f))?, v.clone())?;
        }
        Ok(record)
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
        let kind = v.table_kind().filter(|&k| cx.view.reads(k))?;
        if !cx.context.t_slots_answer(v, kind) { return None; }
        let plans = &cx.context.state().bound.plans[usize::from(cx.view.camel)];
        v.read_table(|t| {
            let (shape, keys, slots) = t.fixed_fields()?;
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
    fn try_write_floats<const N: usize>(s: &mut Session, names: &'static [Field], values: [f64; N]) -> Option<Value> {
        let ctx = s.context();
        if names.len() != N { return None; }
        if s.view.positional() {
            let mut items = Vec::new();
            items.try_reserve_exact(N).ok()?;
            items.extend(values.iter().map(|&x| Value::num(x)));
            return ctx.new_list(abi::VALUE, items).ok();
        }
        let shape = ctx.record_shape(names, s.view)?;
        let mut slots = Vec::new();
        slots.try_reserve_exact(N).ok()?;
        slots.extend(values.iter().map(|&x| Value::num(x)));
        let mut table = Table::new(s.view.records);
        table.use_fixed(table::Fixed::filled(shape, slots));
        ctx.new_table(table).ok()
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
