//! What an object without a table becomes by taking over all fields of another one, for the shapes both have. Copies
//! of the same kind of object into the same kind of object repeat that step without a look at the names.
use super::*;

/// The pairs of shapes that are remembered, by their addresses.
const PLACES: usize = match crate::heap::PROFILE {
    crate::heap::Profile::Minimal => 4,
    _ => 64,
};

struct Join {
    /// The addresses of the shapes of the object and of the one that it takes the fields of. Both last.
    from: u64,
    fields: u64,
    to: Rc<Shape>,
    /// The slot of each of the fields.
    slots: Box<[u8]>,
    /// The prototype and the count of changes for which every new field was a plain store. None for definitions.
    stores: Option<(Value, u32)>,
}

pub(in crate::managed::dynamic) struct Joins([RefCell<Option<Join>>; PLACES]);

impl Default for Joins {
    fn default() -> Self { Self([const { RefCell::new(None) }; PLACES]) }
}

const _: () = assert!(MAX_GROWN <= u8::MAX as usize);

impl Joins {
    fn place(&self, from: u64, fields: u64, stores: bool) -> &RefCell<Option<Join>> {
        let mixed = ((from >> 4).wrapping_mul(3) ^ (fields >> 4)).wrapping_mul(abi::Lookup::SPREAD) >> 32;
        &self.0[(mixed as usize ^ usize::from(stores)) % PLACES]
    }
}

impl Join {
    /// [`bare::join`] for an object without room for all fields.
    #[cold]
    fn with_more_room(&self, target: &Value, source: &Value, gone: &mut Vec<Value>) -> bool {
        source.read_table(|other| {
            let fields = &other.fixed.as_ref()?.slots;
            if fields.len() != self.slots.len() || fields.iter().any(|v| v.tag() == abi::HOLE) || gone.try_reserve_exact(fields.len()).is_err() { return None; }
            target.add_to_table(None, |t| {
                let f = t.fixed.as_mut()?;
                f.slots.try_reserve_exact(self.to.names.len().saturating_sub(f.slots.len())).ok()?;
                for (value, &slot) in fields.iter().zip(&self.slots) {
                    match f.slots.get_mut(usize::from(slot)) {
                        Some(old) => gone.push(core::mem::replace(old, value.clone())),
                        None => f.slots.push(value.clone()),
                    }
                }
                f.shape = Held::of(&self.to);
                Some(())
            })
        }).flatten().is_some()
    }
}

impl Context {
    /// Give the object `target` all fields of `source` at once, by assignment when `stores` and else by definition.
    /// False with nothing done when either is more than fields or a name needs a look.
    pub(in crate::managed::dynamic) fn t_join(&self, target: &Value, source: &Value, stores: bool) -> bool {
        if source.same(target) || self.rules().has(Rules::NIL_REMOVES) { return false; }
        let (Some((from, proto, _)), Some((fields, _, count))) = (bare::seen(target), bare::seen(source)) else { return false };
        if count == 0 { return true; }
        let place = self.state().joins.place(from, fields, stores);
        let holds = |join: &Join| join.from == from && join.fields == fields && match &join.stores {
            Some((of, changes)) => stores && *changes == table::changes() && proto_key(of) == proto,
            None => !stores,
        };
        if !place.borrow().as_ref().is_some_and(holds) {
            let Some(join) = self.t_find_join(target, source, stores) else { return false };
            // The last owner of a prototype can go.
            let old = place.replace(Some(join));
            drop(old);
            if !place.borrow().as_ref().is_some_and(holds) { return false; }
        }
        let known = place.borrow();
        let Some(join) = known.as_ref() else { return false };
        let mut gone = Vec::new();
        let done = bare::join(target, source, &join.to, &join.slots, &mut gone) || join.with_more_room(target, source, &mut gone);
        drop(known);
        done
    }

    #[cold]
    fn t_find_join(&self, target: &Value, source: &Value, stores: bool) -> Option<Join> {
        let (from, fields) = (bare::seen(target)?.0, bare::seen(source)?.0);
        let changes = table::changes();
        if stores && changes == u32::MAX { return None; }
        let proto = target.read_table(|t| t.proto.clone())?;
        let (mut to, more) = (bare::lasting(from).share(), bare::lasting(fields).share());
        if !more.ordinary_names() { return None; }
        // A class may take over what is stored in a field that is there.
        if stores && self.t_guard(target, abi::OBJECT) & (proto::GUARD_WRITE | proto::GUARD_MEMBERS) != 0 { return None; }
        let mut slots = Vec::new();
        slots.try_reserve_exact(more.names.len()).ok()?;
        for name in more.names.iter() {
            if let Some(at) = to.names.iter().position(|n| n.same(name) || self.identical(n, name)) {
                slots.push(at as u8);
                continue;
            }
            let (_, hint) = self.name_hint(name)?;
            if stores && !hint.adds.borrow().iter().any(|(of, closed, at)| !closed && *at == changes && of.same(&proto)) { return None; }
            slots.push(to.names.len() as u8);
            to = self.t_next_shape(&to, name, hint)?;
        }
        Some(Join { from, fields, to, slots: slots.into_boxed_slice(), stores: stores.then_some((proto, changes)) })
    }
}

#[cfg(all(test, target_pointer_width = "64"))]
mod tests {
    use super::*;
    use crate::managed::dynamic::image::tests::with_names;

    #[test]
    fn fields_go_over_at_once_and_each_value_has_its_owners() {
        with_names(Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS), &["a", "b", "c", "d", "e"], |ctx| {
            let held = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let owners = || held.payload().unwrap().strong();
            let object = |names: &[u32], value: &Value| {
                let on = ctx.new_fielded(ctx.fielded_table(abi::OBJECT, ctx.t_root(abi::OBJECT).unwrap(), names.len()).unwrap());
                for &n in names { ctx.raw_set(&on, ctx.constant(n).clone(), value.clone()).unwrap(); }
                on
            };
            let names = |on: &Value| on.read_table(|t| t.fixed.as_ref().unwrap().shape.names.iter()
                .map(|n| (0..5).find(|&i| ctx.constant(i).same(n)).unwrap()).collect::<Vec<_>>()).unwrap();
            let before = owners();
            // The second turn uses what the first one found. Two of the three have no room for all.
            for _ in 0..2 {
                let source = object(&[1, 2, 3], &held);
                for (own, all) in [(&[0u32, 2][..], &[0, 2, 1, 3][..]), (&[0, 4, 1], &[0, 4, 1, 2, 3]), (&[1, 2, 3], &[1, 2, 3])] {
                    let on = object(own, &held);
                    assert!(ctx.t_join(&on, &source, false));
                    assert_eq!(names(&on), all);
                    assert_eq!(owners(), before + 3 + all.len() as u32);
                }
                assert_eq!(owners(), before + 3);
                // Nobody stored such a name yet, so a setter may wait for it.
                let on = object(&[0], &held);
                assert!(!ctx.t_join(&on, &source, true) && !ctx.t_join(&on, &on, false));
                assert_eq!(names(&on), [0]);
            }
            assert_eq!(owners(), before);
        });
    }
}
