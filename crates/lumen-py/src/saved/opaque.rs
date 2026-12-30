//! Instances of types in Rust whose state is plain data, and what their hashes are made of.

use std::any::{Any, TypeId};

use lumen_bind::Methods;
use lumen_common::image::wire::{Reader, Writer};

use super::{Loader, Saver};
use crate::bind::{type_object, PyHost};
use crate::builtins::{
    alias, arraym, astm, collectionsm, contextvarsm, csvm, decimalm, descr, functoolsm, iom, itertools, jsonm, operatorm, randomm,
    sre, structm, threadm, typingm, zoneinfom,
};
use crate::object::*;
use crate::vm::Interp;
use crate::weak;

/// How the instances of one type are saved.
pub(crate) trait Kept: Methods<PyHost> + Sized + 'static {
    fn save(&self, s: &mut Saver<'_>, w: &mut Writer) -> Result<(), String>;
    fn load(l: &mut Loader<'_>, r: &mut Reader<'_>) -> Result<Self, String>;

    /// What the hash of one is made of.
    fn parts(&self) -> Vec<Value> {
        Vec::new()
    }
}

struct Class {
    id: TypeId,
    make: fn(&mut Interp) -> Obj,
    save: fn(&dyn Any, &mut Saver<'_>, &mut Writer) -> Result<(), String>,
    load: fn(&mut Loader<'_>, &mut Reader<'_>) -> Result<Box<dyn Any>, String>,
    parts: fn(&dyn Any) -> Vec<Value>,
}

fn class<T: Kept>() -> Class {
    Class {
        id: TypeId::of::<T>(),
        make: type_object::<T>,
        save: |any, s, w| match any.downcast_ref::<T>() {
            Some(value) => value.save(s, w),
            None => Err("it is of another type".into()),
        },
        load: |l, r| Ok(Box::new(T::load(l, r)?)),
        parts: |any| any.downcast_ref::<T>().map_or_else(Vec::new, Kept::parts),
    }
}

/// A state says which by the place here.
fn classes() -> [Class; 45] {
    [
        class::<weak::WeakRefData>(),
        class::<weak::ProxyData>(),
        class::<descr::ProxyOf>(),
        class::<collectionsm::Deque>(),
        class::<collectionsm::DequeIter>(),
        class::<collectionsm::DequeRevIter>(),
        class::<collectionsm::TupleGetter>(),
        class::<functoolsm::_functools::Partial>(),
        class::<functoolsm::_functools::KeyWrapper>(),
        class::<functoolsm::_functools::LruCache>(),
        class::<itertools::itertools::Count>(),
        class::<itertools::itertools::Repeat>(),
        class::<randomm::_random::Random>(),
        class::<sre::Pattern>(),
        class::<sre::Match>(),
        class::<sre::Template>(),
        class::<jsonm::_json::Scanner>(),
        class::<jsonm::_json::Encoder>(),
        class::<alias::AliasData>(),
        class::<alias::UnionData>(),
        class::<typingm::TypeVar>(),
        class::<typingm::ParamSpec>(),
        class::<typingm::TypeVarTuple>(),
        class::<typingm::TypeAliasType>(),
        class::<contextvarsm::_contextvars::ContextVar>(),
        class::<contextvarsm::_contextvars::Context>(),
        class::<contextvarsm::_contextvars::Token>(),
        class::<threadm::_thread::Lock>(),
        class::<threadm::_thread::RLock>(),
        class::<decimalm::PyDecimal>(),
        class::<decimalm::PyContext>(),
        class::<iom::stringio::StringIO>(),
        class::<iom::bytesio::BytesIO>(),
        class::<operatorm::_operator::AttrGetter>(),
        class::<operatorm::_operator::ItemGetter>(),
        class::<operatorm::_operator::MethodCaller>(),
        class::<astm::_ast::AST>(),
        class::<csvm::_csv::Dialect>(),
        class::<csvm::_csv::Reader>(),
        class::<csvm::_csv::Writer>(),
        class::<threadm::_thread::Local>(),
        class::<threadm::_thread::ThreadHandle>(),
        class::<structm::_struct::Struct>(),
        class::<arraym::array::Array>(),
        class::<zoneinfom::_zoneinfo::ZoneInfo>(),
    ]
}

/// Make the types that are only made on first use, so that states can name them.
pub(super) fn make_types(it: &mut Interp) {
    // The base of `ZoneInfo` is in `datetime`, which making it imports: it is made with its module only.
    let imports = TypeId::of::<zoneinfom::_zoneinfo::ZoneInfo>();
    for c in classes().iter().filter(|c| c.id != imports) {
        (c.make)(it);
    }
}

fn payload_type(o: &Obj) -> Option<TypeId> {
    match &o.kind {
        Kind::Opaque(c) => c.try_borrow().ok().map(|b| (**b).type_id()),
        _ => None,
    }
}

pub(super) fn is_kept(o: &Obj) -> bool {
    payload_type(o).is_some_and(|id| classes().iter().any(|c| c.id == id))
}

pub(super) fn save(payload: &dyn Any, s: &mut Saver<'_>, w: &mut Writer) -> Result<(), String> {
    let classes = classes();
    let at = classes.iter().position(|c| c.id == payload.type_id()).ok_or("it has no way to be saved")?;
    w.usize(at);
    (classes[at].save)(payload, s, w)
}

pub(super) fn load(l: &mut Loader<'_>, r: &mut Reader<'_>) -> Result<Box<dyn Any>, String> {
    let at = r.usize()?;
    let classes = classes();
    let class = classes.get(at).ok_or("an object of an unknown type")?;
    (class.make)(l.it);
    (class.load)(l, r)
}

/// What the hash of the opaque object `o` is made of.
pub(super) fn parts(o: &Obj) -> Vec<Value> {
    let Kind::Opaque(c) = &o.kind else { return Vec::new() };
    let Ok(payload) = c.try_borrow() else { return Vec::new() };
    let id = (**payload).type_id();
    classes().iter().find(|c| c.id == id).map_or_else(Vec::new, |c| (c.parts)(&**payload))
}

/// Whether taking the hash of `v` calls a `__hash__` of a script.
pub(super) fn has_script_hash(it: &Interp, v: &Value) -> bool {
    matches!(it.user_special(v, "__hash__"), Some(m) if !m.is_none() && !matches!(&m, Value::Obj(f) if matches!(f.kind, Kind::Native(_))))
}
