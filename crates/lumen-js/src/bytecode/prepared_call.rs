//! Prepared calls: a builtin that invokes one JS callback many times (`Array.prototype.map`,
//! a `sort` comparator, `String.prototype.replace` with a function, reaction jobs, …) resolves
//! the callee once and reuses the resolved state for every invocation.
//!
//! [`Interp::call`] re-derives everything per call: the dispatch chain (proxy / realm / class
//! checks and hash lookups), a frame record from the pool, an `Rc` clone of the chunk and of the
//! closure environment, argument clones. A [`PreparedCall`] does that work in [`PreparedCall::new`]
//! and keeps its own slot / operand / handler buffers, so a call of a plain compiled function is
//! just the per-call engine bookkeeping (recursion depth, GC poll, the reflection frame, the
//! per-body flags), the arguments moved into the slots, and the body run on the shared loop (or
//! [`drive_vm`] for a chunk it does not translate).
//!
//! Only what can't change between calls is hoisted: the callee's identity and kind, its chunk,
//! environment and flags. Everything the ordinary path checks that CAN change mid-iteration (the
//! recursion limit, a second realm appearing, `f.arguments` reflection being switched on) is
//! re-checked per call, and anything unusual takes [`Interp::call`] with identical semantics.
use super::*;
use crate::interpreter::FnFrame;
use crate::value::{Callable, NativeFn};

/// A callee resolved for repeated calls with a fixed `this` (see the module docs).
pub(crate) struct PreparedCall {
    callee: Value,
    this: Value,
    kind: Kind,
}

enum Kind {
    /// Anything else: every call takes [`Interp::call`].
    Generic,
    /// The ordinary call counts entries and may install the chunk during
    /// this iteration. Resolve again only until it makes that decision.
    Pending,
    /// A plain native function (`Boolean`, `Number`, `Math.abs`, …).
    Native(NativeFn),
    /// A synchronous compiled user function without an activation environment, `arguments`
    /// object or rest parameter.
    Compiled(Box<Compiled>),
}

struct Compiled {
    chunk: Rc<Chunk>,
    #[cfg(feature = "compiler")]
    numeric: Option<lumen_vm::bytecode::NumericLeaf<shared::JsLang>>,
    env: Env,
    fn_ptr: usize,
    strict: bool,
    arrow: bool,
    slots: Vec<Value>,
    stack: Vec<Value>,
    handlers: Vec<Handler>,
}

impl PreparedCall {
    /// Resolve `callee` (any value: a non-callable one simply takes the generic path, which
    /// throws the ordinary TypeError at the first call).
    pub(crate) fn new(i: &mut Interp, callee: Value, this: Value) -> PreparedCall {
        let kind = resolve(i, &callee);
        PreparedCall { callee, this, kind }
    }

    /// Call the callee with the prepared `this`. The arguments are moved out of `args` (each is
    /// left `undefined`, or cloned when the call takes the generic path).
    #[inline]
    pub(crate) fn call(&mut self, i: &mut Interp, args: &mut [Value]) -> Result<Value, Abrupt> {
        match &mut self.kind {
            Kind::Compiled(c) if compiled_ok(i, c) => {
                #[cfg(feature = "compiler")]
                if let Some(result) = numeric_call(i, c, |leaf| leaf.eval(args)) {
                    return Ok(result);
                }
                call_compiled_prepared(i, c, &self.this, |s| {
                    for v in args.iter_mut() {
                        if !s.wants() {
                            break;
                        }
                        s.push(std::mem::take(v));
                    }
                })
            }
            Kind::Native(f) if i.depth < i.depth_limit && !i.multi_realm() => {
                let f = *f;
                call_native_prepared(i, f, &self.this, args)
            }
            Kind::Pending => {
                let result = i.call(self.callee.clone(), self.this.clone(), args)?;
                self.kind = resolve(i, &self.callee);
                Ok(result)
            }
            _ => i.call(self.callee.clone(), self.this.clone(), args),
        }
    }

    /// Hold a numeric plan only across a run without a poll or user code.
    /// The array walker must release borrowed storage before either one.
    #[cfg(feature = "compiler")]
    #[inline]
    pub(crate) fn numbers(&self, i: &Interp) -> Option<&lumen_vm::bytecode::NumericLeaf<shared::JsLang>> {
        let Kind::Compiled(c) = &self.kind else { return None };
        if !compiled_ok(i, c) {
            return None;
        }
        numeric_ready(i, c)
    }

    /// Compare borrowed values. Both ordinary and typed arrays use this
    /// call, retaining the usual coercions when the leaf declines.
    #[inline(always)]
    pub(crate) fn greater(&mut self, i: &mut Interp, a: &Value, b: &Value) -> Result<bool, Abrupt> {
        #[cfg(feature = "compiler")]
        if let (Value::Num(x), Value::Num(y)) = (a, b) {
            if let Some(leaf) = self.numbers(i) {
                if let Some(result) = leaf.eval_numbers(*x, *y) {
                    if i.try_leaf_tick() {
                        return is_positive(i, result);
                    }
                }
            }
        }
        self.greater_slow(i, a, b)
    }

    #[inline(never)]
    fn greater_slow(&mut self, i: &mut Interp, a: &Value, b: &Value) -> Result<bool, Abrupt> {
        let r = self.call(i, &mut [a.clone(), b.clone()])?;
        is_positive(i, r)
    }

    /// The `(value, index, object)` call of the Array iteration methods, with a thrown value as
    /// the error: `obj` is only cloned when the callee declares a third parameter.
    #[inline]
    pub(crate) fn call3(
        &mut self,
        i: &mut Interp,
        a: Value,
        b: Value,
        obj: &Value,
    ) -> Result<Value, Value> {
        self.array_call(i, a, b, None, obj)
    }

    /// Both ordinary and typed array reductions pass the index before
    /// the receiver. Only materialize those arguments if they are used.
    #[inline]
    pub(crate) fn reduce(
        &mut self,
        i: &mut Interp,
        acc: Value,
        v: Value,
        index: usize,
        obj: &Value,
    ) -> Result<Value, Value> {
        self.array_call(i, acc, v, Some(index), obj)
    }

    #[inline]
    fn array_call(
        &mut self,
        i: &mut Interp,
        a: Value,
        b: Value,
        index: Option<usize>,
        obj: &Value,
    ) -> Result<Value, Value> {
        let r = match &mut self.kind {
            Kind::Compiled(c) if compiled_ok(i, c) => {
                #[cfg(feature = "compiler")]
                if let Some(result) = numeric_call(i, c, |leaf| leaf.eval_pair(&a, &b)) {
                    return Ok(result);
                }
                call_compiled_prepared(i, c, &self.this, |s| {
                    s.push(a);
                    s.push(b);
                    if let Some(k) = index {
                        s.push(Value::Num(k as f64));
                    }
                    if s.wants() {
                        s.push(obj.clone());
                    }
                })
            }
            _ => match index {
                Some(k) => self.call(i, &mut [a, b, Value::Num(k as f64), obj.clone()]),
                None => self.call(i, &mut [a, b, obj.clone()]),
            },
        };
        r.map_err(thrown)
    }

    /// [`PreparedCall::call`] with an explicit `this` (the callee stays prepared).
    #[inline]
    pub(crate) fn call_with_this(
        &mut self,
        i: &mut Interp,
        this: Value,
        args: &mut [Value],
    ) -> Result<Value, Abrupt> {
        let saved = std::mem::replace(&mut self.this, this);
        let r = self.call(i, args);
        self.this = saved;
        r
    }

    /// Hand the buffers back to the engine's pool (optional: dropping is also fine).
    pub(crate) fn finish(self, i: &mut Interp) {
        if let Kind::Compiled(c) = self.kind {
            let Compiled { slots, stack, .. } = *c;
            if slots.capacity() != 0 {
                i.vm_pool.give(slots, stack);
            }
        }
    }
}

fn thrown(e: Abrupt) -> Value {
    match e {
        Abrupt::Throw(e) => e,
        _ => Value::Undefined,
    }
}

#[inline]
fn is_positive(i: &mut Interp, v: Value) -> Result<bool, Abrupt> {
    Ok(match v {
        Value::Num(n) => n > 0.0,
        Value::Bool(v) => v,
        other => i.to_number(&other)? > 0.0,
    })
}

fn resolve(i: &mut Interp, callee: &Value) -> Kind {
    let Value::Obj(o) = callee else {
        return Kind::Generic;
    };
    if matches!(i.tier, Tier::Interp) {
        return Kind::Generic;
    }
    let key = Gc::as_ptr(o) as usize;
    if !i.proxies.is_empty() && i.proxies.contains_key(&key) {
        return Kind::Generic;
    }
    let b = o.borrow();
    match &b.call {
        Callable::Native(f) => {
            // A realm's `eval` has its own dispatch (see `call_dispatch`).
            if i.eval_realm_fns.contains(&key) {
                return Kind::Generic;
            }
            Kind::Native(*f)
        }
        Callable::User(u) => {
            let f = &u.func;
            let chunk = match f.code.get() {
                Some(Some(chunk)) => chunk,
                None if cfg!(feature = "compiler") && !f.is_generator && !f.is_async => return Kind::Pending,
                _ => return Kind::Generic,
            };
            if f.is_generator
                || f.is_async
                || (!i.class_info.is_empty() && i.class_info.contains_key(&key))
                || u.env.borrow().under_with()
                || chunk.activation_layout.is_some()
                || chunk.arguments_slot.is_some()
                || chunk.rest_slot.is_some()
            {
                return Kind::Generic;
            }
            let (slots, stack) = i.vm_pool.take();
            Kind::Compiled(Box::new(Compiled {
                chunk: chunk.clone(),
                #[cfg(feature = "compiler")]
                numeric: shared_closure(chunk).and_then(|sc| shared::numeric_leaf(chunk, sc)),
                env: u.env.clone(),
                fn_ptr: key,
                strict: f.is_strict,
                arrow: f.is_arrow,
                slots,
                stack,
                handlers: Vec::new(),
            }))
        }
        _ => Kind::Generic,
    }
}

/// Only numeric operations with no user callbacks can elide the body frame.
/// The caller checks the depth limit. Fall through to the ordinary call for
/// a pending tail call, a GC poll or when a debugger or profiler needs a frame.
#[cfg(feature = "compiler")]
#[inline]
fn numeric_call(
    i: &mut Interp,
    c: &Compiled,
    eval: impl FnOnce(&lumen_vm::bytecode::NumericLeaf<shared::JsLang>) -> Option<Value>,
) -> Option<Value> {
    let value = eval(numeric_ready(i, c)?)?;
    i.try_leaf_tick().then_some(value)
}

#[cfg(feature = "compiler")]
#[inline]
fn numeric_ready<'a>(
    i: &Interp,
    c: &'a Compiled,
) -> Option<&'a lumen_vm::bytecode::NumericLeaf<shared::JsLang>> {
    let leaf = c.numeric.as_ref()?;
    if i.vm_shared.debug.attached() || i.cpu_prof.is_some() || i.pending_tail.is_some() {
        return None;
    }
    #[cfg(feature = "profiler")]
    if i.call_trace.is_some() {
        return None;
    }
    Some(leaf)
}

/// `Interp::call` → `call_compiled` → `enter_frame` / [`drive_vm`] / `leave_frame` for a
/// [`Kind::Compiled`] callee, in the same order, on the prepared buffers. `seed` writes the
/// parameter values (surplus ones are dropped).
#[inline]
fn call_compiled_prepared(
    i: &mut Interp,
    c: &mut Compiled,
    this: &Value,
    seed: impl FnOnce(&mut super::seed::Seed),
) -> Result<Value, Abrupt> {
    i.depth += 1;
    if let Err(e) = i.gc_check_amortized() {
        i.depth -= 1;
        return Err(e);
    }
    let chunk: &Chunk = &c.chunk;
    // call_dispatch: a plain call is never constructing, and clears new.target (an arrow
    // inherits it).
    let saved_ctor = std::mem::replace(&mut i.constructing, false);
    let saved_nt = if !c.arrow && !matches!(i.new_target, Value::Undefined) {
        Some(std::mem::replace(&mut i.new_target, Value::Undefined))
    } else {
        None
    };
    i.fn_frames.push(FnFrame {
        fn_ptr: c.fn_ptr,
        coro: i.cur_coro,
        caller_site: std::mem::replace(&mut i.cur_site, crate::interpreter::frames::NO_SITE),
        strict: c.strict,
        construct: false,
        extra: None,
    });
    #[cfg(feature = "profiler")]
    if i.call_trace.is_some() {
        i.trace_enter();
    }
    let this_val = if chunk.uses_this() {
        i.bind_compiled_this_flags(c.strict, chunk, this.clone(), false)
    } else {
        Value::Undefined
    };
    let saved_strict = std::mem::replace(&mut i.strict, c.strict);
    let saved_tco = std::mem::replace(&mut i.tco_ok, c.strict);
    let saved_field_init = i.in_field_init_code;
    let saved_agb = i.in_async_gen_body;
    if !c.arrow {
        i.in_field_init_code = false;
        i.in_async_gen_body = false;
    }
    // The shared loop runs the body; a chunk it cannot translate runs on the stack interpreter.
    #[cfg(feature = "compiler")]
    let shared = super::shared_closure(chunk);
    #[cfg(not(feature = "compiler"))]
    let shared: Option<()> = None;
    let r = match shared {
        #[cfg(feature = "compiler")]
        Some(sc) => super::shared::run_frame_seeded(i, chunk, sc, &c.env, this_val, seed).map(VmStep::Done),
        _ => {
            let slots = &mut c.slots;
            slots.clear();
            slots.reserve(chunk.n_slots);
            // SAFETY: the seed writes at most `min(n_params, n_slots)` values into the reserved
            // capacity, which then become the vector's first elements.
            unsafe {
                let n = super::seed::seed_raw(slots.as_mut_ptr(), chunk, seed);
                slots.set_len(n);
            }
            while slots.len() < chunk.n_slots {
                slots.push(Value::Undefined);
            }
            for &s in &chunk.var_force_resets {
                slots[s as usize] = Value::Undefined;
            }
            let r = drive_vm(
                i,
                chunk,
                &c.env,
                slots,
                &mut c.stack,
                &mut 0usize,
                &this_val,
                &mut c.handlers,
                None,
            );
            clear_values_fast(&mut c.slots);
            clear_values_fast(&mut c.stack);
            c.handlers.clear();
            drop_value_fast(this_val);
            r
        }
    };
    // leave_frame
    i.strict = saved_strict;
    i.tco_ok = saved_tco;
    i.in_field_init_code = saved_field_init;
    i.in_async_gen_body = saved_agb;
    #[cfg(feature = "profiler")]
    if i.call_trace.is_some() {
        i.trace_exit(i.fn_frames.len());
    }
    if let Some(f) = i.fn_frames.pop() {
        i.cur_site = f.caller_site;
    }
    i.constructing = saved_ctor;
    if let Some(nt) = saved_nt {
        drop_value_fast(std::mem::replace(&mut i.new_target, nt));
    }
    let r = match r {
        Ok(VmStep::Done(v)) => Ok(v),
        Ok(VmStep::Await(_)) => unreachable!("a synchronous bytecode function cannot await"),
        Err(e) => Err(e),
    };
    finish_call(i, r)
}

/// What can change between calls and send a [`Kind::Compiled`] call down the ordinary path:
/// the recursion limit, a second realm, `f.arguments` reflection being switched on (the
/// ordinary path records the arguments for it).
#[inline(always)]
fn compiled_ok(i: &Interp, c: &Compiled) -> bool {
    i.depth < i.depth_limit && !i.multi_realm() && !(c.chunk.reflect_args && reflect::enabled())
}

/// `Interp::call` → `call_dispatch` → `dispatch_native` for a [`Kind::Native`] callee.
#[inline(never)]
fn call_native_prepared(
    i: &mut Interp,
    f: NativeFn,
    this: &Value,
    args: &[Value],
) -> Result<Value, Abrupt> {
    i.depth += 1;
    if let Err(e) = i.gc_check_amortized() {
        i.depth -= 1;
        return Err(e);
    }
    let saved_ctor = std::mem::replace(&mut i.constructing, false);
    let saved_nt = std::mem::replace(&mut i.new_target, Value::Undefined);
    // The builtin-caller tag and frame record (see `Interp::dispatch_native`); the prepared
    // receiver outlives the call.
    let site = i.cur_site;
    let ctx = crate::interpreter::frames::NativeCtx {
        prev: i.native_top,
        site,
        construct: false,
        hidden: std::cell::Cell::new(false),
        id: f as usize,
        recv_kind: crate::interpreter::frames::recv_kind(this),
        this,
    };
    let mut scope = crate::interpreter::NativeFrameScope::enter(i, &ctx, site);
    let r = f(scope.interp(), this.clone(), args).map_err(Abrupt::Throw);
    drop(scope);
    i.constructing = saved_ctor;
    drop_value_fast(std::mem::replace(&mut i.new_target, saved_nt));
    finish_call(i, r)
}

/// `Interp::call`'s tail: run a pending proper tail call out of the callee, then give back the
/// recursion depth.
#[inline(always)]
fn finish_call(i: &mut Interp, mut r: Result<Value, Abrupt>) -> Result<Value, Abrupt> {
    while r.is_ok() {
        match i.pending_tail.take() {
            Some(bx) => {
                let (f, t, a) = *bx;
                if let Err(e) = i.gc_check_amortized() {
                    r = Err(e);
                    break;
                }
                // A strict tail caller: hidden from `fn.caller` (see `bytecode::tail_leave`).
                let site = i.cur_site;
                i.cur_site = site | crate::interpreter::frames::SITE_NATIVE;
                r = i.call_inner(f, t, &a);
                i.cur_site = site;
            }
            None => break,
        }
    }
    i.depth -= 1;
    r
}
