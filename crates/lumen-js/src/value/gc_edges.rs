//! Heap edges for cycle collection, visited in place: no handle is cloned and no property value
//! is materialized. `Object`'s [`GcPayload`] impl is here: what the shared collector
//! (`lumen_vm::collect`) traces and clears.
use super::{heap, Attributes, Callable, Exotic, Gc, GcBox, JsPacked, Object, PackedValue, Property, Props, Proto, Value};
use lumen_vm::heap::{GcPayload, Visitor};
use std::mem::ManuallyDrop;

// SAFETY: `gc_internal` is the object's `GcScratch`; the slot sizes are the JS slot classes,
// each holding a whole `GcBox` and its tail (see `value::heap`).
unsafe impl GcPayload for Object {
    type HandleAlign = ();
    const SCRATCH_OFFSET: usize = std::mem::offset_of!(Object, gc_internal);
    const SLOT_SIZES: &'static [usize] = &heap::SLOT_SIZES;
    const SLOT_ALIGN: usize = heap::SLOT_ALIGN_ALL;
    const LAST_BUT_ONE: bool = true;

    /// The head edges (prototype, call behavior) at `from == 0`, then property slots
    /// `from..from + limit` (packed elements, then entries).
    #[inline(always)]
    fn trace<V: Visitor<Self>>(&self, from: usize, limit: usize, v: &mut V) -> Option<usize> {
        if from == 0 {
            if let Some(proto) = &*self.proto {
                v.strong(proto);
            }
            if !matches!(self.call, Callable::None) {
                visit_call(&self.call, v);
            }
            if let Some(runs) = self.props.all_words(limit) {
                for run in runs {
                    run.iter().for_each(|w| visit_word(w, &mut |c| v.strong(c)));
                }
                return None;
            }
        }
        self.props.visit_object_refs(from, limit, &mut |c| v.strong(c))
    }

    fn clear(&mut self) {
        self.props.clear();
        self.proto = Proto(None);
        self.call = Callable::None;
        self.exotic = Exotic::None;
    }

    const DIES_IN_ANY_ORDER: bool = true;

    #[inline(always)]
    unsafe fn drop_in_box(this: *mut Self, later: impl FnMut(Gc)) -> bool {
        Object::drop_in_box(this, later)
    }

    #[inline(always)]
    unsafe fn drop_words(this: *mut Self, later: impl FnMut(Gc), shared: impl FnMut(Gc)) -> bool {
        Object::drop_words(this, later, shared)
    }

    #[inline(always)]
    fn has_elements(&self) -> bool {
        self.props.elems.is_present()
    }

    #[inline(always)]
    unsafe fn drop_elements(this: *mut Self, later: impl FnMut(Gc), shared: impl FnMut(Gc)) -> bool {
        Object::drop_elements(this, later, shared)
    }

    #[inline(always)]
    unsafe fn fetch_held(this: *const Self, mut fetch: impl FnMut(*const u8)) {
        let props = &(*this).props;
        for w in props.entries.words_in_box().unwrap_or_default() {
            if w.needs_drop() && w.obj_ptr().is_none() {
                fetch(w.payload() as usize as *const u8);
            }
        }
        if let Some(elements) = props.elems.as_deref().and_then(|d| d.packed.elsewhere()) {
            fetch(elements.cast());
        }
    }

    unsafe fn last_but_one(this: *mut GcBox) {
        super::fn_pair_release(this)
    }

    fn died(this: *const GcBox) {
        // SAFETY: its slot stays taken for as long as weak references to it are left. Its other fields are
        // dropped, but not its mark for the collector.
        if unsafe { (*this).gc_side() } {
            super::note_died(this as usize);
        }
        super::props::end_base(this as usize);
    }

    #[cfg(feature = "jit")]
    fn holds(&self, fact: &lumen_vm::heap::Fact) -> bool {
        Object::holds(self, fact)
    }
}

/// Visit the objects that the call behavior of an object references.
#[inline(never)]
fn visit_call<V: Visitor<Object>>(call: &Callable, v: &mut V) {
    match call {
        // What a weak one holds is not kept by it: the interpreter tells of that.
        Callable::Entries(entries) if !entries.is_weak() => entries.each_object(|o| v.strong(o)),
        Callable::Bound(bound) => {
            v.strong(&bound.target);
            if let Value::Obj(object) = &bound.this {
                v.strong(object);
            }
            for argument in &bound.args {
                if let Value::Obj(object) = argument {
                    v.strong(object);
                }
            }
        }
        // A promise's result and pending reactions are heap edges (its suspended coroutine, if
        // any, is not traced: what it holds counts as external, i.e. roots).
        Callable::Promise(slot) => slot.visit_object_refs(&mut |c| v.strong(c)),
        // The pair shares one cell holding a single reference: only the resolve function counts
        // it, so the count never exceeds the promise's real reference count. Either function
        // keeps the promise reachable, though: a live reject function must not leave it
        // unmarked because its resolve function died in a cycle.
        Callable::Resolver(resolve, cell) => {
            if let Value::Obj(object) = &cell.promise {
                if *resolve {
                    v.strong(object);
                } else {
                    v.reach(object);
                }
            }
        }
        Callable::Cell(value) | Callable::Slot(value) => {
            if let Some(p) = value.obj_ptr() {
                // SAFETY: a packed object word is a live handle; it is only borrowed.
                v.strong(&ManuallyDrop::new(unsafe { Gc::from_raw(p) }));
            }
        }
        Callable::Cursor(cursor) => {
            if let Some(over) = &cursor.over {
                v.strong(over);
            }
        }
        Callable::Iterator(parts) => {
            for part in parts.iter() {
                if let Value::Obj(object) = part {
                    v.strong(object);
                }
            }
        }
        #[cfg(feature = "compiler")]
        Callable::User(user) => {
            let Some(body) = &user.body else { return };
            for captured in body.upvals.iter() {
                if let Value::Obj(object) = captured {
                    v.strong(object);
                }
            }
        }
        _ => {}
    }
}

/// Every counted edge of `object` (what the collector's count phase sees). The caller must not
/// mutate it meanwhile.
#[cfg(test)]
pub(crate) fn visit_object_refs(object: &Object, f: &mut impl FnMut(&Gc)) {
    struct Counted<F>(F);
    impl<F: FnMut(&Gc)> Visitor<Object> for Counted<F> {
        fn strong(&mut self, target: &GcBox) {
            (self.0)(&ManuallyDrop::new(unsafe { Gc::from_raw(target) }));
        }
        fn weak(&mut self, target: &GcBox) {
            self.strong(target);
        }
        fn guarded(&mut self, target: &GcBox, _guard: &GcBox) {
            self.strong(target);
        }
        fn reach(&mut self, _target: &GcBox) {}
    }
    object.trace(0, usize::MAX, &mut Counted(f));
}

impl Props {
    /// Visit the objects held by property slots `from..from + limit`, in the order `values`
    /// yields them (packed elements, then entries). Returns where to resume, or `None` once
    /// every slot has been visited, so a huge array is walked in bounded steps.
    pub(crate) fn visit_object_refs(
        &self,
        from: usize,
        limit: usize,
        f: &mut impl FnMut(&Gc),
    ) -> Option<usize> {
        let packed = self.elems.packed_vec().map_or(&[][..], |all| all.owned());
        // A shared block's references belong to the block, not to each map sharing it: counting
        // them per map would overstate the edges into the (realm-owned) objects they name.
        let entries = if self.entries.is_shared() { 0 } else { self.entries.len() };
        let total = packed.len() + entries;
        let end = total.min(from.saturating_add(limit));
        for i in from..end {
            match i.checked_sub(packed.len()) {
                Some(i) => self.entry(i).visit_object_refs(f),
                None => visit_word(&packed[i], f),
            }
        }
        (end < total).then_some(end)
    }
}

impl Props {
    /// The words of all property slots when they are what [`Props::visit_object_refs`] visits, `limit` of
    /// them at most.
    #[inline(always)]
    fn all_words(&self, limit: usize) -> Option<[&[PackedValue]; 3]> {
        if self.entries.is_shared() || self.entries.is_noted() {
            return None;
        }
        let packed = self.elems.packed_vec().map_or(&[][..], |all| all.owned());
        let [near, rest] = self.entries.word_runs();
        (packed.len() + near.len() + rest.len() <= limit).then_some([packed, near, rest])
    }
}

#[inline(always)]
fn visit_word(w: &PackedValue, f: &mut impl FnMut(&Gc)) {
    if let Some(p) = w.obj_ptr() {
        // SAFETY: a packed object word is a live handle; it is only borrowed.
        f(&ManuallyDrop::new(unsafe { Gc::from_raw(p) }));
    }
}

impl Props {
    /// Every own property slot, for a heap snapshot: packed elements by index, then the keyed
    /// entries (named keys in slot order, then the element region, keyed by index strings). Of borrowed
    /// elements it is what keeps them that is visited.
    pub(crate) fn visit_snapshot_slots(
        &self,
        f: &mut impl FnMut(Result<u32, std::rc::Rc<str>>, &Property),
    ) {
        if let Some(packed) = self.elems.packed_vec().map(|all| all.owned()) {
            for (i, w) in packed.iter().enumerate() {
                if !w.is_hole() {
                    f(Ok(i as u32), &super::PropRef::elem(w));
                }
            }
        }
        for (k, p) in self.iter() {
            f(Err(k), &p);
        }
    }
}

impl Property {
    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.packed.tag() == super::PACK_EMPTY
    }

    pub(crate) fn visit_object_refs(&self, f: &mut impl FnMut(&Gc)) {
        visit_word(&self.packed, f);
        self.meta.visit_object_refs(f);
    }
}

impl Attributes {
    fn visit_object_refs(&self, f: &mut impl FnMut(&Gc)) {
        for v in self.accessors().into_iter().flat_map(|a| [&a.get, &a.set]).flatten() {
            if let Value::Obj(object) = v {
                f(object);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::Object;
    use std::rc::Rc;

    fn property_refs(property: &Property) -> Vec<Gc> {
        let mut refs = Vec::new();
        property.visit_object_refs(&mut |g| refs.push(g.clone()));
        refs
    }

    fn object_refs(object: &Gc) -> Vec<Gc> {
        let mut refs = Vec::new();
        visit_object_refs(&object.borrow(), &mut |g| refs.push(g.clone()));
        refs
    }

    #[test]
    fn scalar_payloads_have_no_edges_and_only_empty_is_a_hole() {
        let values = [
            Value::Undefined,
            Value::Empty,
            Value::Null,
            Value::Bool(true),
            Value::Num(f64::NAN),
            Value::Num(f64::NEG_INFINITY),
            Value::BigInt(42i64.into()),
            Value::Str("text".into()),
            Value::Sym(Rc::new(crate::value::SymbolData::new(123, None))),
        ];
        for value in values {
            let empty = matches!(value, Value::Empty);
            let property = Property::plain(value);
            assert!(property_refs(&property).is_empty());
            assert_eq!(property.is_empty(), empty);
        }
    }

    #[test]
    fn counts_accessor_storage_even_without_accessor_flag() {
        let target = Object::new(None);
        let mut property = Property::plain(Value::Obj(target.clone()));
        property.set_getter(Some(Value::Obj(target.clone())));
        property.set_setter(Some(Value::Obj(target.clone())));
        assert!(!property.accessor());
        let before = Gc::strong_count(&target);
        let mut refs = property_refs(&property);
        assert_eq!(refs.len(), 3);
        assert!(refs.iter().all(|edge| Gc::ptr_eq(edge, &target)));
        assert_eq!(Gc::strong_count(&target), before + 3);
        refs.clear();
        assert_eq!(Gc::strong_count(&target), before);
    }

    #[test]
    fn preserves_duplicate_edges_and_releases_source_borrow() {
        let object = Object::new(None);
        let target = Object::new(None);
        {
            let mut source = object.borrow_mut();
            source.set_proto(Some(target.clone()));
            source.props.insert(
                "self",
                Property::data(Value::Obj(object.clone()), true, true, true),
            );
            source.props.insert(
                "data",
                Property::data(Value::Obj(target.clone()), true, true, true),
            );
            source.props.insert(
                "accessor",
                Property::accessor_prop(
                    Some(Value::Obj(target.clone())),
                    Some(Value::Obj(target.clone())),
                    true,
                    true,
                ),
            );
            source.props.insert(
                "text",
                Property::data(Value::Str("ignored".into()), true, true, true),
            );
            source.props.insert(
                "number",
                Property::data(Value::Num(f64::NAN), true, true, true),
            );
        }
        let before = Gc::strong_count(&target);
        let mut refs = object_refs(&object);
        assert_eq!(refs.len(), 5);
        assert_eq!(
            refs.iter()
                .filter(|value| Gc::ptr_eq(value, &target))
                .count(),
            4
        );
        assert_eq!(Gc::strong_count(&target), before + 4);
        for value in &refs {
            drop(value.borrow_mut());
        }
        refs.clear();
        assert_eq!(Gc::strong_count(&target), before);
        object.borrow_mut().props.remove("self");
    }
}
