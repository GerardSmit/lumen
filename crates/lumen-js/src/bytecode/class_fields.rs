//! Class construction on functions that Lumen IR wrote: class constructor bodies run as VM frames
//! ([`run_class_body`]) instead of through `run_constructor_on` -> `call_user` -> `call_user_inner`.
//! Constructs ([`construct_class`]) and `super(...)` reaching a class parent ([`run_class_ctor_on`])
//! run the body on a fresh frame.
#[cfg(feature = "compiler")]
use crate::interpreter::{Abrupt, Interp};
#[cfg(feature = "compiler")]
use crate::value::Callable;
use crate::value::{Gc, Value};

/// A compiled class constructor that may run as a VM frame, and whether its class is derived
/// (a derived construct runs only a derived-mode chunk and a base one only a plain chunk, see
/// `Interp::call_user_inner`); `allow_derived` admits derived classes at all. The instance
/// fields are the caller's job.
#[inline]

#[cfg(feature = "compiler")]
fn class_ctor(
    i: &Interp,
    callee: &Value,
    allow_derived: bool,
) -> Option<(super::InlineCallee, bool)> {
    let Value::Obj(o) = callee else {
        return None;
    };
    if i.class_info.is_empty() {
        return None;
    }
    let key = Gc::as_ptr(o) as usize;
    let derived = i.class_info.get(&key)?.derived;
    if derived && !allow_derived {
        return None;
    }
    let b = o.borrow();
    let Callable::User(u) = &b.call else {
        return None;
    };
    let f = &u.func;
    let Some(Some(chunk)) = f.code.get() else {
        return None;
    };
    if chunk.is_derived() != derived
        || f.is_arrow
        || f.is_method
        || f.is_generator
        || f.is_async
        || i.depth >= i.depth_limit
        || matches!(i.tier, super::Tier::Interp)
        || i.multi_realm()
        || (!i.proxies.is_empty() && i.proxies.contains_key(&key))
        || u.env.borrow().under_with()
        || u.body.is_none()
    {
        return None;
    }
    let ic = super::InlineCallee {
        chunk: chunk.clone(),
        env: u.env.clone(),
        strict: f.is_strict,
        arrow: false,
        body: super::shared::FnBody::Of(o.clone()),
    };
    Some((ic, derived))
}

/// A user function's own `prototype` value. Every user function's `prototype` is a
/// non-configurable own data property (never an accessor), so for a non-proxy object this is
/// exactly `Get(F, "prototype")` — without the generic lookup. `None`: no such own property.
#[inline]
pub(super) fn own_prototype(o: &Gc) -> Option<Value> {
    let b = o.borrow();
    let p = b.props.entry_at(b.props.prototype_slot()? as usize)?;
    if p.accessor() {
        return None;
    }
    Some(p.value())
}

/// Run class constructor `ctor`'s compiled body on `inst` as a VM frame, with the active
/// new.target `new_target` (`run_constructor_on`'s user arm → `call_user` → `call_user_inner`,
/// net): `super(…)` is legal exactly in a derived body. Returns the body's completion value (a
/// derived body's is already the [[Construct]] result).

#[cfg(feature = "compiler")]
fn run_class_body(
    i: &mut Interp,
    ctor: &Value,
    inst: Gc,
    args: &[Value],
    ic: super::InlineCallee,
    new_target: Value,
    derived: bool,
) -> Result<Value, Abrupt> {
    let saved_super = std::mem::replace(&mut i.super_call_ok, derived);
    let r = super::run_frame_one(i, ctor.clone(), Value::Undefined, args, ic, Some((inst, new_target)));
    i.super_call_ok = saved_super;
    r
}

/// `construct_dispatch`'s shortcut for `new C(…)` / `Reflect.construct(C, …, nt)` of a class
/// `C` with a compiled constructor and a non-proxy user-function new.target:
/// OrdinaryCreateFromConstructor, a base class's instance fields, then the body as a VM frame
/// with the [[Construct]] return rule. `None`: not eligible (nothing was done).

#[cfg(feature = "compiler")]
pub(crate) fn construct_class(
    i: &mut Interp,
    callee: &Value,
    new_target: &Value,
    args: &[Value],
) -> Option<Result<Value, Abrupt>> {
    let (Value::Obj(c), Value::Obj(nt)) = (callee, new_target) else {
        return None;
    };
    if let Err(e) = super::shared::ensure_written(i, callee) {
        return Some(Err(e));
    }
    let (ic, derived) = class_ctor(i, callee, true)?;
    let proto = if derived {
        None
    } else {
        let proto = if Gc::ptr_eq(c, nt) {
            own_prototype(c)?
        } else {
            if (!i.proxies.is_empty() && i.proxies.contains_key(&(Gc::as_ptr(nt) as usize)))
                || !matches!(nt.borrow().call, Callable::User(_))
            {
                return None;
            }
            own_prototype(nt)?
        };
        Some(match proto {
            Value::Obj(p) => p,
            // (Single realm: GetFunctionRealm is the current one.)
            _ => i.object_proto.clone(),
        })
    };
    let capacity = if derived {
        0
    } else {
        i.learned_construct_capacity(c)
    };
    let inst = crate::value::Object::new_with_capacity(proto, capacity);
    let this = Value::Obj(inst.clone());
    if !derived {
        if let Err(e) = i.init_instance_fields(callee, &this) {
            return Some(Err(e));
        }
    }
    let r = run_class_body(
        i,
        callee,
        inst.clone(),
        args,
        ic,
        new_target.clone(),
        derived,
    );
    Some(r.map(|v| {
        let observed = if derived {
            v.as_obj().unwrap_or(&inst)
        } else {
            &inst
        };
        i.observe_construct_capacity(c, observed);
        match v {
            Value::Obj(_) => v,
            _ => this,
        }
    }))
}

/// `run_constructor_on`'s shortcut (a `super(…)` reaching a class parent) for a class with a
/// compiled constructor running on the existing object `this`, with the pending new.target:
/// a base class's fields, then the body as a VM frame. Returns the body's completion value.
/// `None`: not eligible (nothing was done).

#[cfg(feature = "compiler")]
pub(crate) fn run_class_ctor_on(
    i: &mut Interp,
    ctor: &Value,
    this: &Value,
    args: &[Value],
) -> Option<Result<Value, Abrupt>> {
    let Value::Obj(inst) = this else {
        return None;
    };
    if let Err(e) = super::shared::ensure_written(i, ctor) {
        return Some(Err(e));
    }
    let (ic, derived) = class_ctor(i, ctor, true)?;
    // Taken before the fields run: a construct inside an initializer must not consume it.
    let nt = std::mem::take(&mut i.pending_new_target);
    if !derived {
        if let Err(e) = i.init_instance_fields(ctor, this) {
            return Some(Err(e));
        }
    }
    Some(run_class_body(i, ctor, inst.clone(), args, ic, nt, derived))
}
