//! Whether the library is as declared.
//!
//! A program relies on some members of globals: functions and constants of its library, which its compiled code uses
//! without looking them up while [`abi::CallStack::library`] says that they are what was declared. The tables that hold
//! them know which entries these are, and so does the table of the globals. Every store that is not of a value alone
//! goes by [`Table::note_write`], and compiled code stores in neither kind of table, so ordinary stores pay nothing.
//!
//! What the library adds to itself before the program starts, and other entries of the same tables, change no answer.
//!
//! A second word says the same of how the library goes over its own values. A language that lets a program replace that
//! for all lists, or for all of their iterators, holds its way in the tables of what these inherit, and names the
//! entries with [`Intrinsic::WatchMember`]. While the word is not zero nobody has to look there.
//!
//! A third word has a bit for each kind of values while the program put nothing in the place of a method that the library
//! has for them, see [`Intrinsic::WatchMethods`].
use super::*;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};

/// Entries that a program relies on, and the word to clear when one of them is another one.
#[derive(Clone)]
pub(super) struct Declared {
    pub(super) words: Arc<[AtomicU32; abi::LIBRARY_WORDS]>,
    /// Which of them.
    pub(super) which: usize,
    pub(super) members: Vec<Member>,
    pub(super) methods: Methods,
}

/// The methods that the library has for the values which inherit from a table.
#[derive(Clone, Default)]
pub(super) struct Methods {
    /// The bit of their kind, zero when nobody asked.
    bit: u32,
    /// What the table held under each name when the program started.
    given: Vec<Member>,
}

impl Methods {
    /// Whether `t` has something else under the name than at the start.
    fn replaced(t: &Table, m: &Member) -> bool {
        match t.find(m.hash, |key| m.is_named(key)) {
            Some(at) => !t.plain_value(at, None).is_some_and(|v| m.holds(v)),
            None => true,
        }
    }
}

/// One of them: its name with the hash, and the word it holds, which is no owner. An object cannot give its place to
/// another one before its entry changed.
#[derive(Clone)]
pub(super) struct Member {
    pub(super) name: Value,
    pub(super) hash: u64,
    pub(super) held: Word,
    /// The owner of `held` where that is still looked at after the entry changed, so that nothing else gets its place.
    pub(super) owner: Value,
}

impl Member {
    fn holds(&self, v: &Value) -> bool { (v.0.tag, v.0.bits) == (self.held.tag, self.held.bits) }

    /// A constant can take the place of the name in a table.
    fn is_named(&self, key: &Value) -> bool {
        key.same(&self.name) || key.with_text(|a| {
            self.name.with_text(|b| a.symbol == b.symbol && a.buffer.as_bytes() == b.buffer.as_bytes())
        }).flatten() == Some(true)
    }
}

impl Table {
    /// Clear the word of [`Rest::declared`] when an entry there is not as declared any more.
    pub(super) fn check_declared(&self) {
        let Some(d) = &self.declared else { return };
        if d.words[abi::LIBRARY_METHODS].load(Relaxed) & d.methods.bit != 0 && d.methods.given.iter().any(|m| Methods::replaced(self, m)) {
            d.words[abi::LIBRARY_METHODS].fetch_and(!d.methods.bit, Relaxed);
            // Call sites have the method of the library.
            changed();
        }
        if d.words[d.which].load(Relaxed) == 0 { return; }
        // Without an entry of its own the table has that of its prototype, which tells of its changes by itself.
        let held = |t: &Table, m: &Member| t.find(m.hash, |key| m.is_named(key)).map(|at| t.plain_value(at, None).is_some_and(|v| m.holds(v)));
        let kept = |m: &Member| held(self, m).or_else(|| self.proto.read_table(|t| held(t, m)).flatten()) == Some(true);
        if !d.members.iter().all(kept) { d.words[d.which].store(0, Relaxed); }
    }

    /// Whether `v` is an object that [`Rest::declared`] names, so that a store in its place has to be told.
    pub(super) fn declares(&self, v: &Value) -> bool {
        v.tag() == abi::REF && self.declared.as_ref().is_some_and(|d| d.members.iter().any(|m| m.holds(v)))
    }
}

/// With the `ON_*` kind of a value, the kind that the table of what its iterators inherit has.
const STEPS_OF: u8 = 64;

/// The table of what the iterators over a value of the kind inherit. Those of typed arrays and of lists are the same.
pub(super) fn steps_of(kind: u8) -> u8 { STEPS_OF | if kind == abi::ON_TYPED { abi::ON_LIST } else { kind } }

/// The kind of a value that the library goes over by itself.
pub(super) fn gone_over(v: &Value) -> Option<u8> {
    receiver_kind(v).filter(|k| matches!(*k, abi::ON_TEXT | abi::ON_LIST | abi::ON_MAP | abi::ON_SET | abi::ON_TYPED))
}

impl Context {
    /// Tell compiled code from now on whether these members of globals hold these constants, see
    /// [`abi::CallStack::library`]. When one does not, it is told that they do not.
    pub(in crate::managed::dynamic) fn watch_library(&self, relied: &[[u32; 3]]) -> Res<()> {
        let state = self.state();
        let member = |name: &Value, held: &Value| -> Res<Member> { Ok(Member { name: name.clone(), hash: self.hash(name)?, held: held.word(), owner: Value::NIL }) };
        let (mut spaces, mut globals): (Vec<(u32, Value, Vec<Member>)>, Vec<_>) = (Vec::new(), Vec::new());
        // What a call of a namespace runs lies in its prototype.
        let mut protos: Vec<(Value, Vec<Member>)> = Vec::new();
        for &[space, name, value] in relied {
            let at = match spaces.iter().position(|s| s.0 == space) {
                Some(at) => at,
                None => {
                    let key = self.constant(space);
                    let Some(on) = self.raw_get(&state.globals, key)?.filter(|on| on.table_kind().is_some()) else { return Ok(()) };
                    self.push(&mut globals, member(key, &on)?)?;
                    self.push(&mut spaces, (space, on, Vec::new()))?;
                    spaces.len() - 1
                }
            };
            let (key, value) = (self.constant(name), self.constant(value));
            let on = &spaces[at].1;
            let proto = super::super::library::prototype(on);
            let inherited = !self.has_own(on, key)? && proto.table_kind().is_some();
            if !self.raw_get(if inherited { &proto } else { on }, key)?.is_some_and(|found| found.same(value)) { return Ok(()); }
            self.push(&mut spaces[at].2, member(key, value)?)?;
            if inherited {
                let at = match protos.iter().position(|p| p.0.same(&proto)) {
                    Some(at) => at,
                    None => { self.push(&mut protos, (proto, Vec::new()))?; protos.len() - 1 }
                };
                self.push(&mut protos[at].1, member(key, value)?)?;
            }
        }
        if spaces.is_empty() { return Ok(()); }
        let words = &state.activations.library;
        let declared = |members: Vec<Member>| Some(Box::new(Declared { words: words.clone(), which: abi::LIBRARY_MEMBERS, members, methods: Methods::default() }));
        for (on, members) in spaces.into_iter().map(|(_, on, members)| (on, members)).chain(protos) {
            on.adjust_table(|t| { t.flags |= WATCHED; t.declared = declared(members); });
        }
        state.globals.adjust_table(|t| t.declared = declared(globals));
        words[abi::LIBRARY_MEMBERS].store(1, Relaxed);
        Ok(())
    }

    /// [`Intrinsic::WatchMember`].
    pub(in crate::managed::dynamic) fn watch_member(&self, on: &Value, name: &Value) -> Res<()> {
        let Some(held) = self.raw_get(on, name)? else { return self.raise(abi::TYPE) };
        let member = Member { name: name.clone(), hash: self.hash(name)?, held: held.word(), owner: held };
        self.t_note_declared(on, |d| {
            let fits = d.members.try_reserve(1).is_ok();
            if fits { d.members.push(member); }
            fits
        })
    }

    /// Let `on` tell what `note` adds to what is known about its entries.
    fn t_note_declared(&self, on: &Value, note: impl FnOnce(&mut Declared) -> bool) -> Res<()> {
        let words = &self.state().activations.library;
        let kept = on.adjust_table(|t| {
            t.flags |= WATCHED;
            if t.declared.is_none() {
                t.declared = Some(Box::new(Declared { words: words.clone(), which: abi::LIBRARY_STEPS, members: Vec::new(), methods: Methods::default() }));
            }
            t.declared.as_mut().filter(|d| d.which == abi::LIBRARY_STEPS).is_some_and(|d| note(d))
        });
        if kept == Some(true) { Ok(()) } else { self.raise(abi::TYPE) }
    }

    /// [`Intrinsic::WatchMethods`].
    pub(in crate::managed::dynamic) fn watch_methods(&self, on: &Value, kind: &Value) -> Res<()> {
        let kind = kind.as_index().and_then(|k| u8::try_from(k).ok()).filter(|&k| k <= abi::ON_LAST);
        let Some(kind) = kind.filter(|_| on.table_kind().is_some()) else { return self.raise(abi::TYPE) };
        let module = &self.state().module;
        let mut given = Vec::new();
        let mut note = |name: Value, word: u32| {
            let mut m = Member { hash: self.hash(&name)?, name, held: Value::NIL.word(), owner: Value::NIL };
            let held = on.read_table(|t| {
                // The other word tells of these.
                if t.declared.as_ref().is_some_and(|d| d.members.iter().any(|other| other.is_named(&m.name))) { return None; }
                Some(t.find(m.hash, |key| m.is_named(key)).map(|at| t.plain_value(at, None).cloned()))
            }).flatten();
            let held = match held {
                Some(Some(Some(held))) => held,
                Some(None) => {
                    let method = Value::method_of(kind, word);
                    self.t_define(on, &m.name, method.clone(), false)?;
                    method
                }
                _ => return Ok(()),
            };
            (m.held, m.owner) = (held.word(), held);
            self.push(&mut given, m)
        };
        for &(on, name, word) in &module.methods {
            if on == kind && word & abi::PROPERTY == 0 { note(self.constant(name).clone(), word)?; }
        }
        for (name, word) in module.unnamed.of(kind) {
            if word & abi::PROPERTY != 0 { continue; }
            let Ok(name) = core::str::from_utf8(name) else { return self.raise(abi::MALFORMED) };
            note(self.new_text(name)?, word)?;
        }
        self.t_note_declared(on, |d| {
            d.methods = Methods { bit: 1 << kind, given };
            true
        })
    }

    /// Whether the program put nothing in the place of the methods that the library has for values of the kind `kind`.
    #[inline]
    pub(super) fn t_methods_as_declared(&self, kind: u8) -> bool {
        self.state().activations.library[abi::LIBRARY_METHODS].load(Relaxed) & 1 << kind != 0
    }

    /// Whether the program put something in the place of the method that the library has under `name` for values of the
    /// kind `kind`.
    pub(super) fn t_method_replaced(&self, kind: u8, name: &Value) -> Res<bool> {
        if self.t_methods_as_declared(kind) { return Ok(false); }
        let Some(table) = self.t_common(kind) else { return Ok(false) };
        let hash = self.hash(name)?;
        Ok(table.read_table(|t| {
            t.declared.as_ref().and_then(|d| d.methods.given.iter().find(|m| m.hash == hash && m.is_named(name))).is_some_and(|m| Methods::replaced(t, m))
        }) == Some(true))
    }

    /// Whether the program put nothing in the place of how the library goes over any of its values.
    #[inline]
    pub(in crate::managed::dynamic) fn steps_as_declared(&self) -> bool {
        self.state().activations.library[abi::LIBRARY_STEPS].load(Relaxed) != 0
    }

    /// The function that `hook` spells for all values of `kind` when the program put it in the place of the library's:
    /// NIL when it only took that away. An accessor there is asked for `on`.
    pub(super) fn t_replaced(&self, on: &Value, kind: u8, hook: Hook) -> Res<Option<Value>> {
        if self.steps_as_declared() { return Ok(None); }
        let index = self.state().module.hooks[hook as usize];
        if index == abi::NONE { return Ok(None); }
        self.t_replaced_as(on, kind, self.constant(index))
    }

    /// [`Context::t_replaced`] by name, for a read of the member.
    pub(super) fn t_replaced_as(&self, on: &Value, kind: u8, name: &Value) -> Res<Option<Value>> {
        Ok(match self.t_changed_step(kind, name)? {
            None => None,
            Some(Prop::Plain(v) | Prop::Locked(_, v)) => Some(if v.is_empty() { Value::NIL } else { v }),
            Some(Prop::Getset(g)) if g.get.is_nil() => Some(Value::NIL),
            Some(Prop::Getset(g)) => Some(self.t_call_getter(on, &g.get)?),
        })
    }

    /// The hook's name in the image is text, even when the library registered a symbol.
    /// Use the table's key comparison to find the declaration, then look up its original key.
    fn t_changed_step(&self, kind: u8, name: &Value) -> Res<Option<Prop>> {
        let Some(table) = self.t_extension_table(&self.state().globals.clone(), kind)? else { return Ok(None) };
        Ok(table.read_table(|t| {
            let d = t.declared.as_ref().filter(|d| d.which == abi::LIBRARY_STEPS)?;
            let me = table.handle()?;
            let m = d.members.iter().find(|m| self.t_same(me, &m.name, name))?;
            match t.find_prop(m.hash, |key| self.t_same(me, key, &m.name)) {
                Some(Prop::Plain(v)) if m.holds(&v) => None,
                None => Some(Prop::Plain(Value::NIL)),
                other => other,
            }
        }).flatten())
    }

    /// Whether `hook` of all values of `kind` is as the library has it. Nothing runs.
    pub(super) fn t_kept(&self, kind: u8, hook: Hook) -> bool {
        if self.steps_as_declared() { return true; }
        let index = self.state().module.hooks[hook as usize];
        index == abi::NONE || matches!(self.t_changed_step(kind, self.constant(index)), Ok(None))
    }

    /// Whether the elements of `on` are what a program gets that iterates it, for a value that the library goes over by
    /// itself: neither the value nor what it inherits has another way, and nor have its iterators.
    pub(in crate::managed::dynamic) fn steps_plainly(&self, on: &Value) -> bool {
        self.hook(on, Hook::Iterate).is_none()
            && (self.steps_as_declared() || gone_over(on).is_none_or(|kind| self.t_kept(kind, Hook::Iterate) && self.t_kept(steps_of(kind), Hook::Next)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::managed::dynamic::image::tests::{with_hooks, with_library};

    fn library_kept(ctx: &Context) -> bool {
        let state = ctx.state();
        // SAFETY: the thread owns the open, idle context, whose header points to a word of the state.
        let told = unsafe { *((*state.activations.header()).library as usize as *const u32) };
        assert_eq!(told, state.activations.library[abi::LIBRARY_MEMBERS].load(Relaxed));
        told != 0
    }

    #[test]
    fn a_library_is_as_declared_until_a_member_or_its_global_changes() {
        let relied = [[0, 1, 3]];
        type Change = fn(&Context, &Value, &Value);
        let changes: [(Change, bool); 9] = [
            // Other names come and go, and the same value again changes nothing.
            (|ctx, on, _| ctx.raw_set(on, ctx.constant(2).clone(), Value::num(1.0)).unwrap(), true),
            (|ctx, _, globals| ctx.raw_set(globals, ctx.constant(2).clone(), Value::num(1.0)).unwrap(), true),
            (|ctx, on, _| ctx.raw_set(on, ctx.constant(1).clone(), Value::num(7.0)).unwrap(), true),
            // The global gets the constant for its name.
            (|ctx, _, _| ctx.hint_global(0), true),
            (|ctx, on, _| ctx.raw_set(on, ctx.constant(1).clone(), Value::num(8.0)).unwrap(), false),
            (|ctx, on, _| { ctx.t_remove_own(on, ctx.constant(1)).unwrap(); }, false),
            (|ctx, _, globals| ctx.raw_set(globals, ctx.constant(0).clone(), Value::num(8.0)).unwrap(), false),
            (|ctx, _, globals| { ctx.t_remove_own(globals, ctx.constant(0)).unwrap(); }, false),
            // In place.
            (|ctx, _, _| { ctx.hint_global(0); assert!(ctx.replace_global(0, Value::num(8.0)).is_ok()); }, false),
        ];
        for (n, (change, kept)) in changes.into_iter().enumerate() {
            with_library(&relied, |ctx| {
                let globals = ctx.state().globals.clone();
                let on = ctx.raw_get(&globals, ctx.constant(0)).unwrap().unwrap();
                assert!(library_kept(ctx), "{n}");
                change(ctx, &on, &globals);
                assert_eq!(library_kept(ctx), kept, "{n}");
                // What was there comes back too late.
                ctx.raw_set(&globals, ctx.constant(0).clone(), on.clone()).unwrap();
                ctx.raw_set(&on, ctx.constant(1).clone(), Value::num(7.0)).unwrap();
                assert_eq!(library_kept(ctx), kept, "{n}");
            });
        }
    }

    #[test]
    fn a_member_that_a_namespace_inherits_is_relied_on_too() {
        type Change = fn(&Context, &Value, &Value);
        let changes: [(Change, bool); 6] = [
            (|_, _, _| {}, true),
            (|ctx, _, proto| ctx.raw_set(proto, ctx.constant(0).clone(), Value::num(8.0)).unwrap(), true),
            (|ctx, _, proto| ctx.raw_set(proto, ctx.constant(2).clone(), Value::num(8.0)).unwrap(), false),
            (|ctx, _, proto| { ctx.t_remove_own(proto, ctx.constant(2)).unwrap(); }, false),
            (|ctx, on, _| ctx.raw_set(on, ctx.constant(2).clone(), Value::num(8.0)).unwrap(), false),
            (|ctx, on, _| ctx.t_set_prototype(on, Value::NIL).unwrap(), false),
        ];
        for (n, (change, kept)) in changes.into_iter().enumerate() {
            with_library(&[], |ctx| {
                let on = ctx.raw_get(&ctx.state().globals, ctx.constant(0)).unwrap().unwrap();
                let proto = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
                ctx.raw_set(&proto, ctx.constant(2).clone(), Value::num(1.0)).unwrap();
                ctx.t_set_prototype(&on, proto.clone()).unwrap();
                ctx.watch_library(&[[0, 1, 3], [0, 2, 4]]).unwrap();
                assert!(library_kept(ctx), "{n}");
                change(ctx, &on, &proto);
                assert_eq!(library_kept(ctx), kept, "{n}");
            });
        }
    }

    #[test]
    fn how_all_lists_are_gone_over_counts_from_when_it_is_replaced() {
        let rules = Rules::FIELDS_ARE_KEYS.with(Rules::PROTOTYPE_FIELD).with(Rules::ITERATOR_RECORDS);
        with_hooks(rules, &["each", "step", "other"], &[], &[(Hook::Iterate, 0), (Hook::Next, 1)], |ctx| {
            let object = || ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let (lists, steps, owns, another) = (object(), object(), [object(), object()], object());
            for (kind, table, own) in [(abi::ON_LIST, &lists, 0), (steps_of(abi::ON_LIST), &steps, 1)] {
                let name = ctx.new_text(&alloc::format!("\0builtin{kind}")).unwrap();
                ctx.raw_set(&ctx.state().globals, name, table.clone()).unwrap();
                ctx.raw_set(table, ctx.constant(own as u32).clone(), owns[own].clone()).unwrap();
                ctx.watch_member(table, ctx.constant(own as u32)).unwrap();
            }
            let list = ctx.new_list(abi::LIST, alloc::vec![Value::int(4)]).unwrap();
            let map = ctx.new_list(abi::MAP, Vec::new()).unwrap();
            ctx.raw_set(&lists, ctx.constant(2).clone(), another.clone()).unwrap();
            assert!(ctx.steps_as_declared() && ctx.steps_plainly(&list));
            // The iterators do something else, and then what they did before.
            ctx.raw_set(&steps, ctx.constant(1).clone(), another.clone()).unwrap();
            assert!(!ctx.steps_as_declared() && !ctx.steps_plainly(&list) && ctx.steps_plainly(&map));
            assert!(ctx.t_replaced(&list, steps_of(abi::ON_LIST), Hook::Next).unwrap().is_some_and(|v| v.same(&another)));
            assert!(ctx.t_replaced(&list, abi::ON_LIST, Hook::Iterate).unwrap().is_none());
            ctx.raw_set(&steps, ctx.constant(1).clone(), owns[1].clone()).unwrap();
            assert!(!ctx.steps_as_declared() && ctx.steps_plainly(&list));
            // Without a way to go over them, only the library still does.
            ctx.t_remove_own(&lists, ctx.constant(0)).unwrap();
            assert!(!ctx.steps_plainly(&list) && ctx.t_replaced(&list, abi::ON_LIST, Hook::Iterate).unwrap().is_some_and(|v| v.is_nil()));
            assert!(ctx.iterate(&list, 3).is_err());
            let _ = ctx.take_raised();
            ctx.pending.set(0);
            assert_eq!(ctx.elements(&list).unwrap().iter().map(Value::as_index).collect::<Vec<_>>(), [Some(4)]);
        });
    }

    #[test]
    fn a_method_that_a_program_replaces_comes_before_that_of_the_library() {
        use crate::managed::dynamic::image::tests::with_methods;
        let rules = Rules::FIELDS_ARE_KEYS.with(Rules::PROTOTYPE_FIELD);
        let [push, length, own] = [Intrinsic::ListPush as u32, Intrinsic::Length as u32 | abi::PROPERTY, Intrinsic::HasOwn as u32];
        let methods = [(abi::ON_LIST, 0, push), (abi::ON_LIST, 1, length), (abi::ON_OBJECT, 2, own)];
        with_methods(rules, &["add", "count", "owns", "other"], &methods, |ctx| {
            let tables = [abi::ON_LIST, abi::ON_OBJECT].map(|kind| {
                let table = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
                ctx.raw_set(&ctx.state().globals, ctx.new_text(&alloc::format!("\0builtin{kind}")).unwrap(), table.clone()).unwrap();
                table
            });
            let [lists, objects] = &tables;
            // What is there from the start under the name of a method is the way of the library.
            ctx.raw_set(objects, ctx.constant(2).clone(), Value::int(1)).unwrap();
            ctx.watch_methods(lists, &Value::int(i64::from(abi::ON_LIST))).unwrap();
            ctx.watch_methods(objects, &Value::int(i64::from(abi::ON_OBJECT))).unwrap();
            let list = ctx.new_list(abi::LIST, alloc::vec![Value::int(4)]).unwrap();
            let object = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            // The table has the methods of the library that nothing took the place of, but no enumeration shows them.
            let found = ctx.t_own_entry(lists, ctx.constant(0)).unwrap().unwrap();
            assert!(found[0].as_bool() == Some(false) && found[1].word() == Value::method_of(abi::ON_LIST, push).word());
            assert!(ctx.t_own_entry(lists, ctx.constant(1)).unwrap().is_none());
            assert_eq!(ctx.display(&found[1], false).unwrap(), "function add() { [native code] }");
            // An object around a value without a prototype has the methods of that value.
            let around = ctx.new_table(Table::wrapper(Value::NIL, list.clone())).unwrap();
            assert_eq!(ctx.field(&around, ctx.constant(0)).unwrap().word(), found[1].word());
            let kept = || [abi::ON_LIST, abi::ON_OBJECT, abi::ON_TEXT].map(|kind| ctx.t_methods_as_declared(kind));
            let word = |on: &Value, name: u32| ctx.t_method_word(on, ctx.constant(name)).unwrap();
            for (name, value) in [(3, 5), (1, 6)] { ctx.raw_set(lists, ctx.constant(name).clone(), Value::int(value)).unwrap(); }
            assert_eq!((kept(), word(&list, 0), word(&list, 2), word(&object, 2)), ([true; 3], Some(push), Some(own), Some(own)));
            assert!(ctx.t_cached_method(abi::ON_LIST, ctx.constant(0)).is_some());
            let changes = table::changes();
            ctx.raw_set(lists, ctx.constant(0).clone(), Value::int(7)).unwrap();
            assert_eq!((kept(), word(&list, 0), word(&list, 1), word(&list, 2)), ([false, true, true], None, Some(length), Some(own)));
            assert!(table::changes() != changes && ctx.t_cached_method(abi::ON_LIST, ctx.constant(0)).is_none());
            assert_eq!(ctx.field(&list, ctx.constant(0)).unwrap().as_index(), Some(7));
            ctx.t_remove_own(lists, ctx.constant(0)).unwrap();
            assert_eq!((kept(), word(&list, 0)), ([false, true, true], None));
            assert!(ctx.field(&list, ctx.constant(0)).unwrap().is_nil());
            ctx.raw_set(lists, ctx.constant(0).clone(), found[1].clone()).unwrap();
            assert_eq!(word(&list, 0), Some(push));
            // Values of every kind have what all objects have.
            ctx.raw_set(objects, ctx.constant(2).clone(), Value::int(8)).unwrap();
            assert_eq!((kept(), word(&list, 2), word(&object, 2), word(&list, 0)), ([false, false, true], None, None, Some(push)));
            assert_eq!([&list, &object].map(|on| ctx.field(on, ctx.constant(2)).unwrap().as_index()), [Some(8); 2]);
            ctx.t_remove_own(objects, ctx.constant(2)).unwrap();
            assert_eq!(word(&object, 2), None);
            ctx.raw_set(objects, ctx.constant(2).clone(), Value::int(1)).unwrap();
            assert_eq!((word(&object, 2), kept()), (Some(own), [false, false, true]));
        });
    }

    #[test]
    fn a_watched_symbol_is_found_by_the_name_of_its_hook() {
        let rules = Rules::FIELDS_ARE_KEYS.with(Rules::PROTOTYPE_FIELD).with(Rules::ITERATOR_RECORDS);
        with_hooks(rules, &["iteration method"], &[], &[(Hook::Iterate, 0)], |ctx| {
            let table = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let key = super::super::super::text::to_symbol(ctx, &[ctx.constant(0).clone()]).unwrap();
            let name = ctx.new_text(&alloc::format!("\0builtin{}", abi::ON_LIST)).unwrap();
            ctx.raw_set(&ctx.state().globals, name, table.clone()).unwrap();
            let original = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            ctx.raw_set(&table, key.clone(), original.clone()).unwrap();
            ctx.watch_member(&table, &key).unwrap();
            let list = ctx.new_list(abi::LIST, Vec::new()).unwrap();
            ctx.raw_set(&table, key.clone(), Value::int(42)).unwrap();
            assert!(!ctx.steps_plainly(&list));
            assert_eq!(ctx.t_replaced(&list, abi::ON_LIST, Hook::Iterate).unwrap().unwrap().as_index(), Some(42));
            ctx.raw_set(&table, key, original).unwrap();
            assert!(ctx.steps_plainly(&list));
        });
    }

    #[test]
    fn compiled_code_replaces_no_global_that_the_program_relies_on() {
        with_library(&[[0, 1, 3]], |ctx| {
            ctx.raw_set(&ctx.state().globals, ctx.constant(2).clone(), Value::num(1.0)).unwrap();
            for (name, replaces) in [(0, false), (2, true)] {
                ctx.hint_global(name);
                assert_eq!(ctx.global_at_hint(name).map(|found| found.2), Some(replaces));
            }
        });
    }

    #[test]
    fn a_library_that_is_not_there_is_not_as_declared() {
        // Nothing to rely on, another value, a member and a global that are missing.
        for relied in [&[][..], &[[0, 1, 4]], &[[0, 2, 4]], &[[0, 1, 3], [1, 1, 3]]] {
            with_library(relied, |ctx| assert!(!library_kept(ctx)));
        }
    }
}
