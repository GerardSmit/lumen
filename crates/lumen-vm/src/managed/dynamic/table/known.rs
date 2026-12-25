//! What a read of a field found, kept for the place in the program that reads it: a field that an object lacks,
//! what its prototypes hold, and the fields of tables without a shape. Compiled code finds the own fields of
//! shapes itself and asks for all others.
use super::access::{watch_table, Want};
use super::*;

/// How many kinds of receivers a place keeps an answer for.
const WAYS: usize = 4;
/// A place that kept this many answers meets too many kinds of receivers to keep any more.
const MOST: u32 = 64;

/// Which receivers an answer is for.
enum For {
    /// All tables of the shape with the prototype, while no watched table changed since the count was this.
    Shape { shape: Rc<Shape>, proto: Value, changes: u32 },
    /// The table with this version.
    Version(u32),
}

#[derive(Clone)]
pub(super) enum Found { Nothing, Plain(Value), Getter(Value) }

#[derive(Default)]
pub(in crate::managed::dynamic) struct Known { ways: Vec<(For, Found)>, kept: u32 }

impl Context {
    /// What the place `site` keeps for `on`.
    pub(super) fn t_known(&self, site: usize, on: &Value) -> Option<Found> {
        let sites = self.state().reads.borrow();
        let known = sites.get(site).filter(|k| !k.ways.is_empty())?;
        on.read_table(|t| {
            let same = |to: &For| match to {
                For::Shape { shape, proto, changes } => t.shaped_alone() && t.kind == abi::OBJECT
                    && t.direct.shape == Rc::as_ptr(shape) as usize as u64 && t.proto.handle() == proto.handle()
                    && t.proto.tag() == proto.tag() && *changes == table::changes(),
                #[cfg(target_pointer_width = "64")]
                For::Version(version) => t.direct.own_native == *version,
                #[cfg(not(target_pointer_width = "64"))]
                For::Version(_) => false,
            };
            known.ways.iter().find(|(to, _)| same(to)).map(|(_, found)| found.clone())
        })?
    }

    /// The value of `on.name` where [`Context::t_known`] found it.
    pub(super) fn t_answer(&self, on: &Value, found: Found) -> Res<Value> {
        match found {
            Found::Nothing => Ok(Value::NIL),
            Found::Plain(v) => Ok(v),
            Found::Getter(get) => match self.direct_getter(&get, on) {
                Some(done) => done,
                None => self.t_call_getter(on, &get),
            },
        }
    }

    /// Keep what a read of `on.name` finds for the place `site`, unless that can change unseen.
    pub(super) fn t_keep_read(&self, site: usize, on: &Value, name: &Value) {
        let rules = self.rules();
        if !rules.has(Rules::PROTOTYPE_FIELD) || !rules.has(Rules::FIELDS_ARE_KEYS) || rules.has(Rules::FIELD_ROLES)
            || rules.has(Rules::MISSING_THROWS) || self.state().module.hooks[Hook::Absent as usize] != abi::NONE { return; }
        if self.state().reads.borrow().get(site).is_some_and(|k| k.kept >= MOST) { return; }
        if let Some((to, found)) = self.t_lasting(on, name) { self.t_keep(site, to, found); }
    }

    fn t_keep(&self, site: usize, to: For, found: Found) {
        let mut sites = self.state().reads.borrow_mut();
        if sites.len() <= site {
            let more = site + 1 - sites.len();
            if sites.try_reserve(more).is_err() { return; }
            sites.resize_with(site + 1, Known::default);
        }
        let known = &mut sites[site];
        known.kept += 1;
        let old = if known.ways.len() < WAYS {
            if known.ways.try_reserve(1).is_err() { return; }
            known.ways.push((to, found));
            None
        } else {
            let at = known.kept as usize % WAYS;
            Some(core::mem::replace(&mut known.ways[at], (to, found)))
        };
        // What goes can be the last to hold a value, whose release runs code.
        drop(sites);
        drop(old);
    }

    fn t_lasting(&self, on: &Value, name: &Value) -> Option<(For, Found)> {
        let hash = self.name_hint(name)?.1.hash;
        let own = self.t_own_prop(on, name, hash);
        let kind = on.table_kind()?;
        if kind != abi::OBJECT {
            #[cfg(target_pointer_width = "64")]
            if let (abi::MAP, Some(Prop::Plain(v))) = (kind, own) {
                if v.tag() == abi::HOLE { return None; }
                return Some((For::Version(self.native_version(on, false)?), Found::Plain(v)));
            }
            return None;
        }
        if own.is_some() || self.unboxed(on).is_some() || self.hook(on, Hook::GetMissing).is_some() { return None; }
        let (shape, proto) = on.read_table(|t| {
            let plain = t.shaped_alone() && t.linear.is_empty() && t.keys.is_nil();
            plain.then(|| Some((t.fixed.as_ref()?.shape.share(), t.proto.clone()))).flatten()
        }).flatten()?;
        let found = match self.t_walk_from(on, |c| Ok(self.t_own_prop(c, name, hash))).ok()? {
            Some(Prop::Getset(g)) if g.get.is_nil() => Found::Nothing,
            Some(Prop::Getset(g)) => Found::Getter(g.get),
            Some(Prop::Plain(v)) if v.tag() != abi::HOLE => Found::Plain(v),
            Some(Prop::Plain(_)) => return None,
            // What every object has answers last.
            None if proto.tag() == abi::NULL => Found::Nothing,
            None => {
                if self.t_builtin(on, name, Want { presence: true, ..Want::FIELD }).ok()?.is_some() { return None; }
                watch_table(&self.t_extension_table(&self.state().globals, abi::ON_OBJECT).ok()??);
                Found::Nothing
            }
        };
        if !self.t_watch_classes(on) { return None; }
        let changes = table::changes();
        (changes != u32::MAX).then_some((For::Shape { shape, proto, changes }, found))
    }
}
