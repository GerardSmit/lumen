//! The modules of an engine in a saved state. Their bodies have run, so what is left of them is what they export and how
//! others import from them.

use std::collections::{BTreeMap, HashMap};
use std::hash::Hash;
use std::rc::Rc;

use super::{ImportOrigin, ModuleKey, ModuleRec};
use crate::interpreter::Interp;
use crate::saved::{Loader, Reader, Saver, Writer};

/// All modules of a state.
pub(crate) struct Modules(Vec<(ModuleKey, ModuleRec)>);

/// Why the modules of `i` cannot be saved.
pub(crate) fn unsaved(i: &Interp) -> Option<&'static str> {
    if i.module_recs.all_values().any(|module| !module.is_done()) {
        return Some("a module has not run to its end");
    }
    let deferred = !i.deferred_ns.is_empty() || i.deferred_ns_objs.all_values().next().is_some();
    (deferred || !i.module_source_objs.is_empty()).then_some("an engine that imported a module without running it cannot be saved")
}

pub(crate) fn save(s: &mut Saver<'_>, w: &mut Writer) {
    let i = s.i;
    let mut records: Vec<_> = i.module_recs.entries().collect();
    records.sort_by_key(|(key, _)| key);
    w.usize(records.len());
    for (key, module) in records {
        key.write(w);
        module.save(s, w);
    }
}

impl Modules {
    pub fn read(l: &mut Loader<'_>, r: &mut Reader<'_>) -> Result<Modules, String> {
        (0..r.count()?).map(|_| Ok((ModuleKey::read(r)?, ModuleRec::read(l, r)?))).collect::<Result<_, String>>().map(Modules)
    }

    /// Have `i` have these modules, and no others.
    pub fn give(self, i: &mut Interp) {
        let old = (i.module_recs.take(), i.modules.take());
        for (key, module) in self.0 {
            i.modules.insert(key.clone(), module.ns.clone());
            i.module_recs.insert(key, module);
        }
        drop(old);
    }
}

impl ModuleKey {
    fn write(&self, w: &mut Writer) {
        w.str(&self.url);
        w.bool(self.module_type.is_some());
        self.module_type.iter().for_each(|kind| w.str(kind));
    }

    fn read(r: &mut Reader<'_>) -> Result<ModuleKey, String> {
        let url = Rc::from(r.str()?);
        Ok(ModuleKey { url, module_type: if r.bool()? { Some(Rc::from(r.str()?)) } else { None } })
    }
}

fn keys(w: &mut Writer, keys: &[ModuleKey]) {
    w.usize(keys.len());
    keys.iter().for_each(|key| key.write(w));
}

fn read_keys(r: &mut Reader<'_>) -> Result<Vec<ModuleKey>, String> {
    (0..r.count()?).map(|_| ModuleKey::read(r)).collect()
}

/// `map` in the order of its keys, so that a state is the same each time.
fn map<K: Ord, V>(w: &mut Writer, map: &HashMap<K, V>, mut entry: impl FnMut(&mut Writer, &K, &V)) {
    w.usize(map.len());
    map.iter().collect::<BTreeMap<_, _>>().into_iter().for_each(|(key, value)| entry(w, key, value));
}

fn read_map<K: Eq + Hash, V>(r: &mut Reader<'_>, mut entry: impl FnMut(&mut Reader<'_>) -> Result<(K, V), String>) -> Result<HashMap<K, V>, String> {
    (0..r.count()?).map(|_| entry(r)).collect()
}

fn text(r: &mut Reader<'_>) -> Result<String, String> {
    Ok(r.str()?.to_owned())
}

impl ModuleRec {
    /// Whether nothing of its body has to run any more.
    fn is_done(&self) -> bool {
        self.evaluated && !self.evaluating && self.pending_async == 0 && (self.eval_error.is_some() || self.retired_eager_order.is_some())
    }

    fn save(&self, s: &mut Saver<'_>, w: &mut Writer) {
        for flag in [self.has_tla, self.linked, self.started] {
            w.bool(flag);
        }
        for order in [&self.retired_eager_named, &self.retired_eager_order] {
            w.bool(order.is_some());
            order.iter().for_each(|order| keys(w, order));
        }
        s.env(w, Some(&self.env));
        s.value(w, &self.ns);
        s.value(w, &self.meta);
        for v in [&self.eval_error, &self.top_promise] {
            s.some_value(w, v.as_ref());
        }
        for list in [&self.dep_keys, &self.stars, &self.deferred_deps] {
            keys(w, list);
        }
        map(w, &self.resolved, |w, from, to| {
            from.write(w);
            to.write(w);
        });
        map(w, &self.local_exports, |w, name, local| {
            w.str(name);
            w.str(local);
        });
        map(w, &self.imports, |w, name, origin| {
            w.str(name);
            let (kind, key, export) = match origin {
                ImportOrigin::Namespace(key) => (0, key, None),
                ImportOrigin::DeferNamespace(key) => (1, key, None),
                ImportOrigin::Named(key, export) => (2, key, Some(export)),
            };
            w.u8(kind);
            key.write(w);
            export.iter().for_each(|export| w.str(export));
        });
        map(w, &self.indirect, |w, name, (key, export)| {
            w.str(name);
            key.write(w);
            w.str(export);
        });
        map(w, &self.star_as, |w, name, key| {
            w.str(name);
            key.write(w);
        });
        w.bool(self.cycle_root.is_some());
        self.cycle_root.iter().for_each(|key| key.write(w));
    }

    fn read(l: &mut Loader<'_>, r: &mut Reader<'_>) -> Result<ModuleRec, String> {
        let [has_tla, linked, started] = [r.bool()?, r.bool()?, r.bool()?];
        let mut order = || if r.bool()? { read_keys(r).map(Some) } else { Ok(None) };
        let (retired_eager_named, retired_eager_order) = (order()?, order()?);
        let env = l.env(r)?.ok_or("a module without a scope")?;
        let (ns, meta) = (l.value(r)?, l.value(r)?);
        let (eval_error, top_promise) = (l.some_value(r)?, l.some_value(r)?);
        Ok(ModuleRec {
            body: Rc::new(Vec::new()),
            has_tla,
            retired_eager_named,
            retired_eager_order,
            src: None,
            env,
            ns,
            meta,
            dep_keys: read_keys(r)?,
            stars: read_keys(r)?,
            deferred_deps: read_keys(r)?,
            resolved: read_map(r, |r| Ok((ModuleKey::read(r)?, ModuleKey::read(r)?)))?,
            local_exports: read_map(r, |r| Ok((text(r)?, text(r)?)))?,
            imports: read_map(r, |r| {
                let (name, kind, key) = (text(r)?, r.u8()?, ModuleKey::read(r)?);
                let origin = match kind {
                    0 => ImportOrigin::Namespace(key),
                    1 => ImportOrigin::DeferNamespace(key),
                    2 => ImportOrigin::Named(key, text(r)?),
                    _ => return Err("an unknown kind of import".into()),
                };
                Ok((name, origin))
            })?,
            indirect: read_map(r, |r| Ok((text(r)?, (ModuleKey::read(r)?, text(r)?))))?,
            star_as: read_map(r, |r| Ok((text(r)?, ModuleKey::read(r)?)))?,
            linked,
            evaluated: true,
            evaluating: false,
            eval_error,
            top_promise,
            started,
            pending_async: 0,
            async_order: None,
            async_parents: Vec::new(),
            dfs_index: None,
            dfs_anc: 0,
            on_stack: false,
            cycle_root: if r.bool()? { Some(ModuleKey::read(r)?) } else { None },
        })
    }
}
