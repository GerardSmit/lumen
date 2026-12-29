//! What no object has: a program that added nothing to a built-in kind has no table for it among the globals.
//! That is known until the globals change, and so is what follows from it for the fields of objects.
use super::access::watch_table;
use super::*;

impl Context {
    /// Whether the globals had no table of what was added to `kind` when that was looked up, and did not change since.
    pub(super) fn t_nothing_added(&self, globals: &Value, kind: u8) -> bool {
        let writes = table::writes();
        // The count stops there.
        if writes >= u32::MAX - 1 || !globals.same(&self.state().globals) { return false; }
        let units = self.rules().units();
        self.state().extensions.borrow().iter().any(|e| e.kind == kind && e.units == units && e.none == writes)
    }

    /// Count from now on when one of `names` is added to all values of `kind` or to all objects, or taken from them.
    /// False when that cannot be told.
    pub(super) fn t_watch_added(&self, kind: u8, names: table::Names) -> bool {
        let globals = &self.state().globals;
        let watch = |kind| match self.t_extension_table(globals, kind) {
            Ok(Some(table)) => { watch_table(&table, names); true }
            Ok(None) if self.t_nothing_added(globals, kind) => {
                let Some(name) = self.t_cached_extension(globals, kind).and_then(|(name, _)| self.hash(&name).ok()) else { return false };
                if globals.read_table(|t| t.waits_for(name)) == Some(false) { globals.adjust_table(|t| t.wait_for(name)); }
                true
            }
            _ => false,
        };
        watch(abi::ON_OBJECT) && (kind == abi::ON_OBJECT || watch(kind))
    }
}

#[cfg(all(test, target_pointer_width = "64"))]
mod tests {
    use super::known::Found;
    use super::*;
    use crate::managed::dynamic::image::tests::{with_hooks, with_methods, with_names};

    fn rules() -> Rules { Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS).with(Rules::PROTOTYPE_FIELD) }

    /// An object with the field of constant 0.
    fn object(ctx: &Context) -> Value {
        let on = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
        ctx.raw_set(&on, ctx.constant(0).clone(), Value::int(1)).unwrap();
        on
    }

    /// Whether the place 0 has an answer for constant 1 of `on`, which then has to be NIL. The count of changes is
    /// one for the process: another test can move it in between, so ask more than once.
    fn kept(ctx: &Context, on: &Value) -> bool {
        (0..200).any(|_| {
            ctx.t_keep_read(Some(0), on, ctx.constant(1));
            ctx.t_looked_up(on, 1).is_some_and(|found| { assert!(matches!(found, Found::Plain(v) if v.is_nil())); true })
        })
    }

    #[test]
    fn a_name_that_no_object_has_is_kept_until_all_objects_get_it() {
        with_names(rules(), &["own", "missing", "other"], |ctx| {
            let on = object(ctx);
            assert!(ctx.t_looked_up(&on, 1).is_none());
            assert!(kept(ctx, &on));
            // All of the shape, and only those.
            let like = object(ctx);
            assert!((0..200).any(|_| { ctx.t_keep_read(None, &on, ctx.constant(1)); ctx.t_looked_up(&like, 1).is_some() }));
            ctx.raw_set(&like, ctx.constant(1).clone(), Value::int(4)).unwrap();
            assert!(ctx.t_looked_up(&like, 1).is_none());
            assert_eq!(ctx.field(&like, ctx.constant(1)).unwrap().as_index(), Some(4));

            let all = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            ctx.raw_set(&all, ctx.constant(1).clone(), Value::int(7)).unwrap();
            assert!(kept(ctx, &on));
            ctx.raw_set(&ctx.state().globals, ctx.new_text("\0builtin9").unwrap(), all.clone()).unwrap();
            assert!(ctx.t_looked_up(&on, 1).is_none());
            assert_eq!(ctx.field(&on, ctx.constant(1)).unwrap().as_index(), Some(7));
            assert!(!kept(ctx, &on));
            // The table is there now, and its own changes count.
            ctx.t_remove_own(&all, ctx.constant(1)).unwrap();
            assert!(kept(ctx, &on));
            ctx.raw_set(&all, ctx.constant(1).clone(), Value::int(8)).unwrap();
            assert!(ctx.t_looked_up(&on, 1).is_none());
        });
    }

    #[test]
    fn a_plain_miss_is_one_without_a_table_for_all_objects() {
        with_names(rules(), &["own", "missing"], |ctx| {
            let on = object(ctx);
            let missing = ctx.constant(1);
            let globals = &ctx.state().globals;
            assert!(ctx.lookup(&on, missing).unwrap().is_none());
            // The count of changes to the globals is one for the process as well.
            let known = (0..200).any(|_| {
                assert!(ctx.t_extension_table(globals, abi::ON_OBJECT).unwrap().is_none());
                ctx.t_nothing_added(globals, abi::ON_OBJECT) && ctx.t_read_site(&on, missing).is_some_and(|(v, _)| v.is_nil())
            });
            assert!(known);
            assert!(!ctx.t_nothing_added(&on, abi::ON_OBJECT));
            assert!(!ctx.t_nothing_added(globals, abi::ON_LIST), "nobody looked");
            ctx.raw_set(globals, missing.clone(), Value::int(3)).unwrap();
            assert!(!ctx.t_nothing_added(globals, abi::ON_OBJECT));
            assert!(ctx.t_read_site(&on, missing).is_none());
        });
    }

    #[test]
    fn waiting_for_a_table_leaves_the_globals_replaceable() {
        with_names(rules(), &["own", "missing"], |ctx| {
            let globals = &ctx.state().globals;
            ctx.raw_set(globals, ctx.constant(0).clone(), Value::int(1)).unwrap();
            assert!(kept(ctx, &object(ctx)));
            assert_eq!(globals.read_table(|t| (t.awaited, t.flags & WATCHED)), Some((true, 0)));
            let at = globals.read_table(|t| (0..4).find(|&at| t.plain_at(at, ctx.constant(0)).is_some())).flatten().unwrap();
            assert!(globals.replace_plain_at(at, ctx.constant(0), Value::int(2)).is_ok());
        });
    }

    #[test]
    fn only_the_name_waited_for_counts_among_the_globals() {
        // The count is one for the process: another test can move it in between, but not every time.
        let counts = |t: &Table, name: Option<u64>| !(0..200).any(|_| { let before = table::changes(); t.note_entry(|| name); table::changes() == before });
        let mut t = Table::new(abi::MAP);
        assert!(!counts(&t, None));
        t.wait_for(7);
        assert!(!counts(&t, Some(8)) && counts(&t, Some(7)) && counts(&t, None));
        t.watch(Some(&[8]));
        assert!(counts(&t, Some(7)) && counts(&t, Some(8)) && !counts(&t, Some(9)));
    }

    #[test]
    fn what_an_object_without_a_shape_has_is_kept_until_the_object_changes() {
        with_names(rules(), &["own", "read", "missing"], |ctx| {
            let on = object(ctx);
            let read = ctx.constant(1);
            let put = |get: Value| {
                let hash = ctx.hash(read).unwrap();
                on.with_table(|t| t.put(hash, read, Prop::Getset(alloc::boxed::Box::new(Getset { get, set: Value::NIL, configurable: true })), |k| k.same(read)));
            };
            put(Value::int(3));
            assert_eq!(on.read_table(|t| t.direct.shape), Some(0));
            // The count of changes is one for the process: another test can move it in between.
            let found = |name: u32| (0..200).find_map(|_| { ctx.t_keep_read(None, &on, ctx.constant(name)); ctx.t_looked_up(&on, name) });
            assert!(matches!(found(1), Some(Found::Getter(get)) if get.word() == Word::int(3)));
            assert!(matches!(found(2), Some(Found::Plain(v)) if v.is_nil()));
            // A plain value of the object itself can be replaced without a sign.
            assert!(found(0).is_none());
            // Another object with the same fields is another one.
            let other = object(ctx);
            assert!(ctx.t_looked_up(&other, 1).is_none());
            put(Value::int(4));
            assert!(ctx.t_looked_up(&on, 1).is_none() && ctx.t_looked_up(&on, 2).is_none());
            assert!(matches!(found(1), Some(Found::Getter(get)) if get.word() == Word::int(4)));
        });
    }

    #[test]
    fn what_answers_or_refuses_a_missing_name_is_not_kept_as_absent() {
        with_names(rules().with(Rules::MISSING_THROWS), &["own", "missing"], |ctx| assert!(!kept(ctx, &object(ctx))));
        with_names(Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS), &["own", "missing"], |ctx| assert!(!kept(ctx, &object(ctx))));
        with_methods(rules(), &["own", "missing"], &[(abi::ON_OBJECT, 1, Intrinsic::HasOwn as u32)], |ctx| assert!(!kept(ctx, &object(ctx))));
        with_hooks(rules(), &["own", "missing", "hook"], &[], &[(Hook::Absent, 2)], |ctx| assert!(!kept(ctx, &object(ctx))));
        with_hooks(rules(), &["own", "missing", "hook"], &[], &[(Hook::GetMissing, 2)], |ctx| {
            let on = object(ctx);
            assert!(kept(ctx, &on));
            // An own hook gives the object another shape.
            ctx.raw_set(&on, ctx.constant(2).clone(), Value::int(5)).unwrap();
            assert!(!kept(ctx, &on));
        });
    }
}
