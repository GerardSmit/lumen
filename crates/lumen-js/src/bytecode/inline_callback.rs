//! The realm's `%Array%` constructor, recorded at realm setup so that code can recognize it.
use crate::interpreter::Interp;
use crate::value::Gc;

const ARRAY_KEY: &str = "%InlineCb.Array%";

/// Whether `f` is this realm's `Array` constructor.
#[cfg(feature = "jit")]
pub(crate) fn is_array_ctor(i: &Interp, f: &Gc) -> bool {
    i.extra_protos.get(ARRAY_KEY).is_some_and(|c| Gc::ptr_eq(c, f))
}

/// Record the realm's `%Array%` as installed (called once per realm by `builtins::install_array_rest`,
/// before any user code).
pub(crate) fn record_intrinsics(it: &mut Interp, ctor: &Gc) {
    it.extra_protos.insert(ARRAY_KEY, ctor.clone());
}
