//! Prepared calls: a builtin that invokes one JS callback many times (`Array.prototype.map`,
//! a `sort` comparator, `String.prototype.replace` with a function, reaction jobs, …) resolves
//! the callee once and reuses the resolved state for every invocation.
//!
//! [`Interp::call`] re-derives everything per call: the dispatch chain (proxy / realm / class
//! checks and hash lookups). A [`PreparedCall`] does that work in [`PreparedCall::new`]: a plain
//! native function is called with just the per-call engine bookkeeping, and any other callee
//! takes [`Interp::call`].
//!
//! Only what can't change between calls is hoisted: the callee's identity and kind. Everything the
//! ordinary path checks that CAN change mid-iteration (the recursion limit, a second realm
//! appearing) is re-checked per call, and anything unusual takes [`Interp::call`] with identical
//! semantics.
use super::*;
use crate::value::{Callable, NativeFn};

/// A callee resolved for repeated calls with a fixed `this` (see the module docs).
pub(crate) struct PreparedCall {
    callee: Value,
    this: Value,
    kind: Kind,
    /// The loop that calls may go on in one of the bytecode ([`super::walk`]).
    #[cfg(feature = "compiler")]
    walks: bool,
    #[cfg(feature = "compiler")]
    walk: Option<Walk>,
}

/// A walk that calls go on in.
#[cfg(feature = "compiler")]
struct Walk {
    op: super::walk::Walk,
    function: Value,
    /// It is for any array.
    general: bool,
}

enum Kind {
    /// Anything else: every call takes [`Interp::call`].
    Generic,
    /// The ordinary call counts entries and may compile the function during this iteration.
    /// Resolve again only until it makes that decision.
    Pending,
    /// A plain native function (`Boolean`, `Number`, `Math.abs`, …).
    Native(NativeFn),
    /// A function that Lumen IR wrote, which runs as a direct call of the bytecode does.
    #[cfg(feature = "compiler")]
    Direct,
}

impl PreparedCall {
    /// Resolve `callee` (any value: a non-callable one simply takes the generic path, which
    /// throws the ordinary TypeError at the first call).
    pub(crate) fn new(i: &mut Interp, callee: Value, this: Value) -> PreparedCall {
        let kind = resolve(i, &callee);
        PreparedCall {
            #[cfg(feature = "compiler")]
            walks: matches!(kind, Kind::Direct | Kind::Pending) && matches!(this, Value::Undefined),
            #[cfg(feature = "compiler")]
            walk: None,
            callee,
            this,
            kind,
        }
    }

    /// Whether the `left` calls to come of the loop `op` over `o` are for [`PreparedCall::walk`].
    #[cfg(feature = "compiler")]
    #[inline]
    pub(crate) fn walks(&mut self, i: &mut Interp, op: super::walk::Walk, o: Option<&Gc>, left: u64) -> bool {
        self.walks && left > 1 && matches!(self.kind, Kind::Direct) && self.find_walk(i, op, o, left)
    }

    #[cfg(feature = "compiler")]
    fn find_walk(&mut self, i: &mut Interp, op: super::walk::Walk, o: Option<&Gc>, left: u64) -> bool {
        match super::walk::of(i, op, &self.callee, o, left) {
            Ok((function, general)) => {
                self.walk = Some(Walk { op, function, general });
                true
            }
            Err(why) => {
                self.walks = matches!(why, super::walk::No::NotYet);
                false
            }
        }
    }

    /// Run the rest of the loop [`PreparedCall::walks`] found: the elements of `obj` but for the `from` first in its
    /// order,
    /// with what the method built so far and what else the loop takes.
    #[cfg(feature = "compiler")]
    pub(crate) fn walk(&mut self, i: &mut Interp, obj: &Value, from: u64, len: u64, built: Value, more: Value) -> Result<Value, Value> {
        let Some(Walk { op, function: walk, general }) = self.walk.take() else { return Ok(built) };
        i.vm_shared.callbacks = i.vm_shared.callbacks.wrapping_add(1);
        let n = |k: u64| Value::Num(k as f64);
        let from = if op.backwards() { len - from } else { from };
        let mut args = op.args(self.callee.clone(), obj.clone(), [n(len), n(from)], built, more);
        if i.depth >= i.depth_limit {
            return i.call(walk, Value::Undefined, &args).map_err(thrown);
        }
        let r = shared::call_direct(i, &walk, &Value::Undefined, &mut args).map_err(thrown);
        i.vm_shared.walked = general.then(|| (walk, self.callee.clone()));
        r
    }

    /// Call the callee with the prepared `this`. It takes the arguments, or clones them when the call
    /// takes the generic path.
    #[inline]
    pub(crate) fn call(&mut self, i: &mut Interp, args: &mut [Value]) -> Result<Value, Abrupt> {
        #[cfg(feature = "compiler")]
        {
            i.vm_shared.callbacks = i.vm_shared.callbacks.wrapping_add(1);
        }
        match &mut self.kind {
            Kind::Native(f) if i.depth < i.depth_limit && !i.multi_realm() => {
                let f = *f;
                call_native_prepared(i, f, &self.this, args)
            }
            #[cfg(feature = "compiler")]
            Kind::Direct if i.depth < i.depth_limit && !i.multi_realm() => {
                shared::call_direct(i, &self.callee, &self.this, args)
            }
            Kind::Pending => {
                let result = i.call(self.callee.clone(), self.this.clone(), args)?;
                self.kind = resolve(i, &self.callee);
                Ok(result)
            }
            _ => i.call(self.callee.clone(), self.this.clone(), args),
        }
    }

    /// Compare borrowed values (the ordinary and typed arrays' sort comparator).
    #[inline(always)]
    pub(crate) fn less(&mut self, i: &mut Interp, a: &Value, b: &Value) -> Result<bool, Abrupt> {
        let r = self.call(i, &mut [a.clone(), b.clone()])?;
        is_negative(i, r)
    }

    /// The `(value, index, object)` call of the Array iteration methods, with a thrown value as
    /// the error.
    #[inline]
    pub(crate) fn call3(
        &mut self,
        i: &mut Interp,
        a: Value,
        b: Value,
        obj: &Value,
    ) -> Result<Value, Value> {
        self.call(i, &mut [a, b, obj.clone()]).map_err(thrown)
    }

    /// Both ordinary and typed array reductions pass the index before the receiver.
    #[inline]
    pub(crate) fn reduce(
        &mut self,
        i: &mut Interp,
        acc: Value,
        v: Value,
        index: u64,
        obj: &Value,
    ) -> Result<Value, Value> {
        self.call(i, &mut [acc, v, Value::Num(index as f64), obj.clone()]).map_err(thrown)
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

    /// Release the prepared state (optional: dropping is also fine).
    pub(crate) fn finish(self, _: &mut Interp) {}
}

fn thrown(e: Abrupt) -> Value {
    match e {
        Abrupt::Throw(e) => e,
        _ => Value::Undefined,
    }
}

#[inline]
fn is_negative(i: &mut Interp, v: Value) -> Result<bool, Abrupt> {
    Ok(match v {
        Value::Num(n) => n < 0.0,
        Value::Bool(_) => false,
        other => i.to_number(&other)? < 0.0,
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
    // The call itself reports why it cannot be written.
    #[cfg(feature = "compiler")]
    if shared::ensure_written(i, callee).is_err() {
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
            #[cfg(feature = "compiler")]
            if u.body.is_some() || matches!(f.code.get(), Some(Some(_))) {
                return if shared::direct_closure(o).is_some() { Kind::Direct } else { Kind::Generic };
            }
            if cfg!(feature = "compiler") && f.code.get().is_none() && !f.is_generator && !f.is_async {
                return Kind::Pending;
            }
            Kind::Generic
        }
        _ => Kind::Generic,
    }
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
        frames: i.fn_frames.len(),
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
