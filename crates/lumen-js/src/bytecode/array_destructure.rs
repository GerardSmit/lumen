//! The array iteration intrinsics that the engine remembers per realm.
use crate::{
    interpreter::Interp,
    value::{Gc, Value},
};

// extra_protos is already rooted, saved and restored with the active realm. These
// private entries retain original method identities even after JS replaces properties.
const VALUES: &str = "%DestructureArrayValuesIntrinsic%";
const NEXT: &str = "%DestructureArrayNextIntrinsic%";

pub(super) fn original_next(i: &Interp) -> Option<&Gc> {
    i.extra_protos.get(NEXT)
}

pub(crate) fn remember_next(i: &mut Interp, proto: &Gc) {
    if let Some(Value::Obj(next)) = proto.borrow().props.get("next").map(|p| p.value()) {
        i.extra_protos.insert(NEXT, next);
    }
}

/// Realm initialization only; disabled realms never enter the scalar replacement.
pub(crate) fn remember_values(i: &mut Interp, values: &Value) {
    if std::env::var_os("LUMEN_NO_ARRAY_DESTRUCTURE").is_none() {
        if let Value::Obj(values) = values {
            i.extra_protos.insert(VALUES, values.clone());
        }
    }
}
