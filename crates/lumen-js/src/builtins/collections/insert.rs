//! Owned collection insertion behind the native Map/Set insertion methods.
use super::canonicalize_map_key;
use crate::builtins::{
    arg,
    collection_data::{CollectionData, CollectionKind},
};
use crate::interpreter::Interp;
use crate::value::Gc;
use crate::value::Value;

fn data<'a>(
    i: &'a mut Interp,
    this: &Value,
    kind: CollectionKind,
) -> Option<&'a mut CollectionData> {
    let object = this.as_obj()?;
    i.map_data
        .get_mut(&(Gc::as_ptr(object) as usize))
        .filter(|data| data.kind() == kind)
}

pub(crate) fn map_set_owned(
    i: &mut Interp,
    this: &Value,
    key: Value,
    value: Value,
) -> Option<()> {
    let data = data(i, this, CollectionKind::Map)?;
    data.insert(key, value);
    Some(())
}

pub(crate) fn set_add_owned(i: &mut Interp, this: &Value, key: Value) -> Option<()> {
    let data = data(i, this, CollectionKind::Set)?;
    // Set iteration exposes either side of the pair. Both must contain canonical +0.
    let key = canonicalize_map_key(key);
    data.insert(key.clone(), key);
    Some(())
}

pub(super) fn map_set(i: &mut Interp, this: Value, args: &[Value]) -> Result<Value, Value> {
    map_set_owned(i, &this, arg(args, 0), arg(args, 1)).ok_or_else(|| super::incompatible(i))?;
    Ok(this)
}

pub(super) fn set_add(i: &mut Interp, this: Value, args: &[Value]) -> Result<Value, Value> {
    set_add_owned(i, &this, arg(args, 0)).ok_or_else(|| super::incompatible(i))?;
    Ok(this)
}
