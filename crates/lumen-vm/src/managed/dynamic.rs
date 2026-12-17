//! Runtime of the dynamic tier. See [`crate::aot_abi::dynamic`] for the
//! contract with compiled code.
//!
//! Ownership has one rule. A [`Value`] owns its reference, wherever it is
//! stored: a register, a table, a cell, an upvalue, the result pack or a Rust
//! local. Cloning acquires and dropping releases. Values inside payloads are
//! traced, and every other value is an external root for the collector.
//!
//! # Safety
//! Services run on the context's owner thread with `base` pointing into the
//! current activation. No payload may stay borrowed across an allocation, a
//! drop of a foreign value, or a call into compiled code. Clone what is needed
//! out of a borrow first.
use super::*;
use crate::aot_abi::dynamic as abi;
pub use abi::{Hook, Intrinsic, Rules, Word};
use alloc::vec::Vec;

mod arith;
#[cfg(feature = "aot-bigint")]
mod big;
#[cfg(feature = "aot-buffer")]
mod bytes;
mod call;
#[cfg(feature = "aot-fiber")]
mod fiber;
mod image;
mod library;
mod number;
mod table;
mod text;
#[cfg(feature = "aot-buffer")]
mod typed;
#[cfg(feature = "aot-buffer")]
mod memory;

pub use arith::*;
pub use call::*;
#[cfg(feature = "aot-fiber")]
pub use fiber::*;
pub use image::*;
pub use library::*;
pub use table::*;
pub use text::*;

pub type ServiceFn = unsafe extern "C" fn(*mut Context, *mut Word, u32, u32, u32, u32) -> u32;
/// A compiled function. `pc` is 0, or the continuation after a suspension.
pub type Body = unsafe extern "C" fn(*mut Context, *mut Word, u32) -> u32;
/// Receives complete fragments. Channel 0 is ordinary output, 1 is errors.
pub type Output = unsafe extern "C" fn(u32, *const u8, u32);
/// Reads a clock of the host in seconds: source 0 is monotonic, 1 is the wall clock.
pub type Clock = unsafe extern "C" fn(u32) -> f64;
/// The error is a status. Its kind or thrown value is pending in the context.
pub type Res<T> = Result<T, u32>;

/// An owned word.
#[repr(transparent)]
#[derive(Debug)]
pub struct Value(Word);

impl Value {
    pub const NIL: Self = Self(Word::NIL);
    pub const HOLE: Self = Self(Word { tag: abi::HOLE, aux: 0, bits: 0 });
    pub const NULL: Self = Self(Word { tag: abi::NULL, aux: 0, bits: 0 });
    pub const fn num(n: f64) -> Self { Self(Word::num(n)) }
    pub const fn int(n: i64) -> Self { Self(Word::int(n)) }
    pub const fn bool(b: bool) -> Self { Self(Word::bool(b)) }
    pub const fn plain(word: Word) -> Self { assert!(word.tag != abi::REF); Self(word) }
    pub fn object(root: Gc<Payload>) -> Self {
        Self(Word { tag: abi::REF, aux: 0, bits: Gc::into_raw(root) as usize as u64 })
    }
    /// Mark a text constant with its index, which every copy of the value keeps.
    pub(super) fn name_constant(&mut self, index: usize) {
        if let Ok(n) = u32::try_from(index + 1) { self.0.aux = n; }
    }
    pub const fn word(&self) -> Word { self.0 }
    pub const fn tag(&self) -> u32 { self.0.tag }
    pub const fn is_nil(&self) -> bool { self.0.tag == abi::NIL }
    /// NIL, NULL or HOLE.
    pub const fn is_empty(&self) -> bool { self.0.tag <= abi::HOLE }
    /// The payload of a reference.
    pub fn handle(&self) -> Option<Handle> {
        (self.0.tag == abi::REF).then_some(self.0.bits as usize as Handle)
    }
    /// The payload of a reference, borrowed for as long as this value.
    pub fn payload(&self) -> Option<&GcBox<Payload>> {
        // SAFETY: an owned reference keeps its box alive.
        self.handle().map(|h| unsafe { &*h })
    }
    pub fn same(&self, other: &Self) -> bool {
        self.0.tag == other.0.tag && self.0.bits == other.0.bits
    }
    pub fn as_bool(&self) -> Option<bool> {
        (self.0.tag == abi::BOOL).then_some(self.0.bits != 0)
    }
    /// The exact integer of INT, INT32 or BOOL-free integral doubles.
    pub fn as_index(&self) -> Option<i64> {
        match self.0.tag {
            abi::INT | abi::INT32 => Some(self.0.bits as i64),
            abi::NUM => {
                let n = f64::from_bits(self.0.bits);
                let i = n as i64;
                (i as f64 == n && n.abs() < 9_007_199_254_740_992.0).then_some(i)
            }
            _ => None,
        }
    }
    /// The double of NUM, FLOAT32, INT or INT32.
    pub fn as_num(&self) -> Option<f64> {
        match self.0.tag {
            abi::NUM => Some(f64::from_bits(self.0.bits)),
            abi::FLOAT32 => Some(f32::from_bits(self.0.bits as u32) as f64),
            abi::INT | abi::INT32 => Some(self.0.bits as i64 as f64),
            _ => None,
        }
    }
    /// Run `f` on this value's table.
    pub fn with_table<T>(&self, f: impl FnOnce(&mut Table) -> T) -> Option<T> {
        match &mut self.payload()?.borrow_mut().kind {
            Kind::Dynamic(Object::Table(t)) => {
                let out = f(t);
                t.expose();
                Some(out)
            }
            _ => None,
        }
    }
    pub fn with_function<T>(&self, f: impl FnOnce(&mut Function) -> T) -> Option<T> {
        match &mut self.payload()?.borrow_mut().kind {
            Kind::Dynamic(Object::Function(t)) => Some(f(t)),
            _ => None,
        }
    }
    /// Table kind, or None for every other value.
    pub fn table_kind(&self) -> Option<u32> { self.with_table(|t| t.kind) }
    pub fn is_text(&self) -> bool {
        self.payload().is_some_and(|p| matches!(p.borrow().kind, Kind::Text(_)))
    }
}

impl Clone for Value {
    fn clone(&self) -> Self {
        // SAFETY: an owned reference is live.
        if let Some(h) = self.handle() { unsafe { Gc::increment_strong_count(h); } }
        Self(self.0)
    }
}

impl Drop for Value {
    fn drop(&mut self) {
        // SAFETY: consumes exactly the count this value owns.
        if let Some(h) = self.handle() { unsafe { Gc::decrement_strong_count(h); } }
    }
}

impl Default for Value {
    fn default() -> Self { Self::NIL }
}

static EMPTY: abi::Direct = abi::Direct { data: 0, readable: 0, writable: 0, count: 0 };

/// The view of an object without elements.
pub(super) fn no_view() -> u64 { core::ptr::from_ref(&EMPTY) as usize as u64 }

const _: () = assert!(GcBox::<Payload>::VALUE_OFFSET + core::mem::offset_of!(Payload, view) == abi::VIEW_OFFSET as usize);

/// Payloads of this tier. Text reuses the existing text kind.
pub(super) enum Object {
    Table(Box<Table>),
    Function(Box<Function>),
    Cell(Value),
    Iterator(Box<table::Cursor>),
    #[cfg(feature = "aot-fiber")]
    Fiber(Box<fiber::Fiber>),
    /// A compiled regular expression: native state, with its source and flags as edges.
    #[cfg(feature = "aot-regex")]
    Regex(Box<library::regex::Compiled>),
    /// Raw bytes with no edges.
    #[cfg(feature = "aot-buffer")]
    Bytes(Vec<u8>),
    /// A window of a buffer read as numbers of one kind, with the buffer and prototype as edges.
    #[cfg(feature = "aot-buffer")]
    Typed(Box<typed::Typed>),
    /// A position in a buffer or a list of numbers, read and written as numbers of any kind.
    #[cfg(feature = "aot-buffer")]
    Memory(Box<memory::Memory>),
    /// An integer beyond 64 bits, with no edges. Never holds a value that fits INT.
    #[cfg(feature = "aot-bigint")]
    Big(lumen_common::bigint::BigInt),
    /// Immutable bytes with no edges.
    #[cfg(feature = "aot-buffer")]
    Frozen(Vec<u8>),
}

impl Object {
    pub(super) fn trace<V: Visitor<Payload>>(&self, from: usize, limit: usize, visitor: &mut V) -> Option<usize> {
        match self {
            Self::Table(t) => t.trace(from, limit, visitor),
            Self::Function(f) => trace(f.edges(), from, limit, visitor),
            Self::Cell(v) => trace(core::iter::once(v), from, limit, visitor),
            Self::Iterator(i) => i.trace(from, limit, visitor),
            #[cfg(feature = "aot-fiber")]
            Self::Fiber(f) => f.trace(from, limit, visitor),
            #[cfg(feature = "aot-regex")]
            Self::Regex(r) => trace(r.edges(), from, limit, visitor),
            #[cfg(feature = "aot-buffer")]
            Self::Typed(t) => trace(t.edges(), from, limit, visitor),
            #[cfg(feature = "aot-buffer")]
            Self::Memory(m) => trace(m.edges(), from, limit, visitor),
            #[cfg(feature = "aot-buffer")]
            Self::Bytes(_) => None,
            #[cfg(feature = "aot-bigint")]
            Self::Big(_) => None,
            #[cfg(feature = "aot-buffer")]
            Self::Frozen(_) => None,
        }
    }
}

/// Visit `limit` edges starting at number `from`. Returns where to continue.
pub(super) fn trace<'a, V: Visitor<Payload>>(
    edges: impl Iterator<Item = &'a Value>, from: usize, limit: usize, visitor: &mut V,
) -> Option<usize> {
    let mut edges = edges.skip(from);
    for _ in 0..limit {
        let value = edges.next()?;
        if let Some(target) = value.payload() { visitor.strong(target); }
    }
    edges.next().map(|_| from + limit)
}

pub struct Function {
    /// Index in the module image.
    pub index: u32,
    pub upvalues: Vec<Value>,
    /// The bound receiver, or HOLE for an unbound function.
    pub receiver: Value,
    /// Bound leading arguments and the target, when this wraps a function.
    pub target: Value,
    pub arguments: Vec<Value>,
    /// Bound arguments that follow the call's own.
    pub trailing: Vec<Value>,
    /// Default values for the trailing parameters.
    pub defaults: Vec<Value>,
    /// Own properties (a prototype object, attributes). NIL until used.
    pub fields: Value,
}

impl Function {
    fn edges(&self) -> impl Iterator<Item = &Value> {
        self.upvalues.iter().chain([&self.receiver, &self.target, &self.fields])
            .chain(&self.arguments).chain(&self.trailing).chain(&self.defaults)
    }
}

/// One decoded function record of the image.
pub struct FunctionInfo {
    pub body: Cell<Option<Body>>,
    pub name: u32,
    pub flags: u32,
    pub registers: u16,
    pub params: u16,
    pub required: u16,
    pub upvalues: u16,
    pub names: Vec<u32>,
}

/// One active compiled call. Registers start at `base` in the stack and
/// `varargs` values sit directly below them, so the activation owns the stack
/// range `base - varargs .. base + registers + SCRATCH`.
pub struct Activation {
    pub function: Value,
    pub info: u32,
    pub base: usize,
    pub varargs: usize,
    /// Arguments the call supplied, before defaults and dropping.
    pub given: usize,
    /// Destination register and result count operand (`c` of Call) of the
    /// call in progress, for delivering results after a suspension.
    pub site: (u32, u32),
}

/// Registers past `FunctionInfo::registers` that compiled code may use.
pub const SCRATCH: usize = 5;

/// Immutable module data, decoded once.
pub struct Module {
    pub rules: Rules,
    pub constants: Vec<Value>,
    pub functions: Vec<FunctionInfo>,
    /// Sorted by kind then by constant text at open.
    pub methods: Vec<(u8, u32, u32)>,
    pub hooks: [u32; abi::HOOKS],
    pub kind_names: Vec<(u8, u32)>,
    pub errors: Vec<(u32, u32)>,
    pub exports: Vec<u32>,
    /// Text constants spelling the callee of each call site.
    pub callees: Vec<u32>,
    /// What is remembered about each constant as a name.
    pub hints: Vec<NameHint>,
    /// `(constant << 8 | receiver kind, method word)` of recent method lookups, see `t_method_word`.
    pub found: [Cell<(u32, u32)>; FOUND],
}

/// Entries of [`Module::found`].
pub const FOUND: usize = 64;

/// A constant text as the name of a global or field.
#[derive(Clone)]
pub struct NameHint {
    pub hash: u64,
    /// Where the global was last found, or `u32::MAX`.
    pub global: Cell<u32>,
    /// Where a field of that name was last found in its table, or `u32::MAX`.
    pub field: Cell<u32>,
}

/// Mutable state of this tier. Present after `lumen_v1_module_open`.
pub struct State {
    pub module: Module,
    /// Names to values. A MAP table.
    pub globals: Value,
    /// Fixed capacity, so register addresses stay stable during a call.
    pub stack: Box<[core::cell::UnsafeCell<Value>]>,
    pub top: Cell<usize>,
    pub activations: RefCell<Vec<Activation>>,
    pub pack: RefCell<Vec<Value>>,
    /// The thrown value while THROWN_VALUE is pending.
    pub raised: RefCell<Value>,
    /// Names of the traced frames the pending exception left, innermost first.
    pub frames: RefCell<Vec<Value>>,
    /// Depth of the activation whose own frame a handler just added to the trace, or 0.
    pub here: Cell<usize>,
    /// Named arguments for the next activation of a function that takes both varargs and a
    /// named-argument map. NIL when there are none.
    pub named: RefCell<Value>,
    /// A failure was recorded by `RecordFailure`: the host entry that returns next reports it.
    pub failed: Cell<bool>,
    /// The first message `RecordFailure` was given.
    pub failure: RefCell<Option<alloc::string::String>>,
    /// State of the generator behind `RandomNext`. Zero until seeded.
    pub random: Cell<u64>,
    /// Keys made by `UniqueKey` so far.
    pub unique: Cell<u64>,
    /// The pack holds every result of the intrinsic that just returned.
    pub spread: Cell<bool>,
    /// Position prefix and message variant with its operands of the error raised last.
    /// The error for an exhausted stack is being built.
    pub overflowing: Cell<bool>,
    pub site: RefCell<Option<alloc::string::String>>,
    pub detail: RefCell<(u32, Vec<alloc::string::String>)>,
    /// Activation depth at which a native runs directly under a protected call, or `usize::MAX`.
    pub direct: Cell<usize>,
    /// The intrinsic running last, named in argument errors.
    pub native: Cell<u32>,
    /// Counts the changes to classes that invalidate the guard bits cached in their tables.
    pub epoch: Cell<u32>,
    /// What the generator that just finished returned, for the STOPPED error that reports it.
    pub returned: RefCell<Value>,
    /// The key a missing-key error is about, for the error object that reports it.
    pub culprit: RefCell<Value>,
    #[cfg(feature = "aot-fiber")]
    pub fibers: fiber::Scheduler,
}

impl Context {
    /// The open module. Compiled code only runs with one.
    pub(super) fn state(&self) -> &State {
        self.dynamic.get().expect("no open module")
    }
    pub(super) fn rules(&self) -> Rules { self.state().module.rules }
    pub(super) fn constant(&self, index: u32) -> &Value { &self.state().module.constants[index as usize] }

    /// Raise a runtime error of this kind.
    #[cfg_attr(feature = "aot-trace", track_caller)]
    pub(super) fn raise<T>(&self, kind: u32) -> Res<T> {
        #[cfg(feature = "aot-trace")]
        self.trace_raise(kind, core::panic::Location::caller(), &[]);
        self.note_raise(0, Vec::new());
        Err(self.fail(EXCEPTION, kind))
    }
    /// Raise `kind` with the operands a message template of `variant` names.
    #[cfg_attr(feature = "aot-trace", track_caller)]
    pub(super) fn raise_with<T>(&self, kind: u32, variant: u32, operands: Vec<alloc::string::String>) -> Res<T> {
        #[cfg(feature = "aot-trace")]
        self.trace_raise(kind, core::panic::Location::caller(), &operands);
        self.note_raise(variant, operands);
        Err(self.fail(EXCEPTION, kind))
    }
    fn note_raise(&self, variant: u32, operands: Vec<alloc::string::String>) {
        let Some(state) = self.dynamic.get() else { return };
        if self.rules().has(Rules::TRACE_FRAMES) { state.frames.borrow_mut().clear(); }
        *state.detail.borrow_mut() = (variant, operands);
        let site = self.position(1);
        *state.site.borrow_mut() = site;
    }
    /// Report where the runtime raised an error on the error channel.
    #[cfg(feature = "aot-trace")]
    fn trace_raise(&self, kind: u32, at: &core::panic::Location<'_>, operands: &[alloc::string::String]) {
        let info = self.state().activations.borrow().last().map(|a| a.info as usize);
        let name = info.and_then(|i| self.state().module.functions.get(i)).map(|f| f.name).filter(|n| *n != abi::NONE);
        let function = name.map(|n| self.constant(n).clone()).and_then(|v| self.display(&v, false).ok()).unwrap_or_default();
        self.write(1, alloc::format!("raise {kind:#x} at {at} in function {function} {operands:?}\n").as_bytes());
    }
    /// An exhausted budget. Handlers of the program never see it.
    pub(super) fn exhausted<T>(&self) -> Res<T> { Err(self.fail(RESOURCE, ALLOCATION)) }
    /// Raise a program value.
    pub(super) fn raise_value<T>(&self, value: Value) -> Res<T> {
        // `caught` stands HOLE in for a cancellation the program has no class for.
        if value.0.tag == abi::HOLE { return self.raise(abi::CANCELLED); }
        *self.state().raised.borrow_mut() = value;
        Err(self.fail(EXCEPTION, abi::THROWN_VALUE))
    }

    /// Account for `bytes` of storage about to be owned outside the slab (text, buffers) and
    /// collect when the bytes allocated since the last collection reach what survived it, with a
    /// floor of a quarter of the slab budget. Doubling keeps the collections amortised.
    pub(super) fn pace(&self, bytes: usize) {
        let floor = (self.limits.1 / 4).max(4096);
        let (fresh, trigger) = self.pace.get();
        let trigger = if trigger == 0 { floor } else { trigger };
        let fresh = fresh.saturating_add(bytes);
        if fresh < trigger || self.poll() != OK {
            self.pace.set((fresh, trigger));
            return;
        }
        let mut live = 0usize;
        self.heap.for_each_live_gc(|object| {
            if let Ok(payload) = object.try_borrow() { live = live.saturating_add(weight(&payload.kind)); }
        });
        self.pace.set((bytes, live.max(floor)));
    }
    /// Allocate under the context's budget. Collects once when it is reached.
    /// What is remembered about a text that is a constant of the module, with its index.
    #[inline]
    pub(super) fn name_hint(&self, name: &Value) -> Option<(u32, &NameHint)> {
        if name.0.tag != abi::REF || name.0.aux == 0 { return None; }
        let (index, module) = (name.0.aux - 1, &self.state().module);
        let same = module.constants.get(index as usize).is_some_and(|c| c.same(name));
        Some((index, module.hints.get(index as usize).filter(|_| same)?))
    }
    pub(super) fn object(&self, object: Object) -> Res<Value> {
        #[cfg(feature = "aot-buffer")]
        if let Object::Bytes(b) | Object::Frozen(b) = &object { self.pace(b.len()); }
        let full = self.heap.live_objects() >= i64::from(self.limits.0);
        if full { let _ = self.poll(); }
        let root = self.allocate(0, 0)?;
        {
            let mut payload = root.borrow_mut();
            payload.kind = Kind::Dynamic(object);
            payload.view = match &mut payload.kind {
                Kind::Dynamic(Object::Table(t)) => t.expose(),
                Kind::Dynamic(Object::Cell(v)) => core::ptr::from_mut(v) as usize as u64 | 1,
                _ => no_view(),
            };
        }
        Ok(Value::object(root))
    }
    pub(super) fn new_table(&self, table: Table) -> Res<Value> {
        self.object(Object::Table(self.boxed(table)?))
    }
    pub(super) fn new_list(&self, kind: u32, items: Vec<Value>) -> Res<Value> {
        self.new_table(Table::from_items(kind, items))
    }
    pub(super) fn boxed<T>(&self, value: T) -> Res<Box<T>> {
        inline::try_box(value).map_or_else(|| self.exhausted(), Ok)
    }
    /// Append with a fallible reservation.
    pub(super) fn push<T>(&self, to: &mut Vec<T>, value: T) -> Res<()> {
        if to.try_reserve(1).is_err() { return self.exhausted(); }
        to.push(value);
        Ok(())
    }
    /// Write text to a channel of the host's sink.
    pub(super) fn write(&self, channel: u32, bytes: &[u8]) {
        if let Some(out) = self.output.get() {
            // SAFETY: the host's sink reads the fragment during the call.
            unsafe { out(channel, bytes.as_ptr(), bytes.len() as u32) }
        }
    }
}

/// The registers of the running activation.
#[derive(Clone, Copy)]
pub struct Regs(*mut Value);

impl Regs {
    /// # Safety
    /// `base` is the base a compiled body received or passed to a service.
    pub unsafe fn new(base: *mut Word) -> Self { Self(base.cast()) }
    pub fn get(&self, r: u32) -> Value {
        // SAFETY: the compiler only names registers of the activation, and
        // no reference into the stack is ever kept.
        unsafe { (*self.0.add(r as usize)).clone() }
    }
    pub fn word(&self, r: u32) -> Word {
        // SAFETY: as above.
        unsafe { (*self.0.add(r as usize)).word() }
    }
    /// Look at a register in place. `f` must not run compiled code or store to a register.
    #[inline]
    pub(super) fn peek<T>(&self, r: u32, f: impl FnOnce(&Value) -> T) -> T {
        // SAFETY: as above, and nothing writes the register while `f` runs.
        f(unsafe { &*self.0.add(r as usize) })
    }
    /// Store and release the previous value last, outside any borrow.
    pub fn set(&self, r: u32, value: Value) {
        // SAFETY: as above. The old value drops after the slot is valid.
        drop(unsafe { core::ptr::replace(self.0.add(r as usize), value) });
    }
    pub fn take(&self, r: u32) -> Value {
        // SAFETY: as above.
        unsafe { core::ptr::replace(self.0.add(r as usize), Value::NIL) }
    }
    pub fn list(&self, ctx: &Context, first: u32, count: u32) -> Res<Vec<Value>> {
        let mut out = Vec::new();
        for r in first..first + count { ctx.push(&mut out, self.get(r))?; }
        Ok(out)
    }
}

/// Define services. The body is a `Res<()>` expression over a context
/// reference, the registers and the four operands.
macro_rules! service {
    ($( $(#[$m:meta])* fn $name:ident($ctx:ident, $r:ident, $a:ident, $b:ident, $c:ident, $imm:ident) $body:block )+) => {
        $(
            $(#[$m])*
            /// # Safety
            /// Called by compiled code under the module contract.
            #[no_mangle]
            pub unsafe extern "C" fn $name(
                raw: *mut $crate::managed::Context, base: *mut $crate::managed::dynamic::Word,
                $a: u32, $b: u32, $c: u32, $imm: u32,
            ) -> u32 {
                let Some($ctx) = raw.as_ref() else { return $crate::aot_abi::INVALID };
                let $r = $crate::managed::dynamic::Regs::new(base);
                let _ = (&$r, $a, $b, $c, $imm);
                let run = || -> $crate::managed::dynamic::Res<()> { $body };
                match run() { Ok(()) => $crate::aot_abi::OK, Err(status) => status }
            }
        )+
    };
}
pub(super) use service;

// Operations shared between the files of this module, by owner:
//
// call.rs
//   Context::call_value(&self, f: &Value, args: Vec<Value>) -> Res<Value>          first result
//   Context::call_values(&self, f: &Value, args: Vec<Value>) -> Res<Vec<Value>>    all results
//   Context::call_keywords(&self, f: &Value, args: Vec<Value>, named: &Value) -> Res<Value>
//   Context::call_hook(&self, on: &Value, hook: Hook, args: Vec<Value>) -> Res<Option<Value>>
//   Context::construct_value(&self, class: &Value, args: Vec<Value>) -> Res<Value>
//   Context::enter(&self, function: Value, args: Vec<Value>) -> Res<()>            results in the pack
//   Context::caught(&self) -> Res<Value>                                           take the pending exception
//   Context::is_callable(&self, v: &Value) -> bool
// arith.rs
//   Context::truthy(&self, v: &Value) -> Res<bool>
//   Context::equal(&self, a: &Value, b: &Value) -> Res<bool>                       language equality
//   Context::identical(&self, a: &Value, b: &Value) -> bool                        key equality, no hooks
//   Context::compare(&self, op: u32, a: &Value, b: &Value) -> Res<bool>
//   Context::arith(&self, op: u32, a: &Value, b: &Value) -> Res<Value>
//   Context::to_num(&self, v: &Value) -> Res<f64>
//   Context::to_int(&self, v: &Value) -> Res<i64>
//   Context::hash(&self, v: &Value) -> Res<u64>                                    consistent with identical
// table.rs
//   Context::get(&self, on: &Value, key: &Value) -> Res<Value>                     full index semantics
//   Context::set(&self, on: &Value, key: Value, value: Value) -> Res<()>
//   Context::field(&self, on: &Value, name: &Value) -> Res<Value>
//   Context::set_field(&self, on: &Value, name: &Value, value: Value) -> Res<()>
//   Context::lookup(&self, on: &Value, name: &Value) -> Res<Option<Value>>         field without a missing error
//   Context::raw_get(&self, on: &Value, key: &Value) -> Res<Option<Value>>
//   Context::raw_set(&self, on: &Value, key: Value, value: Value) -> Res<()>
//   Context::remove(&self, on: &Value, key: &Value) -> Res<Option<Value>>
//   Context::contains(&self, on: &Value, key: &Value) -> Res<bool>
//   Context::hook(&self, on: &Value, hook: Hook) -> Option<Value>                  unbound hook function
//   Context::iterate(&self, v: &Value, mode: u32) -> Res<Value>                    iterator of `Iterate`
//   Context::advance(&self, iterator: &Value) -> Res<Option<Value>>
//   Context::collect(&self, v: &Value) -> Res<Vec<Value>>                          every value of an iterable
//   Context::instance_of(&self, v: &Value, class: &Value) -> Res<bool>
//   Context::length(&self, v: &Value) -> Res<usize>
//   receiver_kind(v: &Value) -> Option<u8>                                         `ON_*` of a value
// text.rs
//   Context::text(&self, v: &Value) -> Option<Text>  (as `text_of`)                cheap clone of the buffer
//   Context::new_text(&self, s: &str) -> Res<Value>                                in the module's unit mode
//   Context::new_bytes(&self, b: &[u8]) -> Res<Value>
//   Context::new_spelled(&self, s: &str) -> Res<Value>                           characters already in the module's spelling
//   Context::display(&self, v: &Value, quoted: bool) -> Res<alloc::string::String>
//   Context::text_units(&self, v: &Value) -> usize
//   Context::text_at(&self, v: &Value, unit: usize) -> Res<Value>                  one-unit text
//   Context::concat(&self, parts: &[Value]) -> Res<Value>
//   Context::text_slice(&self, v: &Value, from: usize, to: usize) -> Res<Value>
// number.rs
//   format_number(n: f64, format: abi::NumberFormat) -> alloc::string::String
//   parse_number(s: &str) -> Option<f64>
// library.rs
//   Context::intrinsic(&self, id: Intrinsic, args: Vec<Value>) -> Res<Value>       extra results go to the pack
// fiber.rs
//   Context::new_fiber(&self, function: Value, args: Vec<Value>, flags: u32) -> Res<Value>
//   Context::resume_fiber(&self, fiber: &Value, op: u32, values: Vec<Value>) -> Res<Resumption>
//   Context::fiber_intrinsic(&self, id: Intrinsic, args: Vec<Value>) -> Res<Value>
//   Context::advance_fiber(&self, fiber: &Value) -> Res<Option<Value>>             next of a generator, extra values to the pack
//   Context::native_boundary(&self) -> Boundary                                    guard: no suspension across a native frame
//   fiber_receiver(v: &Value) -> Option<u8>                                        ON_PROMISE or ON_FIBER of a fiber value
//   run_jobs(raw: *mut Context, limit: u32, ran: *mut u32) -> u32                  image.rs forwards lumen_v1_run_jobs

/// The bytes a value owns outside the slab.
fn weight(kind: &Kind) -> usize {
    match kind {
        Kind::Text(t) => t.cost(),
        #[cfg(feature = "aot-buffer")]
        Kind::Dynamic(Object::Bytes(b) | Object::Frozen(b)) => b.len(),
        _ => 0,
    }
}
