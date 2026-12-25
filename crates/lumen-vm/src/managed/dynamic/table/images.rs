//! Images of objects by number, from which compiled code makes others like them in free slots of the heap (see
//! [`abi::Birth`]): of closures, by how many captures they have, and of the records that a program writes with the
//! same names, by the number that the compiler gave those names.
use super::births::{marks, t_image, Part};
use super::*;
use core::mem::ManuallyDrop;

#[derive(Default)]
pub(in crate::managed::dynamic) struct Images { records: Vec<abi::Birth>, parts: Vec<Vec<Part>> }

impl Images {
    pub(super) fn has(&self, n: usize) -> bool { self.records.get(n).is_some_and(|r| r.image != 0) }

    pub(super) fn records(&self) -> &[abi::Birth] { &self.records }

    /// Keep `parts` at `n`, the image of `object`, whose words past [`abi::Birth::HEAD`] lie at the offset `at` of
    /// its slot. There are at least `room` records after that. Whether it was kept.
    pub(super) fn keep(&mut self, n: usize, room: usize, most: u32, object: &Value, parts: Vec<Part>, at: usize) -> bool {
        let Some(handle) = object.handle() else { return false };
        // SAFETY: the value counts an owner of the object, and this handle counts none.
        let source = Gc::slot_source(&ManuallyDrop::new(unsafe { Gc::from_raw(handle) }));
        if source.free == 0 || source.link != abi::VIEW_OFFSET as i32 { return false; }
        let more = room.max(n + 1).saturating_sub(self.records.len());
        if self.records.try_reserve(more).is_err() || self.parts.try_reserve(more).is_err() { return false; }
        for _ in 0..more {
            self.records.push(abi::Birth::default());
            self.parts.push(Vec::new());
        }
        let (marks, mark_bits, line) = marks(&source);
        let (chunk, used_at) = source.used.unwrap_or((0, 0));
        self.records[n] = abi::Birth {
            image: parts.as_ptr() as usize as u64, at: at as u32, rest: parts.len() as u32 - abi::Birth::HEAD, line,
            free: source.free as u64, left: source.left as u64, due: source.due as u64, most: u64::from(most),
            marks: marks as u64, mark_bits: mark_bits as u64, chunk: chunk as u64, used_at: used_at as u64,
            ..abi::Birth::default()
        };
        self.parts[n] = parts;
        true
    }
}

impl Context {
    /// Let compiled code make the next records with the names that have the number `n`, like `made`, which got them
    /// with `count` values just now and which nothing else knows of.
    pub(super) fn t_keep_literal(&self, n: usize, made: &Value, count: usize) {
        if cfg!(not(target_pointer_width = "64")) || cfg!(feature = "aot-observe") || n >= abi::LITERALS as usize { return; }
        let mut images = self.state().literals.borrow_mut();
        if images.has(n) || made.read_table(|t| t.proto.is_nil()) != Some(true) { return; }
        let Some((parts, at)) = t_image(made, count) else { return };
        if images.keep(n, 0, self.limits.0, made, parts, at) { self.state().activations.set_literals(images.records()); }
    }
}

#[cfg(all(test, target_pointer_width = "64", not(feature = "aot-observe")))]
mod tests {
    use super::*;
    use crate::managed::dynamic::image::tests::with_names;

    fn rules() -> Rules { Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS).with(Rules::PROTOTYPE_FIELD) }

    /// What the service makes of the names `keys`, all with the value `value`.
    fn make(ctx: &Context, keys: &[u32], value: &Value) -> Value {
        let mut cells: Vec<Value> = keys.iter().flat_map(|&k| [ctx.constant(k).clone(), value.clone()]).collect();
        // SAFETY: the words outlive the use of the registers.
        let r = unsafe { Regs::new(cells.as_mut_ptr().cast()) };
        ctx.t_new_shaped(abi::OBJECT, keys.len(), &r, 0).unwrap().unwrap()
    }

    #[test]
    fn a_record_is_kept_by_the_number_of_its_names() {
        with_names(rules(), &["x", "y"], |ctx| {
            let item = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let owners = || item.payload().unwrap().strong();
            let before = owners();
            let image = |n| ctx.state().literals.borrow().records().get(n).map(|r| r.image);
            ctx.t_keep_literal(3, &make(ctx, &[0, 1], &item), 2);
            // The image owns nothing of what the record held.
            assert_eq!(owners(), before);
            assert_eq!((image(0), image(4)), (Some(0), None));
            let kept = image(3).unwrap();
            assert_ne!(kept, 0);
            ctx.t_keep_literal(3, &make(ctx, &[0, 1], &Value::int(1)), 2);
            assert_eq!(image(3), Some(kept));
            // The empty record is one, too.
            ctx.t_keep_literal(0, &make(ctx, &[], &item), 0);
            assert_ne!(image(0), Some(0));
        });
    }

    #[test]
    fn what_is_no_new_record_with_all_its_names_is_not_kept() {
        with_names(rules(), &["x", "y"], |ctx| {
            let has = |n| ctx.state().literals.borrow().has(n);
            let item = Value::int(1);
            // A name was given twice.
            ctx.t_keep_literal(0, &make(ctx, &[0], &item), 2);
            let shared = make(ctx, &[0], &item);
            let _second = shared.clone();
            ctx.t_keep_literal(0, &shared, 1);
            let inherits = make(ctx, &[0], &item);
            ctx.t_set_prototype(&inherits, ctx.new_table(Table::new(abi::OBJECT)).unwrap()).unwrap();
            ctx.t_keep_literal(0, &inherits, 1);
            let closed = make(ctx, &[0], &item);
            closed.with_table(Table::freeze).unwrap();
            ctx.t_keep_literal(0, &closed, 1);
            ctx.t_keep_literal(0, &ctx.new_list(abi::LIST, vec![]).unwrap(), 0);
            assert!(!has(0));
            ctx.t_keep_literal(abi::LITERALS as usize, &make(ctx, &[0], &item), 1);
            assert!(!has(abi::LITERALS as usize));
        });
    }
}
