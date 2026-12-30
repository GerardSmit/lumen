//! Instances of host classes in the saved state of a runtime.

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::sync::{OnceLock, RwLock};

use lumen_common::image::saved::{read_data, write_data};
use lumen_common::image::wire::{Reader, Writer};
use lumen_common::native::{Data, NativeError, NativeResult};

/// A type of the host, such as a bound class, whose instances are saved with the scripts that hold them, and
/// made again where the state is loaded. [`register_stored`] tells about it in both processes.
pub trait Stored: 'static + Sized {
    /// What saved states call the type. No two have the same name.
    const NAME: &'static str;
    /// What [`Stored::restore`] makes an instance like this one of.
    fn store(&self) -> NativeResult<Data>;
    fn restore(data: Data) -> NativeResult<Self>;
}

/// How to save the instances of one type.
#[derive(Clone, Copy)]
pub struct StoredClass {
    pub name: &'static str,
    pub store: fn(&dyn Any) -> NativeResult<Data>,
    pub restore: fn(Data) -> NativeResult<Box<dyn Any>>,
}

fn classes() -> &'static RwLock<HashMap<TypeId, StoredClass>> {
    static CLASSES: OnceLock<RwLock<HashMap<TypeId, StoredClass>>> = OnceLock::new();
    CLASSES.get_or_init(Default::default)
}

/// Have the instances of `T` saved, in every language.
pub fn register_stored<T: Stored>() -> NativeResult<()> {
    let name = T::NAME;
    let mut classes = classes().write().unwrap_or_else(|e| e.into_inner());
    if classes.iter().any(|(id, class)| class.name == name && *id != TypeId::of::<T>()) {
        return Err(NativeError::value_error(format!("there is another stored type with the name {name}")));
    }
    let store = |instance: &dyn Any| instance.downcast_ref::<T>().expect("an instance of its type").store();
    let restore = |data| T::restore(data).map(|made| Box::new(made) as Box<dyn Any>);
    classes.insert(TypeId::of::<T>(), StoredClass { name, store, restore });
    Ok(())
}

/// How to save `instance`, if that is known.
pub fn stored_class_of(instance: &dyn Any) -> Option<StoredClass> {
    classes().read().unwrap_or_else(|e| e.into_inner()).get(&instance.type_id()).copied()
}

fn stored_class_named(name: &str) -> Option<StoredClass> {
    classes().read().unwrap_or_else(|e| e.into_inner()).values().find(|class| class.name == name).copied()
}

/// Write `instance` for [`read_stored`]. `None`: nothing was written, as its type is not [registered](register_stored).
pub fn write_stored(w: &mut Writer, instance: &dyn Any) -> Option<Result<(), String>> {
    let class = stored_class_of(instance)?;
    let data = (class.store)(instance).map_err(|e| e.message.to_string());
    Some(data.and_then(|data| {
        w.str(class.name);
        Ok(write_data(w, &data)?)
    }))
}

/// Make the instance again that [`write_stored`] wrote. With it goes what states call its type.
pub fn read_stored(r: &mut Reader<'_>) -> Result<(&'static str, Box<dyn Any>), String> {
    let name = r.str()?;
    let class = stored_class_named(name).ok_or_else(|| format!("the state has a {name}, which `register_stored` does not know"))?;
    let made = (class.restore)(read_data(r)?).map_err(|e| format!("cannot restore a {name}: {}", e.message))?;
    Ok((class.name, made))
}
