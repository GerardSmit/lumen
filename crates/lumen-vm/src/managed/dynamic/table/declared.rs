//! Whether the library is as declared.
//!
//! A program relies on some members of globals: functions and constants of its library, which its compiled code uses
//! without looking them up while [`abi::CallStack::library`] says that they are what was declared. The tables that hold
//! them know which entries these are, and so does the table of the globals. Every store that is not of a value alone
//! goes by [`Table::note_write`], and compiled code stores in neither kind of table, so ordinary stores pay nothing.
//!
//! What the library adds to itself before the program starts, and other entries of the same tables, change no answer.
use super::*;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};

/// Entries that a program relies on, and the word to clear when one of them is another one.
#[derive(Clone)]
pub(super) struct Declared {
    pub(super) word: Arc<AtomicU32>,
    pub(super) members: Vec<Member>,
}

/// One of them: its name with the hash, and the word it holds, which is no owner. An object cannot give its place to
/// another one before its entry changed.
#[derive(Clone)]
pub(super) struct Member { pub(super) name: Value, pub(super) hash: u64, pub(super) held: Word }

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
        let Some(d) = self.declared.as_ref().filter(|d| d.word.load(Relaxed) != 0) else { return };
        let kept = |m: &Member| self.find(m.hash, |key| m.is_named(key)).and_then(|at| self.plain_value(at, None)).is_some_and(|v| m.holds(v));
        if !d.members.iter().all(kept) { d.word.store(0, Relaxed); }
    }

    /// Whether `v` is an object that [`Rest::declared`] names, so that a store in its place has to be told.
    pub(super) fn declares(&self, v: &Value) -> bool {
        v.tag() == abi::REF && self.declared.as_ref().is_some_and(|d| d.members.iter().any(|m| m.holds(v)))
    }
}

impl Context {
    /// Tell compiled code from now on whether these members of globals hold these constants, see
    /// [`abi::CallStack::library`]. When one does not, it is told that they do not.
    pub(in crate::managed::dynamic) fn watch_library(&self, relied: &[[u32; 3]]) -> Res<()> {
        let state = self.state();
        let member = |name: &Value, held: &Value| -> Res<Member> { Ok(Member { name: name.clone(), hash: self.hash(name)?, held: held.word() }) };
        let (mut spaces, mut globals): (Vec<(u32, Value, Vec<Member>)>, Vec<_>) = (Vec::new(), Vec::new());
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
            if !self.raw_get(&spaces[at].1, key)?.is_some_and(|found| found.same(value)) { return Ok(()); }
            self.push(&mut spaces[at].2, member(key, value)?)?;
        }
        if spaces.is_empty() { return Ok(()); }
        let word = &state.activations.library;
        let declared = |members: Vec<Member>| Some(Box::new(Declared { word: word.clone(), members }));
        for (_, on, members) in spaces {
            on.adjust_table(|t| { t.flags |= WATCHED; t.declared = declared(members); });
        }
        state.globals.adjust_table(|t| t.declared = declared(globals));
        word.store(1, Relaxed);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::managed::dynamic::image::tests::with_library;

    fn library_kept(ctx: &Context) -> bool {
        let state = ctx.state();
        // SAFETY: the thread owns the open, idle context, whose header points to a word of the state.
        let told = unsafe { *((*state.activations.header()).library as usize as *const u32) };
        assert_eq!(told, state.activations.library.load(Relaxed));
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
