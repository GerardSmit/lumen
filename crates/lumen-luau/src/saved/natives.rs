//! Functions in Rust in a saved state: only what they are called, as the runtime that loads it has them.

use lumen_bind::Host;
use lumen_common::fasthash::FastMap;

use crate::bind::Luau;
use crate::obj::{entry_of, BoundFn, NativeFunc, ObjKind};
use crate::runtime::Runtime;
use crate::stdlib::{base, coroutine, lua, string, utf8};

use super::{Reader, Writer};

/// The functions that a state refers to, by path and name.
#[derive(Default)]
pub(super) struct Written {
    ids: FastMap<(&'static str, &'static str), usize>,
    all: Vec<NativeFunc>,
}

impl Written {
    /// The number of `f`.
    pub fn id(&mut self, f: &NativeFunc) -> Result<usize, String> {
        let new = self.all.len();
        let id = *self.ids.entry((f.path, f.name)).or_insert(new);
        if id == new {
            self.all.push(bare(f));
        } else if f.path.is_empty() && self.all[id].f as usize != f.f as usize {
            return Err(ambiguous(f.name));
        }
        Ok(id)
    }

    pub fn write(&self, w: &mut Writer) {
        w.usize(self.all.len());
        for f in &self.all {
            w.str(f.path);
            w.str(f.name);
        }
    }

    pub fn into_all(self) -> Vec<NativeFunc> {
        self.all
    }
}

fn bare(f: &NativeFunc) -> NativeFunc {
    f.with(Vec::new())
}

/// The functions that a runtime had whenever it saved or loaded a state, without values of their own: scripts can
/// drop one that a state refers to.
#[derive(Default)]
pub(crate) struct Known {
    by_path: FastMap<&'static str, NativeFunc>,
    /// Those without a path, and whether there are several with the name.
    by_name: FastMap<&'static str, (NativeFunc, bool)>,
}

impl Known {
    fn add(&mut self, f: &NativeFunc) {
        if !f.path.is_empty() {
            self.by_path.entry(f.path).or_insert_with(|| bare(f));
            return;
        }
        let (known, several) = self.by_name.entry(f.name).or_insert_with(|| (bare(f), false));
        *several |= known.f as usize != f.f as usize;
    }

    pub fn add_all(&mut self, all: &[NativeFunc]) {
        all.iter().for_each(|f| self.add(f));
    }
}

impl Runtime {
    /// Add the functions that are there to those that were.
    pub(super) fn know_natives(&mut self) {
        let natives = &mut self.natives;
        self.heap.heap.for_each_live_gc(|object| {
            if let Ok(ObjKind::Native(f)) = object.try_borrow().as_ref().map(|object| &object.kind) {
                natives.add(f);
            }
        });
        natives.add_all(&made_later());
    }
}

fn ambiguous(name: &str) -> String {
    format!("the host has several functions named '{name}', which only `new_entry` or `set_permanent` tells apart")
}

/// The functions that a state refers to, as `rt` has them. They have no values of their own yet.
pub(super) fn read(rt: &Runtime, r: &mut Reader<'_>) -> Result<Vec<NativeFunc>, String> {
    let Known { by_path, by_name } = &rt.natives;
    let mut all = Vec::new();
    for _ in 0..r.count()? {
        let (path, name) = (r.str()?, r.str()?);
        let found = match path {
            "" => match by_name.get(name) {
                Some((_, true)) => return Err(ambiguous(name)),
                found => found.map(|(f, _)| f),
            },
            path => by_path.get(path),
        };
        let mut f = bare(found.ok_or_else(|| format!("the state needs the function '{name}', which this runtime does not have"))?);
        if f.name != name {
            f.name = lumen_common::static_str::intern(name);
        }
        all.push(f);
    }
    Ok(all)
}

/// The functions of the library that scripts make, so that a new runtime may not have one yet.
fn made_later() -> Vec<NativeFunc> {
    let plain = |f: BoundFn| NativeFunc::plain("", f, Vec::new());
    let steps = |f: BoundFn| NativeFunc { steps: true, ..NativeFunc::plain("", f, Vec::new()) };
    let mut all = vec![
        plain(Luau::entry::<coroutine::wrapped::Op>()),
        plain(entry_of!(string::gmatch_step)),
        plain(entry_of!(utf8::codes_step)),
        plain(entry_of!(crate::bind::iter_step)),
        plain(entry_of!(crate::lang::namecall_bound)),
        plain(Luau::entry::<base::inext::Op>()),
        plain(Luau::entry::<lua::inext_plain::Op>()),
        steps(Luau::entry::<lua::inext_index::Op>()),
        plain(Luau::entry::<crate::yieldable::step::Op>()),
        plain(Luau::entry::<crate::yieldable::yield_::Op>()),
        steps(entry_of!(crate::class::construct_object)),
        steps(entry_of!(crate::class::default_create_object)),
    ];
    all.extend(crate::lang::built_in_natives().map(plain));
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_function_of_the_library_has_a_path() {
        for lua in [false, true] {
            let mut rt = Runtime::new();
            if lua {
                rt.open_lua();
            }
            let mut paths: FastMap<&str, usize> = FastMap::default();
            rt.heap.heap.for_each_live_gc(|object| {
                if let ObjKind::Native(f) = &object.borrow().kind {
                    assert!(!f.path.is_empty(), "{}", f.name);
                    assert_eq!(*paths.entry(f.path).or_insert(f.f as usize), f.f as usize, "{}", f.path);
                }
            });
            assert!(paths.len() > 100);
        }
    }
}
