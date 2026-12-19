//! Realm-time selection of the Array Iterator step elision.
use crate::interpreter::Interp;

const ENABLED_NEXT: &str = "%ArrayIteratorStepIntrinsic%";

/// Independent realm-time selection; Array destructuring may be disabled separately.
pub(crate) fn install(i: &mut Interp) {
    if std::env::var_os("LUMEN_NO_ARRAY_ITERATOR_STEP").is_none() {
        if let Some(next) = super::array_destructure::original_next(i).cloned() {
            i.extra_protos.insert(ENABLED_NEXT, next);
        }
    }
}
