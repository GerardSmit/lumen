//! Base-class views of type-erased instances. A host that stores an instance as `dyn Any`
//! (Python, Luau) borrows a subclass instance as its base class through the subclass's
//! [`Class::view`]; the subclass registers its view functions when its class object is built
//! (`#[class(extends = ..)]` does this in [`crate::Inheritance::base_class`]).

use crate::host::Class;
use core::any::{Any, TypeId};
#[cfg(feature = "std")]
use std::collections::HashMap;
#[cfg(feature = "std")]
use std::sync::{OnceLock, RwLock};

type ViewRef = fn(&dyn Any, TypeId) -> Option<&dyn Any>;
type ViewMut = fn(&mut dyn Any, TypeId) -> Option<&mut dyn Any>;

#[cfg(feature = "std")]
fn registry() -> &'static RwLock<HashMap<TypeId, (ViewRef, ViewMut)>> {
    static R: OnceLock<RwLock<HashMap<TypeId, (ViewRef, ViewMut)>>> = OnceLock::new();
    R.get_or_init(Default::default)
}

#[cfg(feature = "std")]
fn is_registered(id: &TypeId) -> bool {
    registry().read().unwrap().contains_key(id)
}

#[cfg(feature = "std")]
fn insert(id: TypeId, r: ViewRef, m: ViewMut) {
    registry().write().unwrap().insert(id, (r, m));
}

#[cfg(feature = "std")]
fn lookup(id: &TypeId) -> Option<(ViewRef, ViewMut)> {
    registry().read().unwrap().get(id).copied()
}

#[cfg(not(feature = "std"))]
struct Registry(core::cell::UnsafeCell<alloc::vec::Vec<(TypeId, ViewRef, ViewMut)>>);

// SAFETY: no_std hosts run bindings on one thread, so the registry is never accessed concurrently.
#[cfg(not(feature = "std"))]
unsafe impl Sync for Registry {}

#[cfg(not(feature = "std"))]
static REGISTRY: Registry = Registry(core::cell::UnsafeCell::new(alloc::vec::Vec::new()));

#[cfg(not(feature = "std"))]
fn entries() -> &'static mut alloc::vec::Vec<(TypeId, ViewRef, ViewMut)> {
    // SAFETY: single-threaded (see `Registry`); callers do not hold the reference across calls.
    unsafe { &mut *REGISTRY.0.get() }
}

#[cfg(not(feature = "std"))]
fn is_registered(id: &TypeId) -> bool {
    entries().iter().any(|e| e.0 == *id)
}

#[cfg(not(feature = "std"))]
fn insert(id: TypeId, r: ViewRef, m: ViewMut) {
    entries().push((id, r, m));
}

#[cfg(not(feature = "std"))]
fn lookup(id: &TypeId) -> Option<(ViewRef, ViewMut)> {
    entries().iter().find(|e| e.0 == *id).map(|e| (e.1, e.2))
}

/// Make instances of `T` viewable as their base classes through [`class_view`].
pub fn register_class<T: Class>() {
    let id = TypeId::of::<T>();
    if is_registered(&id) {
        return;
    }
    insert(
        id,
        |a, ty| a.downcast_ref::<T>().and_then(|t| t.view(ty)),
        |a, ty| a.downcast_mut::<T>().and_then(|t| t.view_mut(ty)),
    );
}

/// `data` (an instance of any registered class) as class `T`: itself, or the base-class part
/// of a subclass instance.
pub fn class_view<T: Class>(data: &dyn Any) -> Option<&T> {
    if let Some(t) = data.downcast_ref::<T>() {
        return Some(t);
    }
    let f = lookup(&(*data).type_id())?.0;
    f(data, TypeId::of::<T>())?.downcast_ref::<T>()
}

/// [`class_view`], exclusively.
pub fn class_view_mut<T: Class>(data: &mut dyn Any) -> Option<&mut T> {
    if data.is::<T>() {
        return data.downcast_mut::<T>();
    }
    let f = lookup(&(*data).type_id())?.1;
    f(data, TypeId::of::<T>())?.downcast_mut::<T>()
}
